//! TLS connections, and HTTP/2 on them.

use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Poll, ready};

use hyper::rt::Executor;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::server::Acceptor;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::server::TlsStream;

use super::{Gateway, Origin, amount, seconds};
use crate::config::Server;
use crate::streams::{BODIES, BUFFER, MOST_OPEN, Streams};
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
        let (idle, limit) = {
            let revision = self.view.current();
            let server = revision.server();
            (seconds(server.idle_seconds), seconds(server.header_seconds))
        };
        let speaks = tokio::select! {
            readable = stream.readable() => readable.is_ok(),
            () = sleep(idle) => false,
            _ = stopping.wait_for(|&stop| stop) => false,
        };
        if !speaks {
            return;
        }
        // An error here belongs to the client, who hears about it through TLS.
        let Ok(Ok((stream, certificate))) = timeout(limit, self.handshake(stream)).await else {
            return;
        };
        // rustls refuses a handshake without one. If that ever changes, the
        // connection must not pass for one without TLS.
        if certificate.is_none() {
            return;
        }
        origin.certificate = certificate;
        if stream.get_ref().1.alpn_protocol() == Some(b"h2") {
            self.http2(stream, &origin, stopping).await;
        } else {
            self.http1(stream, &origin, stopping).await;
        }
    }

    /// Finish a handshake with the certificate for the name that the client asks
    /// for. A client that names no site of ours gets no certificate.
    async fn handshake(
        &self,
        stream: TcpStream,
    ) -> io::Result<(TlsStream<TcpStream>, Option<Arc<Certificate>>)> {
        let start = LazyConfigAcceptor::new(Acceptor::default(), stream).await?;
        let (certificate, settings) = {
            let revision = self.view.current();
            let certificates = revision.certificates();
            let hello = start.client_hello();
            let certificate = hello.server_name().and_then(|name| certificates.find(name));
            let settings = certificate.map_or_else(
                || certificates.refusal(),
                |certificate| Some(certificate.settings(hello.named_groups())),
            );
            (certificate.cloned(), settings.cloned())
        };
        let settings = settings.ok_or(io::ErrorKind::ConnectionRefused)?;
        Ok((start.into_stream(settings).await?, certificate))
    }

    /// Serve HTTP/2. Each request runs in a task of its own.
    async fn http2(
        self: Arc<Self>,
        stream: TlsStream<TcpStream>,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let server = self.view.current().server().clone();
        let streams = Arc::new(Streams::new(&server));
        let service = service_fn(|request| {
            let gateway = Arc::clone(&self);
            let origin = origin.clone();
            async move {
                let watch = REQUEST.with(Arc::clone);
                Ok::<_, Infallible>(gateway.answer(request, &origin.peer(), watch).await)
            }
        });
        let socket = TokioIo::new(Watched::new(stream, Arc::clone(&streams)));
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
            .serve_connection(socket, service);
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
                let Some(deadline) = streams.deadline(cx) else {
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
        let watch = Arc::new(Watch::of_request(&self.server));
        let open = self.streams.open(Arc::clone(&watch));
        let limits = Arc::clone(&watch);
        let task = async move {
            // Dropped after the request, which reports its result first.
            let _open = open;
            let mut request = pin!(request);
            let mut alarm = Alarm::default();
            poll_fn(|cx| {
                if request.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
                match limits.deadline() {
                    Some(deadline) => alarm.poll(cx, deadline),
                    None => Poll::Pending,
                }
            })
            .await;
        };
        tokio::spawn(REQUEST.scope(watch, task));
    }
}
