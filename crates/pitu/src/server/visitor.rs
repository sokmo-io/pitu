//! Visitors over HTTP/1.1 through [`pitu_http`], which `visitor_engine` turns on.
//! `http2` has those over HTTP/2.
//!
//! One task serves a connection. A quiet one has no buffer, so nothing has to be taken
//! back from the engine as with hyper.

mod http2;

use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, PoisonError, Weak};
use std::task::{Context, Poll};

use http::{Request, Response, StatusCode};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::ext::ReasonPhrase;
use pitu_http::Refusal;
use pitu_http::answer::Reason;
use pitu_http::request::{Limits, status};
use pitu_http::visitor::{self, Connection, Error, Next};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use super::{Agreed, BoxError, Facts, Gateway, Origin, Reply, amount, reply};
use crate::dates;
use crate::early::Early;
use crate::failures::{AnswerFault, Reason as Why};
use crate::parts;
use crate::request::MOST_HEADERS;
use crate::watch::{Alarm, ClientSocket, Observe, Watch, Watched};

/// The body of a request, from the engine that read it.
pub(super) enum Arriving {
    Hyper(Incoming),
    /// Over HTTP/2.
    Held(parts::Upload),
    Own(visitor::Upload),
    /// Only while collecting metrics. Discards by an engine never pass here.
    Measured(Box<Self>, Weak<AtomicU64>),
}

impl Body for Arriving {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match self.get_mut() {
            Self::Measured(body, count) => {
                let frame = Pin::new(body).poll_frame(cx);
                if let Poll::Ready(Some(Ok(part))) = &frame {
                    if let (Some(bytes), Some(counter)) = (part.data_ref(), count.upgrade()) {
                        let total = counter.load(Relaxed).saturating_add(bytes.len() as u64);
                        counter.store(total, Relaxed);
                    }
                }
                frame
            }
            Self::Hyper(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Held(body) => Pin::new(body).poll_frame(cx),
            Self::Own(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Measured(body, _) => body.is_end_stream(),
            Self::Hyper(body) => body.is_end_stream(),
            Self::Held(body) => body.is_end_stream(),
            Self::Own(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Measured(body, _) => body.size_hint(),
            Self::Hyper(body) => body.size_hint(),
            Self::Held(body) => body.size_hint(),
            Self::Own(body) => body.size_hint(),
        }
    }
}

impl Gateway {
    /// Serve HTTP/1.1, with or without TLS, until the connection ends or a limit on
    /// time passes.
    pub(super) async fn visitor<S: ClientSocket>(
        self: Arc<Self>,
        stream: S,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let watch = self.watch();
        let socket = Watched::new(stream, Arc::clone(&watch));
        let connection = Connection::new(socket, self.head_limits()).dated(dates::now);
        let goodbye = connection.goodbye();
        let agreed = Agreed::default();
        let mut stop = pin!(async {
            let _ = stopping.wait_for(|&stop| stop).await;
        });
        let mut stopped = false;
        let mut alarm = Alarm::default();
        let socket = {
            let mut serving = pin!(self.requests(connection, origin, &watch, &agreed));
            poll_fn(|cx| {
                if !stopped && stop.as_mut().poll(cx).is_ready() {
                    stopped = true;
                    goodbye.say();
                }
                if let Poll::Ready(socket) = serving.as_mut().poll(cx) {
                    return Poll::Ready(socket);
                }
                match watch.deadline_with(|| self.view.live().head_time()) {
                    Some(deadline) => alarm.poll(cx, deadline).map(|()| {
                        watch.expire();
                        None
                    }),
                    None => Poll::Pending,
                }
            })
            .await
        };
        let tunnel = agreed.into_inner().unwrap_or_else(PoisonError::into_inner);
        if let (Some(socket), Some(tunnel)) = (socket, tunnel) {
            // On the heap, because few connections ever need that memory.
            Box::pin(tunnel.run(socket, watch)).await;
        }
    }

    /// Answer one request after the other. Returns the socket if a WebSocket follows.
    async fn requests<S: ClientSocket>(
        self: &Arc<Self>,
        mut connection: Connection<Watched<S, Watch>>,
        origin: &Origin,
        watch: &Arc<Watch>,
        agreed: &Agreed,
    ) -> Option<Early<S>> {
        loop {
            connection.arrival().await.ok()?;
            // A reload can have changed them while the connection was quiet.
            connection.limit(self.head_limits());
            let refused = |refusal| {
                self.view.live().refused_without_site();
                words(refusal)
            };
            let head = match connection.head_with_events(refused).await {
                Ok(Some(head)) => head,
                Ok(None) | Err(Error::Refused(_)) => break,
                Err(_) => return None,
            };
            let application = |request: Request<visitor::Upload>| async move {
                let facts = Facts {
                    origin,
                    many: false,
                    tells_room: false,
                    agreed: Some(agreed),
                    uploading: None,
                };
                let request = request.map(Arriving::Own);
                finish(self.answer(request, facts, Arc::clone(watch)).await)
            };
            // On the heap, so that a quiet connection does not keep room for it.
            let answered = Box::pin(connection.answer(head, application)).await;
            if matches!(answered, Ok(Next::Request)) {
                // A chunked body does not know that its last part was the last.
                watch.body_ended();
            }
            if !connection.is_quiet() {
                // The next request came with this one, so its time runs already.
                watch.received(&[]);
            }
            match answered {
                Ok(Next::Request) => {}
                Ok(Next::Close) => break,
                Ok(Next::Tunnel) => {
                    let (socket, unread) = connection.into_tunnel();
                    return Some(Early::new(socket.into_socket(), unread.into()));
                }
                // No application causes this: what it sends was checked before.
                Err(Error::Answer(_)) => {
                    self.log
                        .note(None, Why::Refused(AnswerFault::CannotSend), 0);
                    connection.refuse(StatusCode::BAD_GATEWAY).await.ok()?;
                    break;
                }
                Err(_) => return None,
            }
        }
        // The socket waits for a visitor who may still be sending.
        let (mut socket, _) = connection.into_tunnel();
        let _ = socket.shutdown().await;
        None
    }

    fn head_limits(&self) -> Limits {
        head_limits(self.view.current().server())
    }
}

/// Limits for the HTTP/1.1 request reader, also used by `pitu plan`.
pub fn head_limits(server: &crate::config::Server) -> Limits {
    Limits {
        head_bytes: amount(server.header_kib) << 10,
        headers: MOST_HEADERS,
    }
}

/// What a visitor hears about a request that the engine refused.
fn words(refusal: Refusal) -> Option<Response<Bytes>> {
    status(refusal).map(reply::short)
}

/// Add what hyper adds to an answer on its own.
fn finish(mut response: Response<Reply>) -> Response<Reply> {
    if let Some(reason) = response.extensions_mut().remove::<ReasonPhrase>() {
        // Both allow the same characters.
        if let Ok(reason) = reason.as_bytes().try_into() {
            response.extensions_mut().insert(Reason::new(reason));
        }
    }
    response
}
