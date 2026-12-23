//! The first parts of HTTP/2 for visitors. Pitu does not use them yet.
//!
//! [RFC 0005] has the design. These parts get bytes and decide, without a socket, a
//! clock or a stream:
//!
//! - [`frame`] reads and writes the frames of RFC 9113,
//! - [`hpack`] packs and unpacks headers, as RFC 7541 describes it.
//!
//! [RFC 0005]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0005-http2-for-visitors.md

pub mod frame;
pub mod hpack;
