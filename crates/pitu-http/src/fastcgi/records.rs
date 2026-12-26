//! Takes the records of PHP-FPM apart.

use super::{END, HEADER, REQUEST, STDERR, STDOUT, VERSION};
use crate::Refusal;

/// The content of the last record: a number that means nothing for a web server, and whether
/// the request was done.
const RESULT: usize = 8;
const DONE: u8 = 0;

/// A part of what PHP-FPM sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Of the answer.
    Out(&'a [u8]),
    /// Of a message for the log.
    Error(&'a [u8]),
    /// The request is over. Nothing counts after this.
    End,
}

/// Reads records that arrive in parts.
///
/// A record that belongs to another request, is of a kind that nobody asked for or says that
/// the request was refused is an error. One without content says nothing.
#[derive(Debug, Clone, Default)]
pub struct Records {
    /// The start of a record, and how much of it is there.
    start: [u8; HEADER],
    known: usize,
    /// Bytes of its content that are still to come, and those behind it.
    left: usize,
    padding: usize,
    result: [u8; RESULT],
    ended: bool,
}

impl Records {
    /// Take the next piece from the start of `bytes`. `None` means that they are used up, or
    /// that the request [is over](Self::is_end).
    ///
    /// # Errors
    ///
    /// Returns an error for a record that is not allowed. The result does not depend on how
    /// the bytes were cut into parts, except for the size of the pieces.
    pub fn next<'a>(&mut self, bytes: &mut &'a [u8]) -> Result<Option<Piece<'a>>, Refusal> {
        while !self.ended {
            if self.known < HEADER {
                let part = take(bytes, HEADER - self.known);
                self.start[self.known..self.known + part.len()].copy_from_slice(part);
                self.known += part.len();
                if self.known < HEADER {
                    return Ok(None);
                }
                self.begin()?;
            }
            let kind = self.start[1];
            if self.left > 0 {
                let part = take(bytes, self.left);
                if part.is_empty() {
                    return Ok(None);
                }
                let at = RESULT.saturating_sub(self.left);
                self.left -= part.len();
                match kind {
                    STDOUT => return Ok(Some(Piece::Out(part))),
                    STDERR => return Ok(Some(Piece::Error(part))),
                    // `begin` lets only the last record through, with this length.
                    _ => self.result[at..at + part.len()].copy_from_slice(part),
                }
                if self.left > 0 {
                    return Ok(None);
                }
            }
            if kind == END {
                self.ended = self.result[4] == DONE;
                return if self.ended {
                    Ok(Some(Piece::End))
                } else {
                    Err(Refusal::Record)
                };
            }
            self.padding -= take(bytes, self.padding).len();
            if self.padding > 0 {
                return Ok(None);
            }
            self.known = 0;
        }
        Ok(None)
    }

    /// Whether the last record was read.
    pub fn is_end(&self) -> bool {
        self.ended
    }

    fn begin(&mut self) -> Result<(), Refusal> {
        let [version, kind, request @ .., high, low, padding, _] = self.start;
        self.left = usize::from(u16::from_be_bytes([high, low]));
        self.padding = padding.into();
        let is_known = matches!(kind, STDOUT | STDERR) || (kind == END && self.left == RESULT);
        if version == VERSION && request == REQUEST && is_known {
            Ok(())
        } else {
            Err(Refusal::Record)
        }
    }
}

/// Take at most `most` bytes from the start.
fn take<'a>(bytes: &mut &'a [u8], most: usize) -> &'a [u8] {
    let (part, rest) = bytes.split_at(most.min(bytes.len()));
    *bytes = rest;
    part
}
