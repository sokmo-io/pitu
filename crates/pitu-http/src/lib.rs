//! The HTTP engine of Pitu.
//!
//! The first part is an HTTP/1.1 client for the connections to an application. Pitu
//! uses it unless `application_client = "hyper"` asks for the library that did this
//! before. [RFC 0003] has the plan and the rules.
//!
//! - [`answer`] and [`chunked`] read what an application sends. They get bytes
//!   and decide, without a socket.
//! - [`Connection`] sends one request, and [`Exchange`] is that request on its
//!   way together with its answer. The task that polls it does all the work.
//! - [`Idle`] keeps the connections that can serve another request.
//!
//! The other parts are for the connections of visitors. Pitu uses the first two with
//! `visitor_engine = "pitu-http"`, and the others not yet.
//!
//! - [`request`] reads what a visitor sends over HTTP/1.1, and refuses what is unclear.
//! - [`visitor`] is such a connection, which passes requests on and writes the answers.
//! - [`http2`] is the same over HTTP/2, with many requests at once.
//! - [`http3`] has the first pieces for that version, and [`fields`] what it shares with
//!   HTTP/2.
//!
//! [`fastcgi`] is the client for PHP-FPM, which speaks no HTTP.
//!
//! [`patience`] says how long a visitor may leave bytes waiting. Pitu asks it for both
//! engines.
//!
//! ```
//! use bytes::Bytes;
//! use http::Request;
//! use http_body_util::{BodyExt, Empty};
//! use pitu_http::{Connection, Settings};
//! use tokio::io::{AsyncRead, AsyncWrite};
//!
//! async fn ask<S: AsyncRead + AsyncWrite + Unpin>(
//!     connection: Connection<S>,
//! ) -> Result<(Bytes, Option<Connection<S>>), pitu_http::Error> {
//!     let request = Request::get("/").header("host", "example.com");
//!     let request = request.body(Empty::<Bytes>::new()).expect("a valid request");
//!     let mut exchange = connection.send(request, Settings::default())?;
//!     let head = exchange.head().await?;
//!     assert!(head.status().is_success());
//!     let body = (&mut exchange).collect().await?.to_bytes();
//!     // For the next request, unless something speaks against it.
//!     Ok((body, exchange.into_connection()))
//! }
//! ```
//!
//! # Time
//!
//! Nothing here has a clock, so the caller sets every limit on time. Each future
//! can be dropped and asked for again without losing a byte, so a `timeout` or a
//! `select!` around [`Exchange::head`] or one part of the body is enough.
//! [`Exchange::stage`] tells which side has to act. Dropping the exchange closes
//! the connection.
//!
//! [RFC 0003]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0003-pitu-http.md

pub mod answer;
pub mod chunked;
mod connection;
mod error;
mod exchange;
pub mod fastcgi;
pub mod fields;
pub mod http2;
pub mod http3;
mod idle;
mod lines;
mod outgoing;
pub mod patience;
pub mod request;
mod room;
pub mod visitor;

pub use connection::Connection;
pub use error::{Error, Refusal};
pub use exchange::{Exchange, Stage};
pub use idle::Idle;

/// How to read an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// The most bytes in the head of an answer. The interim answers before it
    /// may have as many together.
    pub head_bytes: usize,
    /// The most headers in one answer.
    pub headers: usize,
    /// The most bytes to read at once, and so the largest part of a body. More
    /// than 64 KiB has no effect.
    pub part_bytes: usize,
    /// Give each header value memory of its own. Otherwise the values share one
    /// piece with the start of the body, which is faster, but one value that
    /// somebody keeps holds all of it.
    pub separate_values: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            head_bytes: 64 * 1024,
            headers: 100,
            part_bytes: 64 * 1024,
            separate_values: false,
        }
    }
}
