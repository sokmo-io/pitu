//! Header compression for HTTP/2. See RFC 7541.
//!
//! Each side of a connection has a [`Decoder`] for what arrives and an [`Encoder`]
//! for what it sends. Both keep a table of earlier headers. It takes memory when the
//! first header goes into it, and never more than [`TABLE_BYTES`] and a kilobyte for
//! the list of entries.
//!
//! What HTTP/3 needs too is in [`fields`].

mod decoder;
mod dynamic_table;
mod encoder;
mod static_table;

use std::fmt;

use crate::fields;

pub use decoder::{Decoder, Field};
pub use encoder::{Block, Encoder, Indexing};

/// The size of both tables. It is what every connection starts with, and Pitu never
/// announces another size or uses more when the visitor offers it.
pub const TABLE_BYTES: usize = 4096;

/// Why a header block cannot be read. The two tables differ after that, so the
/// connection has to end, with `COMPRESSION_ERROR` if the block breaks a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A number or a text is malformed.
    Coding(fields::Error),
    /// There is no entry with this index.
    Index,
    /// The table should become larger than [`TABLE_BYTES`].
    TableSize,
    /// The size of the table changes after the first header, or more than twice.
    SizeUpdate,
    /// The block breaks no rule and is too much work.
    Work,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Coding(error) => return error.fmt(f),
            Self::Index => "a header has an index without an entry",
            Self::TableSize => "the header table should become too large",
            Self::SizeUpdate => "the header table changes its size at the wrong place",
            Self::Work => "the headers are too much work",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Coding(error) => Some(error),
            _ => None,
        }
    }
}

impl From<fields::Error> for Error {
    fn from(error: fields::Error) -> Self {
        Self::Coding(error)
    }
}
