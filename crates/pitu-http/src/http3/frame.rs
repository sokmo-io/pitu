//! The type and length that every frame starts with. See RFC 9114, section 7.

use bytes::{Buf, Bytes};

use super::varint;

const DATA: u64 = 0x00;
const HEADERS: u64 = 0x01;
const CANCEL_PUSH: u64 = 0x03;
const SETTINGS: u64 = 0x04;
const PUSH_PROMISE: u64 = 0x05;
const GOAWAY: u64 = 0x07;
const MAX_PUSH_ID: u64 = 0x0d;
/// PRIORITY, PING, `WINDOW_UPDATE` and CONTINUATION of HTTP/2. QUIC does their work, so
/// they are not allowed anywhere. See section 11.2.1.
const OF_HTTP2: [u64; 4] = [0x02, 0x06, 0x08, 0x09];

/// What a frame is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A part of a body.
    Data,
    /// The packed headers of a message, or its trailers.
    Headers,
    /// One push is not wanted.
    CancelPush,
    /// What the other side can take.
    Settings,
    /// An answer to a request that nobody made. Only a server sends it.
    PushPromise,
    /// The connection will end.
    Goaway,
    /// How many pushes are welcome.
    MaxPushId,
    /// A type that only HTTP/2 has.
    OfHttp2,
    /// Every other type. It has to be ignored.
    Unknown,
}

impl From<u64> for Kind {
    fn from(number: u64) -> Self {
        match number {
            DATA => Self::Data,
            HEADERS => Self::Headers,
            CANCEL_PUSH => Self::CancelPush,
            SETTINGS => Self::Settings,
            PUSH_PROMISE => Self::PushPromise,
            GOAWAY => Self::Goaway,
            MAX_PUSH_ID => Self::MaxPushId,
            number if OF_HTTP2.contains(&number) => Self::OfHttp2,
            _ => Self::Unknown,
        }
    }
}

/// Reads the start of a frame that arrives in parts.
#[derive(Debug, Clone, Default)]
pub(super) struct Start {
    bytes: [u8; 2 * varint::LONGEST],
    filled: usize,
}

impl Start {
    /// The type and length of the next frame. `None` means that all of `input` was
    /// used and more has to come.
    pub fn read(&mut self, input: &mut Bytes) -> Option<(Kind, u64)> {
        loop {
            if let Some((kind, length)) = self.parse() {
                self.filled = 0;
                return Some((kind.into(), length));
            }
            if input.is_empty() {
                return None;
            }
            self.bytes[self.filled] = input.get_u8();
            self.filled += 1;
        }
    }

    fn parse(&self) -> Option<(u64, u64)> {
        let bytes = &self.bytes[..self.filled];
        let (kind, end) = varint::read(bytes)?;
        let (length, _) = varint::read(&bytes[end..])?;
        Some((kind, length))
    }

    /// Whether no frame has started.
    pub fn is_empty(&self) -> bool {
        self.filled == 0
    }
}

/// Bytes that belong together and arrive in parts.
#[derive(Debug, Clone)]
pub(super) struct Gather {
    left: usize,
    bytes: Vec<u8>,
}

impl Gather {
    /// Wait for `length` bytes. They get memory only as they arrive.
    pub fn new(length: usize) -> Self {
        Self {
            left: length,
            bytes: Vec::new(),
        }
    }

    /// All of the bytes, or `None` while some are missing.
    pub fn read(&mut self, input: &mut Bytes) -> Option<Bytes> {
        let part = input.split_to(input.len().min(self.left));
        self.left -= part.len();
        if self.left == 0 && self.bytes.is_empty() {
            return Some(part);
        }
        self.bytes.extend_from_slice(&part);
        (self.left == 0).then(|| std::mem::take(&mut self.bytes).into())
    }
}

/// Take at most `left` bytes from `input`, and count them off.
pub(super) fn take(input: &mut Bytes, left: &mut u64) -> Bytes {
    let most = usize::try_from(*left).unwrap_or(usize::MAX);
    let part = input.split_to(input.len().min(most));
    *left -= part.len() as u64;
    part
}

fn write_start(kind: u64, length: usize, out: &mut Vec<u8>) {
    varint::write(kind, out);
    varint::write(length as u64, out);
}

/// Add a HEADERS frame around headers that were packed with
/// [`qpack`](super::qpack).
pub fn write_headers(packed: &[u8], out: &mut Vec<u8>) {
    write_start(HEADERS, packed.len(), out);
    out.extend_from_slice(packed);
}

/// Add the start of a DATA frame. `length` bytes of the body have to follow.
pub fn write_data(length: usize, out: &mut Vec<u8>) {
    write_start(DATA, length, out);
}

/// Add a SETTINGS frame.
pub(super) fn write_settings(payload: &[u8], out: &mut Vec<u8>) {
    write_start(SETTINGS, payload.len(), out);
    out.extend_from_slice(payload);
}

/// Add a GOAWAY frame. Requests from this stream on are not served, and the visitor
/// can send them again on another connection.
pub fn write_goaway(stream: u64, out: &mut Vec<u8>) {
    let mut payload = Vec::with_capacity(varint::LONGEST);
    varint::write(stream, &mut payload);
    write_start(GOAWAY, payload.len(), out);
    out.extend_from_slice(&payload);
}
