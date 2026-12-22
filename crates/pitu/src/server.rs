//! The HTTP/1.1 server and streaming proxy, built on hyper.
//!
//! This is the only module that knows the engine. It asks [`proxy::decide`]
//! what to do with a request and moves the bytes. It is not ready for
//! production: it has no TLS and only basic limits.

use std::convert::Infallible;
use std::error::Error;
use std::io;
use std::net::{IpAddr, SocketAddrV4};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use http::header::{self, HeaderValue};
use http::uri::{PathAndQuery, Scheme};
use http::{Request, Response, StatusCode, Uri, Version};
use http_body_util::{Either, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use crate::forwarding::{Peer, strip_hop_by_hop};
use crate::live::Live;
use crate::proxy::{self, Action, upstream};

/// How long an application may take to accept a connection.
const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// How long an unused connection to an application stays open.
const IDLE_LIMIT: Duration = Duration::from_secs(30);
/// Pause after a failed accept, which usually means too many open files.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

type Body = Either<Incoming, Full<Bytes>>;

/// Serve plain HTTP/1.1 until `shutdown` completes, then finish open requests.
///
/// Returns the number of connections that were still busy after `drain` and
/// had to be cut off.
///
/// # Errors
///
/// Returns an error if the listener has no local address.
pub async fn serve(
    listener: TcpListener,
    live: Arc<Live>,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) -> io::Result<usize> {
    let port = listener.local_addr()?.port();
    let gateway = Arc::new(Gateway::new(live, port));
    let (stop, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut shutdown = pin!(shutdown);
    loop {
        let accepted = tokio::select! {
            () = &mut shutdown => break,
            Some(_) = connections.join_next() => continue,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, client)) => {
                let gateway = Arc::clone(&gateway);
                connections.spawn(gateway.connection(stream, client.ip(), stopping.clone()));
            }
            Err(_) => sleep(ACCEPT_RETRY).await,
        }
    }
    drop(listener);

    let _ = stop.send(true);
    let finished = async { while connections.join_next().await.is_some() {} };
    let _ = timeout(drain, finished).await;
    Ok(connections.len())
}

struct Gateway {
    live: Arc<Live>,
    client: Client<HttpConnector, Incoming>,
    port: u16,
}

impl Gateway {
    fn new(live: Arc<Live>, port: u16) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_nodelay(true);
        connector.set_connect_timeout(Some(CONNECT_LIMIT));
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(IDLE_LIMIT)
            .build(connector);
        Self { live, client, port }
    }

    /// Serve one client. An error here belongs to a client that is gone.
    async fn connection(
        self: Arc<Self>,
        stream: TcpStream,
        address: IpAddr,
        mut stopping: watch::Receiver<bool>,
    ) {
        let _ = stream.set_nodelay(true);
        let peer = Peer {
            address,
            port: self.port,
            secure: false,
        };
        let service = service_fn(|request| {
            let gateway = Arc::clone(&self);
            async move { Ok::<_, Infallible>(gateway.answer(request, &peer).await) }
        });
        // The timer enables hyper's limit of 30 seconds to read the headers.
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .serve_connection(TokioIo::new(stream), service);
        let mut connection = pin!(connection);
        tokio::select! {
            _ = connection.as_mut() => return,
            _ = stopping.wait_for(|&stop| stop) => {}
        }
        connection.as_mut().graceful_shutdown();
        let _ = connection.await;
    }

    async fn answer(&self, request: Request<Incoming>, peer: &Peer) -> Response<Body> {
        let (mut parts, body) = request.into_parts();
        let site = {
            let router = self.live.current();
            match proxy::decide(&router, &mut parts, peer) {
                Ok(Action::Proxy(site)) => upstream(site),
                Ok(Action::Redirect(location)) => {
                    let mut response = status(StatusCode::PERMANENT_REDIRECT);
                    response.headers_mut().insert(header::LOCATION, location);
                    return response;
                }
                Err(refusal) => return refuse(refusal.status()),
            }
        };
        self.forward(Request::from_parts(parts, body), site)
            .await
            .unwrap_or_else(refuse_or_blame_upstream)
    }

    async fn forward(
        &self,
        mut request: Request<Incoming>,
        site: SocketAddrV4,
    ) -> Result<Response<Body>, Box<dyn Error + Send + Sync>> {
        let path = request.uri().path_and_query();
        *request.uri_mut() = Uri::builder()
            .scheme(Scheme::HTTP)
            .authority(site.to_string())
            .path_and_query(path.map_or("/", PathAndQuery::as_str))
            .build()?;
        *request.version_mut() = Version::HTTP_11;

        let mut response = self.client.request(request).await?;
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            // The Upgrade header was removed, so nobody asked for this.
            return Err("the application switched protocols".into());
        }
        strip_hop_by_hop(response.headers_mut());
        *response.version_mut() = Version::HTTP_11;
        Ok(response.map(Either::Left))
    }
}

/// Answer for a request that got no response from the application.
#[allow(clippy::needless_pass_by_value, reason = "passed to unwrap_or_else")]
fn refuse_or_blame_upstream(error: Box<dyn Error + Send + Sync>) -> Response<Body> {
    let mut cause: Option<&(dyn Error + 'static)> = Some(error.as_ref());
    while let Some(error) = cause {
        // hyper calls a body that it cannot read from the client a user error.
        if error.downcast_ref().is_some_and(hyper::Error::is_user) {
            return refuse(StatusCode::BAD_REQUEST);
        }
        cause = error.source();
    }
    status(StatusCode::BAD_GATEWAY)
}

/// Refuse a request and close its connection. What follows on the connection
/// may be the rest of the refused request.
fn refuse(code: StatusCode) -> Response<Body> {
    let mut response = status(code);
    let close = HeaderValue::from_static("close");
    response.headers_mut().insert(header::CONNECTION, close);
    response
}

fn status(code: StatusCode) -> Response<Body> {
    let mut response = Response::new(Either::Right(Full::from(format!("{code}\n"))));
    *response.status_mut() = code;
    let plain = HeaderValue::from_static("text/plain; charset=utf-8");
    response.headers_mut().insert(header::CONTENT_TYPE, plain);
    response
}
