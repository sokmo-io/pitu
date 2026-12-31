use std::future::poll_fn;
use std::pin::pin;

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;
use pitu_http::http2::{Connection, Error, Limits};
use pitu_http::visitor::Upload;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until};

/// Run a connection with the clock of the runtime.
pub(super) async fn serve<S, F>(
    io: S,
    application: impl FnMut(Request<Upload>) -> F,
) -> Result<(), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = Response<Full<Bytes>>>,
{
    let mut connection = Connection::new(io, Limits::default(), Instant::now(), application);
    let mut alarm = pin!(sleep_until(Instant::now()));
    poll_fn(|cx| {
        loop {
            let result = connection.poll(cx, Instant::now());
            if result.is_ready() {
                return result;
            }
            let Some(deadline) = connection.deadline() else {
                return result;
            };
            alarm.as_mut().reset(deadline);
            if alarm.as_mut().poll(cx).is_pending() {
                return result;
            }
        }
    })
    .await
}
