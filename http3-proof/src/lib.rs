//! A proof that Pitu can serve HTTP/3. It is not the server.
//!
//! QUIC comes from quinn, HTTP/3 from `pitu-http`, and certificates from Pitu itself.
//! [`Server`] has one thread that receives every datagram and one thread for each
//! core, like Pitu for TCP. [RFC 0006] has the design.
//!
//! [RFC 0006]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0006-http3.md

mod connection;
mod handshake;
mod ids;
mod receive;
mod server;
mod socket;

pub use server::{MOST_UNPROVEN, Server, Settings};
