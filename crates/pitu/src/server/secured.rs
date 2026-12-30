//! TLS connections, and HTTP/2 on them.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use http::Request;
use hyper::body::{Body, Frame, SizeHint};
use hyper::rt::Executor;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use super::{
    Arriving, BoxError, Facts, Farewell, Gateway, Origin, Reply, Transfer, amount, seconds,
};
use crate::batch::Batch;
use crate::config::{Server, VisitorEngine};
use crate::parts::Part;
use crate::records::Records;
use crate::streams::{BODIES, BUFFER, MOST_OPEN, Open, Streams};
use crate::tls::Certificate;
use crate::watch::{Alarm, ClientSocket, Watch, Watched};

/// Requests that a client dropped before Pitu saw them. More end the connection.
const MOST_RESET_EARLY: usize = 20;
/// The same for a proxy, where all of its visitors share them. They wait for as long as one
/// read takes.
const MOST_RESET_EARLY_SHARED: usize = 1_000;
/// Requests that broke the rules of HTTP/2. More end the connection.
const MOST_MALFORMED: usize = 100;

tokio::task_local! {
    /// The request that a task serves.
    static REQUEST: Arc<Watch>;
}

impl Gateway {
    /// Serve one client that has to start with a TLS handshake.
    pub(super) async fn secured(
        self: Arc<Self>,
        stream: TcpStream,
        // Not the origin itself, which the future would have room for twice.
        origin: &mut Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        // On the heap, because the connection does not need that memory later.
        let greeted = Box::pin(self.greeted(stream, &mut stopping)).await;
        let Some((stream, certificate)) = greeted else {
            return;
        };
        origin.certificate = Some(certificate);
        if stream.protocol() == Some(b"h2") {
            origin.drops = self.drops(origin);
            let engine = self.view.current().server().visitor_engine;
            // Each on the heap, as in `http1`.
            match engine {
                VisitorEngine::Hyper => Box::pin(self.http2(stream, origin, stopping)).await,
                VisitorEngine::PituHttp => {
                    Box::pin(self.visitor_http2(stream, origin, stopping)).await;
                }
            }
        } else {
            self.http1(stream, origin, stopping).await;
        }
    }

    /// Wait until the client says something, and finish the handshake. `None` if the
    /// connection ends before that.
    async fn greeted(
        &self,
        stream: TcpStream,
        stopping: &mut watch::Receiver<bool>,
    ) -> Option<(Box<Records<TcpStream>>, Arc<Certificate>)> {
        let idle = seconds(self.view.current().server().idle_seconds);
        let speaks = tokio::select! {
            readable = stream.readable() => readable.is_ok(),
            () = sleep(idle) => false,
            _ = stopping.wait_for(|&stop| stop) => false,
        };
        if !speaks {
            return None;
        }
        // On the heap, so that a client that says nothing does not hold room for it.
        let handshake = Box::pin(self.handshake(stream));
        let limit = self.view.live().head_time();
        // An error here belongs to the client, who hears about it through TLS.
        let (stream, certificate) = timeout(limit, handshake).await.ok()?.ok()?;
        // rustls refuses a handshake without one. If that ever changes, the
        // connection must not pass for one without TLS.
        Some((stream, certificate?))
    }

    /// Finish a handshake with the certificate for the name that the client asks
    /// for. A client that names no site of ours gets no certificate.
    async fn handshake(
        &self,
        stream: TcpStream,
    ) -> io::Result<(Box<Records<TcpStream>>, Option<Arc<Certificate>>)> {
        let mut chosen = None;
        let stream = Records::accept(stream, |hello| {
            let revision = self.view.current();
            let certificates = revision.certificates();
            let certificate = hello.server_name().and_then(|name| certificates.find(name));
            chosen = certificate.cloned();
            let settings = certificate.map_or_else(
                || certificates.refusal(),
                |certificate| Some(certificate.settings(hello.named_groups())),
            );
            settings.cloned()
        });
        // The futures that pass it on would each keep room for all of it.
        let stream = Box::new(stream.await?);
        Ok((stream, chosen))
    }

    /// Serve HTTP/2 with hyper. Each request runs in a task of its own.
    pub(super) async fn http2<S: ClientSocket>(
        self: Arc<Self>,
        stream: S,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let server = self.view.current().server().clone();
        let is_shared = origin.drops.is_some();
        let streams = Arc::new(Streams::new(&server, self.patience, is_shared));
        let service = service_fn(|request| {
            let gateway = Arc::clone(&self);
            let origin = origin.clone();
            let has_body = !Body::is_end_stream(Request::body(&request));
            let uploading = has_body.then(|| streams.upload());
            let streams = Arc::clone(&streams);
            async move {
                // hyper takes requests until the client confirms that the connection ends.
                // This word tells the client that no application saw this one, so that it
                // can safely ask again.
                if streams.is_spent() {
                    return Err(h2::Error::from(h2::Reason::REFUSED_STREAM));
                }
                let watch = REQUEST.with(Arc::clone);
                let facts = Facts {
                    origin: &origin,
                    many: true,
                    tells_room: false,
                    agreed: None,
                    uploading,
                };
                let request = Request::map(request, |body| match watch.waiting() {
                    Some(waiting) if has_body => Arriving::Held(waiting.hold(body)),
                    _ => Arriving::Hyper(body),
                });
                let answer = gateway.answer(request, facts, Arc::clone(&watch)).await;
                if answer.body().is_refusal() {
                    watch.refused();
                }
                Ok(answer.map(Counted::new))
            }
        });
        let socket = Batch::new(Watched::new(stream, Arc::clone(&streams)));
        let tasks = Tasks {
            streams: Arc::clone(&streams),
            server: Arc::new(server.clone()),
        };
        let connection = http2::Builder::new(tasks)
            .max_concurrent_streams(MOST_OPEN)
            .max_send_buf_size(amount(BUFFER))
            .initial_stream_window_size(BUFFER)
            .initial_connection_window_size(BODIES)
            .max_header_list_size(server.header_kib << 10)
            .max_pending_accept_reset_streams(if is_shared {
                MOST_RESET_EARLY_SHARED
            } else {
                MOST_RESET_EARLY
            })
            .max_local_error_reset_streams(MOST_MALFORMED)
            .serve_connection(TokioIo::new(socket.clone()), service);
        let mut connection = pin!(connection);
        let mut stop = pin!(async {
            let _ = stopping.wait_for(|&stop| stop).await;
        });
        let mut farewell = Farewell::default();
        let mut alarm = Alarm::default();
        poll_fn(|cx| {
            if farewell.is_due(&self, origin, || stop.as_mut().poll(cx).is_ready()) {
                streams.leave();
                connection.as_mut().graceful_shutdown();
            }
            loop {
                if connection.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
                // Also after a poll that wrote nothing, so no byte is forgotten.
                if let Poll::Ready(Err(_)) = socket.poll_send(cx) {
                    return Poll::Ready(());
                }
                let live = self.view.live();
                let deadline = streams.deadline(cx, || live.head_time(), || live.idle_time());
                let Some(deadline) = deadline else {
                    return Poll::Pending;
                };
                ready!(alarm.poll(cx, deadline));
                if streams.leave() {
                    streams.uploads().expire_connection();
                    return Poll::Ready(());
                }
                connection.as_mut().graceful_shutdown();
            }
        })
        .await;
    }
}

/// An answer whose parts are counted until they left.
///
/// hyper forgets a request when it passed on the last part. That is fine for an answer
/// that leaves in any case. A longer one keeps its request until the client took all of
/// it, so that a client that stops can lose this request alone.
struct Counted {
    reply: Reply,
    size: u64,
    /// The application sent all of it.
    is_whole: bool,
}

impl Counted {
    fn new(reply: Reply) -> Self {
        Self {
            reply,
            size: 0,
            is_whole: false,
        }
    }

    /// The application is done, and the engine has the rest.
    fn pass_on(&mut self) {
        self.reply.give_back();
        self.reply.watch.passed_on();
    }

    fn fits(&self) -> bool {
        let waiting = self.reply.watch.waiting();
        waiting.is_none_or(|waiting| waiting.fits(self.size))
    }
}

impl Body for Counted {
    type Data = Part<Option<Arc<Transfer>>>;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, BoxError>>> {
        let this = self.get_mut();
        if !this.is_whole {
            let frame = ready!(Pin::new(&mut this.reply).poll_frame(cx)).transpose()?;
            this.is_whole = frame.is_none() || this.reply.is_end_stream();
            let part = frame.and_then(|frame| frame.into_data().ok());
            if let Some(bytes) = part {
                this.size += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                let watch = Arc::clone(&this.reply.watch);
                let part = Part::new(bytes, watch, this.reply.transfer.clone());
                if this.is_whole && !this.fits() {
                    this.pass_on();
                }
                return Poll::Ready(Some(Ok(Frame::data(part))));
            }
            this.pass_on();
        }
        if let Some(waiting) = this.reply.watch.waiting().filter(|_| !this.fits()) {
            ready!(waiting.poll_empty(cx));
        }
        Poll::Ready(None)
    }

    /// Without a body, the head is the end, whatever the others wait for. Or else hyper
    /// would state a length of zero, which is wrong for a HEAD.
    fn is_end_stream(&self) -> bool {
        self.reply.is_end_stream() && (self.size == 0 || self.fits())
    }

    fn size_hint(&self) -> SizeHint {
        self.reply.size_hint()
    }
}

/// Starts a task for each request of one connection, and ends it when a limit
/// of the request passes. That resets the request and leaves the others alone.
#[derive(Clone)]
struct Tasks {
    streams: Arc<Streams>,
    server: Arc<Server>,
}

impl<F: Future<Output = ()> + Send + 'static> Executor<F> for Tasks {
    fn execute(&self, request: F) {
        let watch = Arc::new(Watch::of_answer(&self.server, Arc::clone(&self.streams)));
        let task = Task {
            request,
            _open: self.streams.open(Arc::clone(&watch)),
            watch: Arc::clone(&watch),
            alarm: Alarm::default(),
        };
        tokio::spawn(REQUEST.scope(watch, task));
    }
}

pin_project_lite::pin_project! {
    /// One request and its limits. An `async` block would do the same, but it
    /// holds the request twice, and that is most of the memory of a request.
    struct Task<F> {
        #[pin]
        request: F,
        // Dropped after the request, which reports its result first.
        _open: Open,
        watch: Arc<Watch>,
        alarm: Alarm,
    }
}

impl<F: Future<Output = ()>> Future for Task<F> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.project();
        if this.request.poll(cx).is_ready() {
            return Poll::Ready(());
        }
        let Some(deadline) = this.watch.deadline() else {
            return Poll::Pending;
        };
        ready!(this.alarm.poll(cx, deadline));
        this.watch.expire();
        if let Some(waiting) = this.watch.waiting() {
            waiting.give_up(this.watch.upload_time());
        }
        Poll::Ready(())
    }
}

#[cfg(test)]
mod metrics {
    use super::*;
    use crate::metrics::{End, SiteMetrics};
    use crate::server::observation::Guard;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn only_the_timed_out_task_reports_a_limit() {
        let server = Server::default();
        let streams = Arc::new(Streams::new(
            &server,
            pitu_http::patience::Longest::default(),
            false,
        ));
        let row = Arc::new(SiteMetrics::default());
        let task = |seconds| {
            let watch = Arc::new(Watch::of_answer(&server, Arc::clone(&streams)));
            watch.asked(false, &server);
            watch.answering(Duration::from_secs(seconds));
            let guard = Guard::new(Arc::clone(&row), tokio::time::Instant::now(), &watch);
            Task {
                request: async move {
                    std::future::pending::<()>().await;
                    drop(guard);
                },
                _open: streams.open(Arc::clone(&watch)),
                watch,
                alarm: Alarm::default(),
            }
        };
        let other = task(10);
        task(2).await;
        assert_eq!(row.answers(End::Limit), 1);
        assert_eq!(row.duration_us(), 2_000_000);
        drop(other);
        assert_eq!(row.responses(None), 2);
        assert_eq!(row.requests(), 2);
        assert_eq!(row.answers(End::Unknown), 1);
    }
}
