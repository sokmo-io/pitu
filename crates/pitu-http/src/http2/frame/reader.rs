//! Reads frames, however they are cut into parts.

use super::settings::SETTING_BYTES;
use super::{Error, HEAD_BYTES, Head, MOST_31_BITS, MOST_PAYLOAD, PREFACE, Rule, Settings};
use super::{flag, kind};

/// The most settings in one frame. The standards have nine.
pub const MOST_SETTINGS: usize = 32;
/// A header block may have as many frames as it needs when they are full, and these.
pub const MOST_SMALL_FRAMES: usize = 8;
/// The longest value of `PRIORITY_UPDATE`. A longer one has no effect.
pub const MOST_PRIORITY: usize = 128;

/// One frame, or a part of a `DATA` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs, reason = "the names are those of the standard")]
pub enum Frame<'a> {
    /// `DATA`, in as many parts as it arrives in.
    Data(Data<'a>),
    /// `HEADERS`. Its priority belongs to RFC 7540 and has no effect.
    Headers {
        stream: u32,
        block: &'a [u8],
        ends_block: bool,
        ends_stream: bool,
    },
    /// `CONTINUATION` of the last header block.
    Continuation {
        stream: u32,
        block: &'a [u8],
        ends_block: bool,
    },
    /// `PRIORITY`, which has no effect.
    Priority { stream: u32 },
    /// `RST_STREAM`. Nobody has to know the code.
    Reset { stream: u32, code: u32 },
    /// `SETTINGS` of the other side.
    Settings(Settings<'a>),
    /// The other side applied the settings of this one.
    SettingsAck,
    /// `PING`, which needs an answer with the same bytes.
    Ping([u8; 8]),
    /// The answer to a `PING` of this side.
    PingAck([u8; 8]),
    /// `GOAWAY`. The text after the code is dropped.
    Goaway { last: u32, code: u32 },
    /// `WINDOW_UPDATE` for a stream, or for the connection when that is 0.
    WindowUpdate { stream: u32, increment: u32 },
    /// `PRIORITY_UPDATE` with the value of a `priority` header.
    PriorityUpdate { stream: u32, value: &'a [u8] },
    /// A type that nobody here knows. Its payload is dropped.
    Unknown { kind: u8, length: u32 },
}

/// A part of a `DATA` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Data<'a> {
    /// The stream.
    pub stream: u32,
    /// The bytes of the body.
    pub text: &'a [u8],
    /// How many of them the whole frame has.
    pub frame_text: usize,
    /// What this part takes from both windows. That is the text and the padding.
    pub counted: u32,
    /// It is the first part of its frame.
    pub starts_frame: bool,
    /// It is the last part of its frame.
    pub ends_frame: bool,
    /// Nothing follows on this stream.
    pub ends_stream: bool,
}

/// Turns the bytes of a visitor into frames.
///
/// It keeps no bytes. When [`Reader::next`] has no frame, the caller keeps what is
/// left of its input and asks again with more behind it. That is never more than one
/// frame, and nothing of a `DATA` frame but its head.
#[derive(Debug, Clone)]
pub struct Reader {
    most_block: usize,
    has_settings: bool,
    block: Option<Block>,
    data: Option<DataLeft>,
    /// What is left of a payload that nobody needs.
    unused: usize,
}

/// A header block without its end.
#[derive(Debug, Clone, Copy)]
struct Block {
    stream: u32,
    bytes: usize,
    frames: usize,
}

/// What is missing of a `DATA` frame.
#[derive(Debug, Clone, Copy)]
struct DataLeft {
    stream: u32,
    text: usize,
    padding: usize,
    /// This and the next are small, because each connection keeps them.
    frame_text: u32,
    /// Bytes that are read and not counted yet.
    uncounted: u8,
    starts_frame: bool,
    ends_stream: bool,
}

/// Read what a client sends before its first frame. It is `false` when the input ends
/// first, and then nothing was taken from it.
///
/// # Errors
///
/// [`Rule::Preface`] at the first byte that differs.
pub fn read_preface(input: &mut &[u8]) -> Result<bool, Error> {
    if let Some(rest) = input.strip_prefix(PREFACE) {
        *input = rest;
        return Ok(true);
    }
    if PREFACE.starts_with(input) {
        return Ok(false);
    }
    Err(Error::Connection(Rule::Preface))
}

impl Reader {
    /// Read the frames after the preface. A header block may have `most_block` bytes,
    /// packed and in all its frames together.
    pub fn new(most_block: usize) -> Self {
        Self {
            most_block,
            has_settings: false,
            block: None,
            data: None,
            unused: 0,
        }
    }

    /// Whether a part of a `DATA` frame is still to come.
    pub fn is_in_data(&self) -> bool {
        self.data.is_some()
    }

    /// Take the next frame from the start of `input`, or a part of a `DATA` frame.
    /// `None` needs more input.
    ///
    /// # Errors
    ///
    /// After [`Error::Connection`] the reader is of no use. After [`Error::Stream`] it
    /// goes on behind the frame.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<Frame<'a>>, Error> {
        if let Some(left) = self.data {
            return Ok(self.read_data(left, input));
        }
        self.skip(input);
        let Some((head, payload)) = input.split_first_chunk::<HEAD_BYTES>() else {
            return Ok(None);
        };
        let head = Head::read(*head);
        self.check_order(head).map_err(Error::Connection)?;
        let length = check_size(head).map_err(Error::Connection)?;
        if head.kind == kind::DATA {
            return self.start_data(head, payload, input);
        }
        // Of the others the reader wants only so much, and drops the rest.
        let needed = match head.kind {
            kind::PRIORITY => 0,
            kind::GOAWAY => 8,
            kind::PRIORITY_UPDATE if length > 4 + MOST_PRIORITY => 4,
            _ if is_known(head.kind) => length,
            _ => 0,
        };
        let Some((payload, rest)) = payload.split_at_checked(needed) else {
            return Ok(None);
        };
        *input = rest;
        self.unused = length - needed;
        self.has_settings = true;
        self.read(head, payload).map(Some)
    }

    /// Drop what is left of a payload that nobody needs. Returns whether that ended a
    /// frame. [`Reader::next`] does the same, and does not say so.
    pub fn skip(&mut self, input: &mut &[u8]) -> bool {
        let was_skipping = self.is_skipping();
        let (dropped, rest) = input.split_at(self.unused.min(input.len()));
        self.unused -= dropped.len();
        *input = rest;
        was_skipping && !self.is_skipping()
    }

    /// Whether a part of such a payload is still to come.
    pub fn is_skipping(&self) -> bool {
        self.unused > 0
    }

    /// Whether the frame may come now, and whether its header block is within the
    /// limits. This is known before the payload arrives.
    fn check_order(&self, head: Head) -> Result<(), Rule> {
        if !self.has_settings && (head.kind != kind::SETTINGS || head.has(flag::ACK)) {
            return Err(Rule::Preface);
        }
        let block = match (self.block, head.kind) {
            (Some(open), kind::CONTINUATION) if head.stream == open.stream => open,
            (Some(_), _) => return Err(Rule::OpenBlock),
            (None, kind::CONTINUATION) => return Err(Rule::NoOpenBlock),
            (None, kind::HEADERS) => Block {
                stream: head.stream,
                bytes: 0,
                frames: 0,
            },
            (None, _) => return Ok(()),
        };
        if block.bytes + head.length as usize > self.most_block {
            return Err(Rule::LargeBlock);
        }
        let most_frames = self.most_block / MOST_PAYLOAD as usize + MOST_SMALL_FRAMES;
        if block.frames == most_frames && !head.has(flag::END_HEADERS) {
            return Err(Rule::LongBlock);
        }
        Ok(())
    }

    /// Read a frame that is not `DATA`.
    fn read<'a>(&mut self, head: Head, payload: &'a [u8]) -> Result<Frame<'a>, Error> {
        let Head { stream, .. } = head;
        let ends_block = head.has(flag::END_HEADERS);
        Ok(match head.kind {
            kind::HEADERS => {
                self.block = Some(Block {
                    stream,
                    bytes: 0,
                    frames: 0,
                });
                self.count_block(head);
                Frame::Headers {
                    stream,
                    block: block_in(head, payload).map_err(Error::Connection)?,
                    ends_block,
                    ends_stream: head.has(flag::END_STREAM),
                }
            }
            kind::CONTINUATION => {
                self.count_block(head);
                Frame::Continuation {
                    stream,
                    block: payload,
                    ends_block,
                }
            }
            kind::PRIORITY if head.length != 5 => return Err(Error::Stream(stream, Rule::Size)),
            kind::PRIORITY => Frame::Priority { stream },
            kind::RST_STREAM => Frame::Reset {
                stream,
                code: number(payload),
            },
            kind::SETTINGS if head.has(flag::ACK) => Frame::SettingsAck,
            kind::SETTINGS => Frame::Settings(Settings::check(payload).map_err(Error::Connection)?),
            kind::PING => {
                let mut bytes = [0; 8];
                bytes.copy_from_slice(payload);
                if head.has(flag::ACK) {
                    Frame::PingAck(bytes)
                } else {
                    Frame::Ping(bytes)
                }
            }
            kind::GOAWAY => Frame::Goaway {
                last: number(payload) & MOST_31_BITS,
                code: number(&payload[4..]),
            },
            kind::WINDOW_UPDATE => match (stream, number(payload) & MOST_31_BITS) {
                (0, 0) => return Err(Error::Connection(Rule::NoIncrement)),
                (_, 0) => return Err(Error::Stream(stream, Rule::NoIncrement)),
                (_, increment) => Frame::WindowUpdate { stream, increment },
            },
            kind::PRIORITY_UPDATE => match number(payload) & MOST_31_BITS {
                0 => return Err(Error::Connection(Rule::NeedsStream)),
                // Pitu never pushes, so every even stream is idle (RFC 9218, section 7.1).
                id if id % 2 == 0 => return Err(Error::Connection(Rule::IdlePush)),
                _ if head.length as usize > payload.len() => unknown(head),
                stream => Frame::PriorityUpdate {
                    stream,
                    value: &payload[4..],
                },
            },
            _ => unknown(head),
        })
    }

    fn count_block(&mut self, head: Head) {
        self.block = self.block.filter(|_| !head.has(flag::END_HEADERS));
        if let Some(block) = &mut self.block {
            block.bytes += head.length as usize;
            block.frames += 1;
        }
    }

    fn start_data<'a>(
        &mut self,
        head: Head,
        mut payload: &'a [u8],
        input: &mut &'a [u8],
    ) -> Result<Option<Frame<'a>>, Error> {
        let mut left = DataLeft {
            stream: head.stream,
            text: head.length as usize,
            padding: 0,
            frame_text: head.length,
            uncounted: 0,
            starts_frame: true,
            ends_stream: head.has(flag::END_STREAM),
        };
        if head.has(flag::PADDED) {
            let Some((&padding, rest)) = payload.split_first() else {
                return Ok(None);
            };
            payload = rest;
            left.uncounted = 1;
            left.padding = usize::from(padding);
            let text = (left.text - 1).checked_sub(left.padding);
            left.text = text.ok_or(Error::Connection(Rule::Padding))?;
            left.frame_text = head.length - 1 - u32::from(padding);
        }
        *input = payload;
        Ok(self.read_data(left, input))
    }

    fn read_data<'a>(&mut self, mut left: DataLeft, input: &mut &'a [u8]) -> Option<Frame<'a>> {
        let (text, rest) = input.split_at(left.text.min(input.len()));
        left.text -= text.len();
        let (padding, rest) = rest.split_at(left.padding.min(rest.len()));
        left.padding -= padding.len();
        *input = rest;
        let counted = usize::from(left.uncounted) + text.len() + padding.len();
        let is_whole = left.text + left.padding == 0;
        if counted == 0 && !is_whole {
            self.data = Some(left);
            return None;
        }
        let data = Data {
            stream: left.stream,
            text,
            frame_text: left.frame_text as usize,
            counted: u32::try_from(counted).expect("a frame is smaller than 16 MiB"),
            starts_frame: left.starts_frame,
            ends_frame: is_whole,
            ends_stream: left.ends_stream && is_whole,
        };
        left.uncounted = 0;
        left.starts_frame = false;
        self.data = (!is_whole).then_some(left);
        Some(Frame::Data(data))
    }
}

/// Whether the frame has a size and a stream that fit its type. It returns the size.
fn check_size(head: Head) -> Result<usize, Rule> {
    if head.length > MOST_PAYLOAD {
        return Err(Rule::TooLarge);
    }
    let length = head.length as usize;
    let before_block = usize::from(head.has(flag::PADDED));
    let fits = match head.kind {
        kind::DATA => length >= before_block,
        kind::HEADERS => length >= before_block + 5 * usize::from(head.has(flag::PRIORITY)),
        kind::SETTINGS if head.has(flag::ACK) => length == 0,
        kind::SETTINGS => length % SETTING_BYTES == 0,
        kind::PING => length == 8,
        kind::GOAWAY => length >= 8,
        kind::RST_STREAM | kind::WINDOW_UPDATE => length == 4,
        kind::PRIORITY_UPDATE => length >= 4,
        _ => true,
    };
    match head.kind {
        kind::PUSH_PROMISE => return Err(Rule::Push),
        kind::DATA | kind::HEADERS | kind::PRIORITY | kind::RST_STREAM if head.stream == 0 => {
            return Err(Rule::NeedsStream);
        }
        kind::SETTINGS | kind::PING | kind::GOAWAY | kind::PRIORITY_UPDATE if head.stream != 0 => {
            return Err(Rule::NeedsConnection);
        }
        kind::SETTINGS if length > MOST_SETTINGS * SETTING_BYTES => return Err(Rule::ManySettings),
        _ => {}
    }
    if fits { Ok(length) } else { Err(Rule::Size) }
}

/// The header block in the payload of `HEADERS`, without padding and priority.
fn block_in(head: Head, payload: &[u8]) -> Result<&[u8], Rule> {
    let (padding, block) = match payload {
        [padding, block @ ..] if head.has(flag::PADDED) => (usize::from(*padding), block),
        block => (0, block),
    };
    let block = &block[5 * usize::from(head.has(flag::PRIORITY))..];
    let length = block.len().checked_sub(padding).ok_or(Rule::Padding)?;
    Ok(&block[..length])
}

fn is_known(kind: u8) -> bool {
    kind <= kind::CONTINUATION || kind == kind::PRIORITY_UPDATE
}

fn unknown(head: Head) -> Frame<'static> {
    Frame::Unknown {
        kind: head.kind,
        length: head.length,
    }
}

/// The first four bytes as a number.
fn number(payload: &[u8]) -> u32 {
    payload
        .iter()
        .take(4)
        .fold(0, |number, &byte| number << 8 | u32::from(byte))
}
