//! What must hold for any bytes from a visitor, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz targets in `fuzz/` share these
//! checks. Each function panics when an invariant is broken. Both checks read the
//! bytes a second time, with code that is as plain as possible.

use std::collections::VecDeque;

use pitu_http::fields::{Limits, OVERHEAD};
use pitu_http::http2::frame::{self, Error, Frame, HEAD_BYTES, Head, Reader, Rule, Setting};
use pitu_http::http2::frame::{MOST_PAYLOAD, flag, kind, write};
use pitu_http::http2::hpack::{self, Decoder, Encoder, Indexing, TABLE_BYTES};

/// The code itself. How it is read is written a second time below.
#[allow(clippy::unreadable_literal, reason = "as the standard prints them")]
#[path = "../../src/fields/huffman/code.rs"]
mod code;

pub const NO_LIMITS: Limits = Limits {
    bytes: usize::MAX,
    fields: usize::MAX,
};

/// The most memory of a table: the text, and 8 bytes for each of up to 128 entries.
const MOST_MEMORY: usize = TABLE_BYTES + 128 * 8;

/// A header with memory of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub is_never_indexed: bool,
}

impl Header {
    pub fn new(name: impl AsRef<[u8]>, value: impl AsRef<[u8]>, is_never_indexed: bool) -> Self {
        Self {
            name: name.as_ref().to_vec(),
            value: value.as_ref().to_vec(),
            is_never_indexed,
        }
    }

    fn size(&self) -> usize {
        self.name.len() + self.value.len() + OVERHEAD
    }
}

/// The headers of one block, without a limit.
pub fn read_block(decoder: &mut Decoder, block: &[u8]) -> Result<Vec<Header>, hpack::Error> {
    let mut headers = Vec::new();
    decoder.read(block, &NO_LIMITS, &mut Vec::new(), |field| {
        headers.push(Header::new(field.name, field.value, field.is_never_indexed));
    })?;
    Ok(headers)
}

/// Any header blocks on one connection are refused or give the same headers as the
/// plain reading, within every limit, and the encoder can write them again. Each
/// block starts with its length.
pub fn check_hpack(input: &[u8]) {
    let Some((&seed, mut rest)) = input.split_first() else {
        return;
    };
    let limits = Limits {
        bytes: 64 << (seed & 7),
        fields: 1 + usize::from(seed >> 3 & 7),
    };
    let (mut decoder, mut limited) = (Decoder::default(), Decoder::default());
    let mut plain = PlainTable::default();
    let (mut encoder, mut again) = (Encoder::default(), Decoder::default());
    let mut plain_again = PlainTable::default();
    let mut unpacked = Vec::new();
    while let Some((&length, after)) = rest.split_first() {
        let (block, after) = after.split_at(usize::from(length).min(after.len()));
        rest = after;

        let headers = read_block(&mut decoder, block);
        assert_eq!(headers.as_ref().ok(), plain.read(block).as_ref());
        let mut taken = Vec::new();
        let count = limited.read(block, &limits, &mut unpacked, |field| {
            taken.push(Header::new(field.name, field.value, field.is_never_indexed));
        });
        assert!(unpacked.len() <= block.len() * 8 / 5 + TABLE_BYTES);
        if count.err() == Some(hpack::Error::Work) {
            // Only far over the limit for all headers.
            if let Ok(headers) = headers {
                let names: usize = headers.iter().map(|header| header.name.len()).sum();
                assert!(names > 8 * limits.bytes, "{names}");
            }
            return;
        }
        let Ok(headers) = headers else {
            assert_eq!(count.err(), read_error(&headers));
            return;
        };

        let count = count.unwrap();
        assert_eq!(count.fields, headers.len());
        assert_eq!(count.bytes, headers.iter().map(Header::size).sum());
        assert!(headers.starts_with(&taken));
        assert_eq!(count.over(&limits).is_none(), taken.len() == headers.len());
        assert!(taken.iter().map(Header::size).sum::<usize>() <= limits.bytes);
        assert!(taken.len() <= limits.fields);
        // A limit does not make the tables differ.
        assert_eq!(limited.table_size(), decoder.table_size());
        assert_eq!(decoder.table_size(), plain.size());
        assert!(decoder.table_size() <= TABLE_BYTES && decoder.memory() <= MOST_MEMORY);

        if seed & 0x40 != 0 {
            encoder.set_limit(u32::from(length) * 20);
        }
        let mut packed = Vec::new();
        let mut output = encoder.block(&mut packed);
        for (number, header) in headers.iter().enumerate() {
            let indexing = match number % 3 {
                _ if header.is_never_indexed => Indexing::Never,
                2 => Indexing::Without,
                _ => Indexing::Add,
            };
            output.field(&header.name, &header.value, indexing);
        }
        assert_eq!(read_block(&mut again, &packed).as_ref(), Ok(&headers));
        assert_eq!(plain_again.read(&packed).as_ref(), Some(&headers));
        assert_eq!(encoder.table_size(), again.table_size());
        assert!(encoder.memory() <= MOST_MEMORY);
    }
}

fn read_error(headers: &Result<Vec<Header>, hpack::Error>) -> Option<hpack::Error> {
    headers.as_ref().err().copied()
}

/// RFC 7541 without a thought about speed or memory.
struct PlainTable {
    /// The newest entry is first.
    entries: VecDeque<Header>,
    limit: usize,
}

impl Default for PlainTable {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            limit: 4096,
        }
    }
}

impl PlainTable {
    fn size(&self) -> usize {
        self.entries.iter().map(Header::size).sum()
    }

    fn shrink(&mut self) {
        while self.size() > self.limit {
            self.entries.pop_back();
        }
    }

    fn entry(&self, index: u64) -> Option<Header> {
        let index = usize::try_from(index).ok()?;
        if index > 61 {
            return self.entries.get(index - 62).cloned();
        }
        // The first table is only in the crate. The examples and h2 check it.
        let mut packed = Vec::new();
        pitu_http::fields::integer::write(&mut packed, 0x80, 7, index as u64);
        read_block(&mut Decoder::default(), &packed).ok()?.pop()
    }

    fn read(&mut self, mut block: &[u8]) -> Option<Vec<Header>> {
        let mut headers = Vec::new();
        let mut updates = 0;
        while let Some(&first) = block.first() {
            let ones = first.leading_ones();
            let zeros = first.leading_zeros();
            if ones > 0 {
                let header = self.entry(plain_integer(&mut block, 7)?)?;
                headers.push(Header {
                    is_never_indexed: false,
                    ..header
                });
            } else if zeros == 2 {
                updates += 1;
                let size = plain_integer(&mut block, 5)?;
                if !headers.is_empty() || updates > 2 || size > 4096 {
                    return None;
                }
                self.limit = usize::try_from(size).unwrap();
                self.shrink();
            } else {
                let name = match plain_integer(&mut block, if zeros == 1 { 6 } else { 4 })? {
                    0 => plain_text(&mut block)?,
                    index => self.entry(index)?.name,
                };
                let value = plain_text(&mut block)?;
                headers.push(Header::new(name, value, zeros == 3));
                if zeros == 1 {
                    self.entries.push_front(headers.last()?.clone());
                    self.shrink();
                }
            }
        }
        Some(headers)
    }
}

fn plain_integer(block: &mut &[u8], prefix: u32) -> Option<u64> {
    let (&first, rest) = block.split_first()?;
    *block = rest;
    let most = (1_u128 << prefix) - 1;
    let mut number = u128::from(first) & most;
    if number == most {
        for place in 0.. {
            let (&byte, rest) = block.split_first()?;
            *block = rest;
            if place == 9 {
                return None;
            }
            number += u128::from(byte % 128) * 128_u128.pow(place);
            if byte < 128 {
                break;
            }
        }
    }
    u64::try_from(number)
        .ok()
        .filter(|&number| number < 1 << 62)
}

fn plain_text(block: &mut &[u8]) -> Option<Vec<u8>> {
    let is_huffman = *block.first()? >= 128;
    let length = usize::try_from(plain_integer(block, 7)?).ok()?;
    let (text, rest) = block.split_at_checked(length)?;
    *block = rest;
    if is_huffman {
        plain_huffman(text)
    } else {
        Some(text.to_vec())
    }
}

/// Bit by bit. `None` when the text or its end is malformed.
pub fn plain_huffman(packed: &[u8]) -> Option<Vec<u8>> {
    let (mut text, mut bits, mut count) = (Vec::new(), 0, 0);
    for bit in packed
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |at| byte >> at & 1))
    {
        (bits, count) = (bits << 1 | u32::from(bit), count + 1);
        if let Some(symbol) = code::CODE.iter().position(|&code| code == (bits, count)) {
            text.push(u8::try_from(symbol).ok()?);
            (bits, count) = (0, 0);
        }
    }
    (count < 8 && bits == (1 << count) - 1).then_some(text)
}

/// A frame with memory of its own. The parts of a `DATA` frame are together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    Data {
        stream: u32,
        text: Vec<u8>,
        counted: u32,
        ends_stream: bool,
    },
    Headers {
        stream: u32,
        block: Vec<u8>,
        ends_block: bool,
        ends_stream: bool,
    },
    Continuation(u32, Vec<u8>, bool),
    Priority(u32),
    Reset(u32, u32),
    Settings(Vec<Setting>),
    SettingsAck,
    Ping([u8; 8]),
    PingAck([u8; 8]),
    Goaway(u32, u32),
    WindowUpdate(u32, u32),
    PriorityUpdate(u32, Vec<u8>),
    Unknown(u8, u32),
    /// A frame for which only a stream ends.
    Refused(Error),
}

/// Everything that a reader finds, and the error that ended it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub frames: Vec<Seen>,
    /// The last frame is `DATA` and has not ended.
    pub is_open: bool,
    pub end: Option<Error>,
}

impl Reading {
    fn add(&mut self, frame: Frame<'_>) {
        let seen = match frame {
            Frame::Data(data) => {
                assert_eq!(data.starts_frame, !self.is_open);
                assert!(data.ends_frame || !data.ends_stream);
                assert!(data.text.len() <= data.counted as usize);
                if data.starts_frame {
                    self.frames.push(Seen::Data {
                        stream: data.stream,
                        text: Vec::new(),
                        counted: 0,
                        ends_stream: false,
                    });
                }
                let Some(Seen::Data {
                    stream,
                    text,
                    counted,
                    ends_stream,
                }) = self.frames.last_mut()
                else {
                    panic!("a part of DATA without a start");
                };
                assert!(!*ends_stream && *stream == data.stream);
                text.extend_from_slice(data.text);
                *counted += data.counted;
                *ends_stream = data.ends_stream;
                assert!(text.len() <= data.frame_text);
                assert!(!data.ends_frame || text.len() == data.frame_text);
                self.is_open = !data.ends_frame;
                return;
            }
            Frame::Headers {
                stream,
                block,
                ends_block,
                ends_stream,
            } => Seen::Headers {
                stream,
                block: block.to_vec(),
                ends_block,
                ends_stream,
            },
            Frame::Continuation {
                stream,
                block,
                ends_block,
            } => Seen::Continuation(stream, block.to_vec(), ends_block),
            Frame::Priority { stream } => Seen::Priority(stream),
            Frame::Reset { stream, code } => Seen::Reset(stream, code),
            Frame::Settings(settings) => Seen::Settings(settings.iter().collect()),
            Frame::SettingsAck => Seen::SettingsAck,
            Frame::Ping(bytes) => Seen::Ping(bytes),
            Frame::PingAck(bytes) => Seen::PingAck(bytes),
            Frame::Goaway { last, code } => Seen::Goaway(last, code),
            Frame::WindowUpdate { stream, increment } => Seen::WindowUpdate(stream, increment),
            Frame::PriorityUpdate { stream, value } => Seen::PriorityUpdate(stream, value.to_vec()),
            Frame::Unknown { kind, length } => Seen::Unknown(kind, length),
        };
        assert!(!self.is_open, "a frame inside DATA");
        self.frames.push(seen);
    }
}

/// Read frames that arrive in these parts, as a connection does it: what the reader
/// leaves waits for the next part.
pub fn read_frames<'a>(parts: impl IntoIterator<Item = &'a [u8]>, most_block: usize) -> Reading {
    let mut reader = Reader::new(most_block);
    let (mut reading, mut waiting) = (Reading::default(), Vec::new());
    for part in parts {
        waiting.extend_from_slice(part);
        let mut input = &waiting[..];
        loop {
            let before = input.len();
            let frame = reader.next(&mut input);
            match frame {
                Ok(Some(frame)) => reading.add(frame),
                Ok(None) => break,
                Err(error @ Error::Stream(..)) => reading.frames.push(Seen::Refused(error)),
                Err(error) => {
                    reading.end = Some(error);
                    return reading;
                }
            }
            // An empty part of DATA is the end of a frame whose head was read before.
            assert!(input.len() < before || matches!(frame, Ok(Some(Frame::Data(_)))));
        }
        let left = input.len();
        assert!(
            left < HEAD_BYTES + MOST_PAYLOAD as usize,
            "{left} bytes wait"
        );
        waiting.drain(..waiting.len() - left);
    }
    reading
}

/// The bytes in parts whose sizes repeat.
pub fn parts<'a>(mut bytes: &'a [u8], sizes: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
    let mut sizes = sizes.iter().cycle();
    std::iter::from_fn(move || {
        let size = sizes
            .next()
            .map_or(usize::MAX, |&size| usize::from(size) + 1);
        let part;
        (part, bytes) = bytes.split_at(size.min(bytes.len()));
        (!part.is_empty()).then_some(part)
    })
}

/// Any frames are read in the same way however they are cut, the plain reading
/// agrees, and what was read can be written and read again.
pub fn check_frames(input: &[u8]) {
    const START: &[u8] = &[0, 0, 0, kind::SETTINGS, 0, 0, 0, 0, 0];
    let Some((sizes, rest)) = input.split_at_checked(4) else {
        return;
    };
    // Without this most inputs would end at the first frame.
    let has_start = sizes[0] & 1 == 0;
    let bytes = [if has_start { START } else { &[] }, rest].concat();
    let most_block = 16 << (sizes[1] & 15);

    let whole = read_frames([&bytes[..]], most_block);
    assert_eq!(whole, read_frames(parts(&bytes, &[0]), most_block));
    assert_eq!(whole, read_frames(parts(&bytes, sizes), most_block));

    let (plain, is_cut) = plain_frames(&bytes, most_block);
    let mut frames = whole.frames.clone();
    if is_cut {
        // The reader may know enough of the last frame already.
        assert!(frames.len() <= plain.frames.len() + 1);
        frames.truncate(plain.frames.len());
        assert_eq!(frames, plain.frames);
    } else {
        assert_eq!(whole, plain);
    }

    let written = write_frames(&frames);
    let again = read_frames([&written[..]], usize::MAX);
    frames.retain(|frame| !matches!(frame, Seen::Refused(_)));
    assert_eq!(again.frames, frames);
    assert_eq!(again.end, None);
}

/// Sections 4 and 6 of RFC 9113, for frames that are there as a whole. The second
/// value tells that the last one is not.
fn plain_frames(mut bytes: &[u8], most_block: usize) -> (Reading, bool) {
    let mut reading = Reading::default();
    // The stream, the bytes and the number of frames.
    let mut open: Option<(u32, usize, usize)> = None;
    while !bytes.is_empty() {
        let Some((&head, rest)) = bytes.split_first_chunk::<9>() else {
            return (reading, true);
        };
        let [high, middle, low, kind, flags, stream @ ..] = head;
        let length = u32::from_be_bytes([0, high, middle, low]) as usize;
        let Some((payload, rest)) = rest.split_at_checked(length) else {
            return (reading, true);
        };
        bytes = rest;
        let stream = u32::from_be_bytes(stream) & 0x7fff_ffff;
        let has = |flag: u8| flags & flag != 0;
        let read = plain_frame(kind, flags, stream, payload);

        let is_first = reading.frames.is_empty();
        let is_block = kind == kind::HEADERS || kind == kind::CONTINUATION;
        let (_, before, count) = open.unwrap_or_default();
        let rule = if is_first && (kind != kind::SETTINGS || has(flag::ACK)) {
            Some(Rule::Preface)
        } else if open.is_some_and(|open| kind != kind::CONTINUATION || open.0 != stream) {
            Some(Rule::OpenBlock)
        } else if open.is_none() && kind == kind::CONTINUATION {
            Some(Rule::NoOpenBlock)
        } else if is_block && before + length > most_block {
            Some(Rule::LargeBlock)
        } else if is_block && count == most_block / 16_384 + 8 && !has(flag::END_HEADERS) {
            Some(Rule::LongBlock)
        } else if length > 16_384 {
            Some(Rule::TooLarge)
        } else {
            None
        };
        let seen = match rule.map_or(read, |rule| Err(Error::Connection(rule))) {
            Ok(seen) => seen,
            Err(error @ Error::Stream(..)) => Seen::Refused(error),
            Err(error) => {
                reading.end = Some(error);
                return (reading, false);
            }
        };
        reading.frames.push(seen);
        if is_block {
            open = (!has(flag::END_HEADERS)).then_some((stream, before + length, count + 1));
        }
    }
    (reading, false)
}

fn plain_frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Result<Seen, Error> {
    let has = |flag: u8| flags & flag != 0;
    let fail = |rule| Err(Error::Connection(rule));
    let number = |at: usize| u32::from_be_bytes(payload[at..at + 4].try_into().unwrap());
    let (length, last_31) = (payload.len(), 0x7fff_ffff);
    let needs_stream = matches!(kind, 0..=3);
    let needs_connection = matches!(kind, 4 | 6 | 7 | 16);
    if kind == kind::PUSH_PROMISE {
        return fail(Rule::Push);
    }
    if needs_stream && stream == 0 {
        return fail(Rule::NeedsStream);
    }
    if needs_connection && stream != 0 {
        return fail(Rule::NeedsConnection);
    }
    Ok(match kind {
        kind::DATA | kind::HEADERS => {
            let mut text = payload.to_vec();
            let mut padding = 0;
            if has(flag::PADDED) {
                if text.is_empty() {
                    return fail(Rule::Size);
                }
                padding = usize::from(text.remove(0));
            }
            if kind == kind::HEADERS && has(flag::PRIORITY) {
                if text.len() < 5 {
                    return fail(Rule::Size);
                }
                text.drain(..5);
            }
            if padding > text.len() {
                return fail(Rule::Padding);
            }
            text.truncate(text.len() - padding);
            let ends_stream = has(flag::END_STREAM);
            if kind == kind::DATA {
                let counted = u32::try_from(length).unwrap();
                Seen::Data {
                    stream,
                    text,
                    counted,
                    ends_stream,
                }
            } else {
                let ends_block = has(flag::END_HEADERS);
                Seen::Headers {
                    stream,
                    block: text,
                    ends_block,
                    ends_stream,
                }
            }
        }
        kind::PRIORITY if length != 5 => return Err(Error::Stream(stream, Rule::Size)),
        kind::PRIORITY => Seen::Priority(stream),
        kind::RST_STREAM | kind::WINDOW_UPDATE if length != 4 => return fail(Rule::Size),
        kind::RST_STREAM => Seen::Reset(stream, number(0)),
        kind::SETTINGS if has(flag::ACK) && length == 0 => Seen::SettingsAck,
        kind::SETTINGS if !has(flag::ACK) && length > 32 * 6 => return fail(Rule::ManySettings),
        kind::SETTINGS if has(flag::ACK) && length > 32 * 6 => return fail(Rule::ManySettings),
        kind::SETTINGS if has(flag::ACK) || length % 6 != 0 => return fail(Rule::Size),
        kind::SETTINGS => {
            let mut settings = Vec::new();
            for at in (0..length).step_by(6) {
                let id = u16::from_be_bytes([payload[at], payload[at + 1]]);
                settings.push(plain_setting(id, number(at + 2)).map_err(Error::Connection)?);
            }
            Seen::Settings(settings)
        }
        kind::PING if length != 8 => return fail(Rule::Size),
        kind::PING if has(flag::ACK) => Seen::PingAck(payload.try_into().unwrap()),
        kind::PING => Seen::Ping(payload.try_into().unwrap()),
        kind::GOAWAY if length < 8 => return fail(Rule::Size),
        kind::GOAWAY => Seen::Goaway(number(0) & last_31, number(4)),
        kind::WINDOW_UPDATE => match (number(0) & last_31, stream) {
            (0, 0) => return fail(Rule::NoIncrement),
            (0, _) => return Err(Error::Stream(stream, Rule::NoIncrement)),
            (increment, _) => Seen::WindowUpdate(stream, increment),
        },
        kind::CONTINUATION => Seen::Continuation(stream, payload.to_vec(), has(flag::END_HEADERS)),
        kind::PRIORITY_UPDATE if length < 4 => return fail(Rule::Size),
        kind::PRIORITY_UPDATE if number(0) & last_31 == 0 => return fail(Rule::NeedsStream),
        kind::PRIORITY_UPDATE if payload[3] & 1 == 0 => return fail(Rule::IdlePush),
        kind::PRIORITY_UPDATE if length <= 4 + 128 => {
            Seen::PriorityUpdate(number(0) & last_31, payload[4..].to_vec())
        }
        _ => Seen::Unknown(kind, u32::try_from(length).unwrap()),
    })
}

fn plain_setting(id: u16, value: u32) -> Result<Setting, Rule> {
    match (id, value) {
        (2 | 8 | 9, 2..) => return Err(Rule::Switch),
        (4, 0x8000_0000..) => return Err(Rule::InitialWindowSize),
        (5, ..=16_383 | 16_777_216..) => return Err(Rule::MaxFrameSize),
        _ => {}
    }
    Ok(match id {
        1 => Setting::HeaderTableSize(value),
        2 => Setting::EnablePush(value == 1),
        3 => Setting::MaxConcurrentStreams(value),
        4 => Setting::InitialWindowSize(value),
        5 => Setting::MaxFrameSize(value),
        6 => Setting::MaxHeaderListSize(value),
        8 => Setting::EnableConnectProtocol(value == 1),
        9 => Setting::NoRfc7540Priorities(value == 1),
        _ => Setting::Unknown(id, value),
    })
}

/// Write frames with the functions of the crate, and with a plain head where a
/// server has no use for one.
pub fn write_frames(frames: &[Seen]) -> Vec<u8> {
    let mut output = Vec::new();
    for frame in frames {
        match frame {
            Seen::Data {
                stream,
                text,
                counted,
                ends_stream,
            } => {
                write_data(&mut output, *stream, text, *counted, *ends_stream);
            }
            Seen::Headers {
                stream,
                block,
                ends_block,
                ends_stream,
            } => {
                let start = output.len();
                write::headers(&mut output, *stream, *ends_stream, MOST_PAYLOAD, |output| {
                    output.extend_from_slice(block);
                });
                if !ends_block {
                    output[start + 4] &= !flag::END_HEADERS;
                }
            }
            Seen::Continuation(stream, block, ends_block) => {
                let flags = if *ends_block { flag::END_HEADERS } else { 0 };
                write_any(&mut output, kind::CONTINUATION, flags, *stream, block);
            }
            Seen::Priority(stream) => {
                write_any(&mut output, kind::PRIORITY, 0, *stream, &[0, 0, 0, 0, 15]);
            }
            Seen::Reset(stream, code) => {
                write_any(
                    &mut output,
                    kind::RST_STREAM,
                    0,
                    *stream,
                    &code.to_be_bytes(),
                );
            }
            Seen::Settings(settings) => write::settings(&mut output, settings),
            Seen::SettingsAck => write::settings_ack(&mut output),
            Seen::Ping(bytes) => write::ping(&mut output, *bytes),
            Seen::PingAck(bytes) => write::ping_ack(&mut output, *bytes),
            Seen::Goaway(last, code) => {
                let payload = [last.to_be_bytes(), code.to_be_bytes()].concat();
                write_any(&mut output, kind::GOAWAY, 0, 0, &payload);
            }
            Seen::WindowUpdate(stream, increment) => {
                write::window_update(&mut output, *stream, *increment);
            }
            Seen::PriorityUpdate(stream, value) => {
                let payload = [&stream.to_be_bytes(), &value[..]].concat();
                write_any(&mut output, kind::PRIORITY_UPDATE, 0, 0, &payload);
            }
            Seen::Unknown(kind, length) => {
                // A priority that is too long needs a stream to be one.
                write_any(&mut output, *kind, 0, 0, &vec![1; *length as usize]);
            }
            Seen::Refused(_) => {}
        }
    }
    output
}

fn write_data(output: &mut Vec<u8>, stream: u32, text: &[u8], counted: u32, ends_stream: bool) {
    let length = u32::try_from(text.len()).unwrap();
    if counted == length {
        write::data(output, stream, length, ends_stream);
        output.extend_from_slice(text);
        return;
    }
    let padding = usize::try_from(counted - length - 1).unwrap();
    let flags = flag::PADDED | if ends_stream { flag::END_STREAM } else { 0 };
    let before = [u8::try_from(padding).unwrap()];
    let payload = [&before, text, &vec![0; padding]].concat();
    write_any(output, kind::DATA, flags, stream, &payload);
}

/// Write any frame, whether a server would send it or not.
pub fn write_any(output: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    let length = u32::try_from(payload.len()).unwrap();
    let head = Head {
        length,
        kind,
        flags,
        stream,
    };
    assert_eq!(frame::Head::read(head.to_bytes()), head);
    output.extend_from_slice(&head.to_bytes());
    output.extend_from_slice(payload);
}
