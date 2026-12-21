//! A stand-in for a Laravel application, controlled by tests and benchmarks.

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::channel::Channel;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::sleep;

/// Response header with the name of the release that answered.
pub const RELEASE: &str = "x-release";

/// Time `/slow` takes, longer than a switch needs to publish a port.
pub const SLOW: Duration = Duration::from_millis(100);

/// Size of the default response, as in the documented scenarios.
const PAYLOAD: usize = 1024;

type Body = BoxBody<Bytes, hyper::Error>;

/// One release of an application.
#[derive(Debug)]
pub struct Backend {
    name: String,
    payload: Bytes,
    healthy_checks: usize,
    checks: AtomicUsize,
    connections: AtomicUsize,
    /// Each permit lets one `/events` response send its second and last event.
    pub events: Semaphore,
}

impl Backend {
    /// A release that passes `/up` this many times and then fails.
    pub fn new(name: &str, healthy_checks: usize) -> Arc<Self> {
        let padding = PAYLOAD - r#"{"data":""}"#.len();
        Arc::new(Self {
            name: name.to_owned(),
            payload: format!(r#"{{"data":"{}"}}"#, "x".repeat(padding)).into(),
            healthy_checks,
            checks: AtomicUsize::new(0),
            connections: AtomicUsize::new(0),
            events: Semaphore::new(0),
        })
    }

    /// Serve HTTP/1.1 connections until the task is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener fails.
    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> io::Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            stream.set_nodelay(true)?;
            self.connections.fetch_add(1, Ordering::Relaxed);
            let backend = Arc::clone(&self);
            tokio::spawn(async move {
                let service = service_fn(|request| {
                    let backend = Arc::clone(&backend);
                    async move { Ok::<_, Infallible>(backend.respond(request).await) }
                });
                // A client that leaves early is not a failure of the application.
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }

    async fn respond(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let mut content_type = "application/json";
        let mut status = StatusCode::OK;
        let body = match request.uri().path() {
            "/up" => {
                if self.checks.fetch_add(1, Ordering::AcqRel) >= self.healthy_checks {
                    status = StatusCode::SERVICE_UNAVAILABLE;
                }
                full(Bytes::new())
            }
            "/connections" => {
                content_type = "text/plain";
                let accepted = self.connections.load(Ordering::Relaxed);
                full(accepted.to_string().into())
            }
            "/request" => {
                content_type = "text/plain";
                full(describe(&request).into())
            }
            "/echo" => request.into_body().boxed(),
            "/events" => {
                content_type = "text/event-stream";
                self.clone().stream_events()
            }
            "/slow" => {
                sleep(SLOW).await;
                full(self.payload.clone())
            }
            _ => full(self.payload.clone()),
        };
        let mut response = Response::new(body);
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
        headers.insert(RELEASE, self.name.parse().unwrap());
        response
    }

    fn stream_events(self: Arc<Self>) -> Body {
        let (mut sender, body) = Channel::<Bytes, hyper::Error>::new(1);
        tokio::spawn(async move {
            sender.send_data("data: first\n\n".into()).await?;
            if let Ok(permit) = self.events.acquire().await {
                permit.forget();
                sender.send_data("data: last\n\n".into()).await?;
            }
            Ok::<_, http_body_util::channel::SendError>(())
        });
        body.boxed()
    }
}

/// The request as the application received it, one field per line.
fn describe(request: &Request<Incoming>) -> String {
    let mut lines = format!("{} {}\n", request.method(), request.uri());
    for (name, value) in request.headers() {
        lines.extend([name.as_str(), ": ", value.to_str().unwrap_or("?"), "\n"]);
    }
    lines
}

fn full(bytes: Bytes) -> Body {
    if bytes.is_empty() {
        Empty::new().map_err(|never| match never {}).boxed()
    } else {
        Full::new(bytes).map_err(|never| match never {}).boxed()
    }
}
