//! HTTP/2 for visitors. Pitu uses it with the setting `visitor_engine`.
//!
//! [RFC 0005] has the design. [`Connection`] serves one visitor in one task, with the
//! same function from a request to its answer as [`visitor`](crate::visitor) for
//! HTTP/1.1:
//!
//! ```
//! use std::future::poll_fn;
//! use std::pin::pin;
//!
//! use bytes::Bytes;
//! use http::{Request, Response};
//! use http_body_util::Full;
//! use pitu_http::http2::{Connection, Error, Limits};
//! use pitu_http::visitor::Upload;
//! use tokio::io::{AsyncRead, AsyncWrite};
//! use tokio::time::{Instant, sleep_until};
//!
//! async fn serve<S: AsyncRead + AsyncWrite + Unpin>(io: S) -> Result<(), Error> {
//!     let hello = |_: Request<Upload>| async { Response::new(Full::<Bytes>::from("hello")) };
//!     let mut connection = Connection::new(io, Limits::default(), Instant::now(), hello);
//!     let mut alarm = pin!(sleep_until(Instant::now()));
//!     poll_fn(|cx| {
//!         loop {
//!             let result = connection.poll(cx, Instant::now());
//!             if result.is_ready() {
//!                 return result;
//!             }
//!             let Some(deadline) = connection.deadline() else {
//!                 return result;
//!             };
//!             alarm.as_mut().reset(deadline);
//!             if alarm.as_mut().poll(cx).is_pending() {
//!                 return result;
//!             }
//!         }
//!     })
//!     .await
//! }
//! ```
//!
//! Nothing here has a clock. The caller says what time it is and comes back at the
//! deadline, because half of the limits are about time.
//!
//! These parts get bytes and decide, without a socket or a stream:
//!
//! - [`frame`] reads and writes the frames of RFC 9113,
//! - [`hpack`] packs and unpacks headers, as RFC 7541 describes it.
//!
//! [RFC 0005]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0005-http2-for-visitors.md

mod connection;
mod credit;
mod error;
pub mod frame;
pub mod hpack;
mod news;
mod output;
mod priority;
mod streams;
mod time;
mod window;
mod work;

pub use connection::{Connection, Deadline, Limits, Unserved};
pub use error::{Error, Limit, Rule};
pub use work::Why;
