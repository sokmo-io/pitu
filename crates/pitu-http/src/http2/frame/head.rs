//! The nine bytes before each frame. See RFC 9113, section 4.1.

use super::{HEAD_BYTES, MOST_31_BITS};

/// The types of frames.
#[allow(missing_docs, reason = "the names are those of the standard")]
pub mod kind {
    pub const DATA: u8 = 0x0;
    pub const HEADERS: u8 = 0x1;
    pub const PRIORITY: u8 = 0x2;
    pub const RST_STREAM: u8 = 0x3;
    pub const SETTINGS: u8 = 0x4;
    pub const PUSH_PROMISE: u8 = 0x5;
    pub const PING: u8 = 0x6;
    pub const GOAWAY: u8 = 0x7;
    pub const WINDOW_UPDATE: u8 = 0x8;
    pub const CONTINUATION: u8 = 0x9;
    /// RFC 9218, section 7.1.
    pub const PRIORITY_UPDATE: u8 = 0x10;
}

/// The flags of frames. Each one has a meaning for some types only.
#[allow(missing_docs, reason = "the names are those of the standard")]
pub mod flag {
    pub const ACK: u8 = 0x1;
    pub const END_STREAM: u8 = 0x1;
    pub const END_HEADERS: u8 = 0x4;
    pub const PADDED: u8 = 0x8;
    pub const PRIORITY: u8 = 0x20;
}

/// What stands before the payload of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The bytes after the head, at most 2^24 - 1.
    pub length: u32,
    /// One of [`kind`], or a type that nobody here knows.
    pub kind: u8,
    /// Some of [`flag`]. Unknown ones have no effect.
    pub flags: u8,
    /// The stream, or 0 for the connection.
    pub stream: u32,
}

impl Head {
    /// Read a head. The reserved bit is ignored.
    pub fn read(bytes: [u8; HEAD_BYTES]) -> Self {
        let [a, b, c, kind, flags, stream @ ..] = bytes;
        Self {
            length: u32::from_be_bytes([0, a, b, c]),
            kind,
            flags,
            stream: u32::from_be_bytes(stream) & MOST_31_BITS,
        }
    }

    /// The bytes of a head.
    pub fn to_bytes(self) -> [u8; HEAD_BYTES] {
        debug_assert!(self.length < 1 << 24, "a frame of {} bytes", self.length);
        let mut bytes = [0; HEAD_BYTES];
        bytes[..3].copy_from_slice(&self.length.to_be_bytes()[1..]);
        bytes[3] = self.kind;
        bytes[4] = self.flags;
        bytes[5..].copy_from_slice(&self.stream.to_be_bytes());
        bytes
    }

    /// Whether it has this flag.
    pub fn has(self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}
