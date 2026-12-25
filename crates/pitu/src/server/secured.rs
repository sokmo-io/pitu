//! TLS connections, and HTTP/2 on them.

use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use http::Request;
use hyper::body::Body;
use hyper::rt::Executor;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use super::{Arriving, Facts, Gateway, Origin, amount, seconds};
use crate::batch::Batch;
use crate::config::{Server, VisitorEngine};
use crate::records::Records;
use crate::streams::{BODIES, BUFFER, MOST_OPEN, Open, Streams};
use crate::tls::Certificate;
use crate::watch::{Alarm, Watch, Watched};

/// Requests that a client dropped before Pitu saw them. More end the connection.
const MOST_RESET_EARLY: usize = 20;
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
        mut origin: Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let idle = seconds(self.view.current().server().idle_seconds);
        let speaks = tokio::select! {
            readable = stream.readable() => readable.is_ok(),
            () = sleep(idle) => false,
            _ = stopping.wait_for(|&stop| stop) => false,
        };
        if !speaks {
            return;
        }
        // An error here belongs to the client, who hears about it through TLS.
        // On the heap, because the connection does not need that memory later.
        let handshake = Box::pin(self.handshake(stream));
        let limit = self.view.live().head_time();
        let Ok(Ok((stream, certificate))) = timeout(limit, handshake).await else {
            return;
        };
        // rustls refuses a handshake without one. If that ever changes, the
        // connection must not pass for one without TLS.
        if certificate.is_none() {
            return;
        }
        origin.certificate = certificate;
        if stream.protocol() == Some(b"h2") {
            let engine = self.view.current().server().visitor_engine;
            match engine {
                VisitorEngine::Hyper => self.http2(stream, &origin, stopping).await,
                VisitorEngine::PituHttp => self.visitor_http2(stream, &origin, stopping).await,
            }
        } else {
            self.http1(stream, &origin, stopping).await;
        }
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
    async fn http2(
        self: Arc<Self>,
        stream: Box<Records<TcpStream>>,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let server = self.view.current().server().clone();
        let streams = Arc::new(Streams::new(&server));
        let service = service_fn(|request| {
            let gateway = Arc::clone(&self);
            let origin = origin.clone();
            let has_body = !Body::is_end_stream(Request::body(&request));
            let uploading = has_body.then(|| streams.upload());
            async move {
                let watch = REQUEST.with(Arc::clone);
                let facts = Facts {
                    peer: origin.peer(),
                    many: true,
                    tells_room: false,
                    agreed: None,
                    uploading,
                };
                let request = Request::map(request, Arriving::Hyper);
                Ok::<_, Infallible>(gateway.answer(request, facts, watch).await)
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
            .max_pending_accept_reset_streams(MOST_RESET_EARLY)
            .max_local_error_reset_streams(MOST_MALFORMED)
            .serve_connection(TokioIo::new(socket.clone()), service);
        let mut connection = pin!(connection);
        let mut stop = pin!(async {
            let _ = stopping.wait_for(|&stop| stop).await;
        });
        let mut stopped = false;
        let mut alarm = Alarm::default();
        poll_fn(|cx| {
            if !stopped && stop.as_mut().poll(cx).is_ready() {
                stopped = true;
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
                    return Poll::Ready(());
                }
                connection.as_mut().graceful_shutdown();
            }
        })
        .await;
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
        let uploads = Arc::clone(self.streams.uploads());
        let watch = Arc::new(Watch::of_request(&self.server, uploads));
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
        match this.watch.deadline() {
            Some(deadline) => this.alarm.poll(cx, deadline),
            None => Poll::Pending,
        }
    }
}
