//! What the one-way streams of a visitor are for. See RFC 9114, section 6.2.

use bytes::{Buf, Bytes};

use super::{Code, varint};

const CONTROL: u64 = 0x00;
const PUSH: u64 = 0x01;
const ENCODER: u64 = 0x02;
const DECODER: u64 = 0x03;

/// The purpose of a one-way stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Settings, and news about the whole connection. See
    /// [`control`](super::control).
    Control,
    /// Entries for our table of headers. See
    /// [`EncoderStream`](super::qpack::EncoderStream).
    Encoder,
    /// Reports about the visitor's table of headers. See
    /// [`DecoderStream`](super::qpack::DecoderStream).
    Decoder,
    /// Every other purpose. Stop reading, because the visitor may send such a stream
    /// and nobody knows what it means.
    Unknown,
}

/// Reads the number that a one-way stream starts with.
#[derive(Debug, Clone, Default)]
pub struct Start {
    bytes: [u8; varint::LONGEST],
    filled: usize,
}

impl Start {
    /// The purpose of the stream. `None` means that all of `input` was used and more
    /// has to come. The stream may also end before that.
    ///
    /// # Errors
    ///
    /// Returns an error for a push, which only a server may send.
    pub fn read(&mut self, input: &mut Bytes) -> Result<Option<Kind>, Code> {
        loop {
            if let Some((number, _)) = varint::read(&self.bytes[..self.filled]) {
                return match number {
                    CONTROL => Ok(Some(Kind::Control)),
                    PUSH => Err(Code::StreamCreationError),
                    ENCODER => Ok(Some(Kind::Encoder)),
                    DECODER => Ok(Some(Kind::Decoder)),
                    _ => Ok(Some(Kind::Unknown)),
                };
            }
            if input.is_empty() {
                return Ok(None);
            }
            self.bytes[self.filled] = input.get_u8();
            self.filled += 1;
        }
    }
}

/// The streams that a visitor may open only once, and never close.
#[derive(Debug, Clone, Default)]
pub struct Opened {
    kinds: Vec<Kind>,
}

impl Opened {
    /// A stream of this kind was opened.
    ///
    /// # Errors
    ///
    /// Returns an error if there is one already.
    pub fn add(&mut self, kind: Kind) -> Result<(), Code> {
        if kind == Kind::Unknown {
            return Ok(());
        }
        if self.kinds.contains(&kind) {
            return Err(Code::StreamCreationError);
        }
        self.kinds.push(kind);
        Ok(())
    }
}

/// Add the start of our control stream. A SETTINGS frame has to follow.
pub fn write_control(out: &mut Vec<u8>) {
    varint::write(CONTROL, out);
}
