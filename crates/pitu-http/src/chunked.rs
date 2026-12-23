//! Reads a chunked body, however it is cut into parts.

use crate::Refusal;

/// The most digits and spaces in the size of a chunk.
pub const MOST_SIZE: usize = 64;
/// The most bytes in the extensions of all chunks together. Nobody uses them.
pub const MOST_EXTENSIONS: usize = 8 * 1024;
/// The most bytes in the lines after the last chunk. They are dropped, because they
/// arrive when every decision about the answer is made.
pub const MOST_TRAILER_BYTES: usize = 8 * 1024;
/// The most lines after the last chunk.
pub const MOST_TRAILERS: usize = 100;

/// How far a chunked body was read.
#[derive(Debug, Clone, Default)]
pub struct Chunks {
    state: State,
    /// What is left of the current chunk.
    left: u64,
    /// Digits and spaces in the current size, or the number of trailers.
    line: usize,
    /// Bytes in all extensions, or in all trailers.
    beside: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    /// Before the first digit of a size.
    #[default]
    Start,
    Size,
    /// Spaces after the size.
    Space,
    Extension,
    SizeFeed,
    Data,
    DataReturn,
    DataFeed,
    /// At the start of a line after the last chunk.
    Line,
    TrailerName,
    TrailerValue,
    TrailerFeed,
    LastFeed,
    End,
}

impl Chunks {
    /// Whether the last chunk and the lines after it were read. Bytes that are left
    /// then do not belong to the body.
    pub fn is_end(&self) -> bool {
        self.state == State::End
    }

    /// The next piece of the body in `input`, which moves on behind it. `None`
    /// means that all of `input` was used, or that the body ended.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the body breaks.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<&'a [u8]>, Refusal> {
        while self.state != State::End {
            if self.state == State::Data {
                let most = usize::try_from(self.left).unwrap_or(usize::MAX);
                let (piece, rest) = input.split_at(input.len().min(most));
                if piece.is_empty() {
                    return Ok(None);
                }
                *input = rest;
                self.left -= piece.len() as u64;
                if self.left == 0 {
                    self.state = State::DataReturn;
                }
                return Ok(Some(piece));
            }
            let Some((&byte, rest)) = input.split_first() else {
                break;
            };
            *input = rest;
            self.state = self.step(byte)?;
        }
        Ok(None)
    }

    fn step(&mut self, byte: u8) -> Result<State, Refusal> {
        let next = self.after(byte)?;
        match next {
            State::Size | State::Space => {
                self.line += 1;
                if self.line > MOST_SIZE {
                    return Err(Refusal::ChunkLine);
                }
            }
            State::Extension => {
                self.beside += 1;
                if self.beside > MOST_EXTENSIONS {
                    return Err(Refusal::ChunkLine);
                }
            }
            State::Data => self.line = 0,
            State::Line if self.state == State::SizeFeed => {
                self.line = 0;
                self.beside = 0;
            }
            State::TrailerName | State::TrailerValue | State::TrailerFeed | State::Line => {
                self.line += usize::from(next == State::Line);
                self.beside += 1;
                if self.beside > MOST_TRAILER_BYTES || self.line > MOST_TRAILERS {
                    return Err(Refusal::TrailersTooLarge);
                }
            }
            _ => {}
        }
        Ok(next)
    }

    fn after(&mut self, byte: u8) -> Result<State, Refusal> {
        Ok(match (self.state, byte) {
            (State::Start | State::Size, b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F') => {
                let digit = char::from(byte).to_digit(16).map_or(0, u64::from);
                let left = self.left.checked_mul(16);
                let left = left.and_then(|left| left.checked_add(digit));
                self.left = left.ok_or(Refusal::ChunkSize)?;
                State::Size
            }
            // Some programs fill the size up to a fixed width.
            (State::Size | State::Space, b' ' | b'\t') => State::Space,
            (State::Size | State::Space, b';') => State::Extension,
            (State::Size | State::Space | State::Extension, b'\r') => State::SizeFeed,
            (State::Extension, byte) if is_text(byte) => State::Extension,
            (State::SizeFeed, b'\n') if self.left == 0 => State::Line,
            (State::SizeFeed, b'\n') => State::Data,
            (State::DataReturn, b'\r') => State::DataFeed,
            (State::DataFeed, b'\n') => State::Start,
            (State::Line, b'\r') => State::LastFeed,
            (State::LastFeed, b'\n') => State::End,
            (State::Line | State::TrailerName, byte) if is_token(byte) => State::TrailerName,
            (State::TrailerName, b':') => State::TrailerValue,
            (State::TrailerValue, b'\r') => State::TrailerFeed,
            (State::TrailerValue, byte) if is_text(byte) => State::TrailerValue,
            (State::TrailerFeed, b'\n') => State::Line,
            (State::DataReturn | State::DataFeed, _) => return Err(Refusal::ChunkEnd),
            (
                State::Line
                | State::TrailerName
                | State::TrailerValue
                | State::TrailerFeed
                | State::LastFeed,
                _,
            ) => return Err(Refusal::Trailer),
            _ => return Err(Refusal::ChunkSize),
        })
    }
}

/// What the value of a header may have. A line feed alone would end the line for
/// some programs.
fn is_text(byte: u8) -> bool {
    byte == b'\t' || (byte >= b' ' && byte != 0x7f)
}

/// What the name of a header may have. See RFC 9110, section 5.6.2.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}
