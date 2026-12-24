//! What the header compression of HTTP/2 and of HTTP/3 have in common.
//!
//! HPACK (RFC 7541) and QPACK (RFC 9204) write numbers and texts in the same way,
//! and both unpack a few bytes into many. So these parts know nothing of frames,
//! streams or tables:
//!
//! - [`integer`]: numbers that start inside a byte,
//! - [`huffman`] and [`text`]: names and values,
//! - [`Limits`]: how much may come out,
//! - [`request`]: what a list of fields has to be to make a request.

pub mod huffman;
pub mod integer;
mod limits;
pub mod request;
pub mod text;

use std::fmt;

pub use limits::{Count, Excess, Limits, OVERHEAD};

/// Why packed bytes cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes end in the middle of a number or a text.
    Cut,
    /// A number is over [`integer::MOST`], or longer than it could need to be.
    Integer,
    /// The bits after the last symbol are not the start of the end mark, or there
    /// are eight or more.
    Padding,
    /// A text has the end mark inside.
    EndMark,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cut => "a number or a text is cut off",
            Self::Integer => "a number is too large",
            Self::Padding => "the end of a Huffman text is malformed",
            Self::EndMark => "a Huffman text has the end mark inside",
        })
    }
}

impl std::error::Error for Error {}
