//! The layer between QUIC and a request: HTTP/3 (RFC 9114) and QPACK (RFC 9204).
//!
//! Pitu does not use this yet. [RFC 0006] has the design and the reasons.
//!
//! QUIC itself comes from a library and is not known here. Everything gets the
//! bytes of one stream, in parts of any size, and decides without a socket or a
//! clock:
//!
//! - [`stream`] says what a one-way stream is for,
//! - [`control`] reads the control stream of a visitor, and writes ours,
//! - [`request`] takes a request stream apart into head, body and trailers,
//! - [`qpack`] unpacks and packs the headers.
//!
//! The rules for names, values and pseudo-headers are the same as in HTTP/2, so they
//! are not here.
//!
//! [RFC 0006]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0006-http3.md

pub mod control;
mod error;
pub mod frame;
pub mod qpack;
pub mod request;
pub mod stream;
pub mod varint;

pub use error::{Code, Error};
