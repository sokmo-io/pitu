//! Header compression for HTTP/3. See RFC 9204.
//!
//! Pitu tells every visitor that it keeps no table of earlier headers, and does not
//! use the table that a visitor offers. So nothing here belongs to a connection, a
//! request never waits for another one, and there is no memory that a visitor could
//! fill. RFC 0006 has what that costs.
//!
//! What HTTP/2 needs too is in [`fields`](crate::fields).

mod decoder;
mod encoder;
mod static_table;
mod streams;

pub use decoder::{Field, read};
pub use encoder::Section;
pub use streams::{DecoderStream, EncoderStream};
