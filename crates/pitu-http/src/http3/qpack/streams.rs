//! The two streams that keep the tables of both sides equal. See RFC 9204, sections
//! 4.3 and 4.4.
//!
//! Without a table there is nothing to say on them, and Pitu never opens its own. A
//! visitor may open both, and they must stay open.

use crate::http3::Code;

/// The size of the table becomes zero, which it is already.
const NO_CAPACITY: u8 = 0x20;
/// The most bytes of a stream number after the first one.
const MOST_MORE: u8 = 9;

/// Checks what a visitor wants to put into our table.
#[derive(Debug, Clone, Copy, Default)]
pub struct EncoderStream;

impl EncoderStream {
    /// Read the next part of the stream.
    ///
    /// # Errors
    ///
    /// Returns an error for everything that needs a table.
    pub fn read(self, input: &[u8]) -> Result<(), Code> {
        let is_nothing = input.iter().all(|&byte| byte == NO_CAPACITY);
        is_nothing.then_some(()).ok_or(Code::EncoderStreamError)
    }
}

/// Checks what a visitor reports about its own table.
#[derive(Debug, Clone, Copy, Default)]
pub struct DecoderStream {
    /// The bytes of a stream number so far, without the first one.
    more: Option<u8>,
}

impl DecoderStream {
    /// Read the next part of the stream.
    ///
    /// # Errors
    ///
    /// Returns an error for a report about an entry, because Pitu never sent one. That
    /// a request was cancelled is no mistake, and means nothing here.
    pub fn read(&mut self, input: &[u8]) -> Result<(), Code> {
        for &byte in input {
            self.more = match self.more {
                None if byte & 0xc0 != 0x40 => return Err(Code::DecoderStreamError),
                None => (byte == 0x7f).then_some(0),
                Some(MOST_MORE) => return Err(Code::DecoderStreamError),
                Some(more) => (byte & 0x80 != 0).then_some(more + 1),
            };
        }
        Ok(())
    }
}
