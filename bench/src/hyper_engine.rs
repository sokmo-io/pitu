//! The data path built directly on hyper and rustls.

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{HeaderValue, Request, Response, StatusCode, Uri, Version, header};
use http_body_util::{Either, Empty};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;

use crate::app::{App, Decision, upstream};
use crate::options::Options;
use crate::releases::Lease;
use crate::request::{Rewrite, strip_hop_by_hop};
use crate::{Error, control, tls};

const TLS_HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

type ResponseBody = Either<Leased, Empty<Bytes>>;

struct Gateway {
    app: Arc<App>,
    client: Client<HttpConnector, Incoming>,
}

/// Serve until the process is stopped.
///
/// # Errors
///
/// Returns an error if the listener or control socket cannot start.
pub fn run(options: &Options) -> Result<(), Error> {
    let app = App::load(options)?;
    runtime::Builder::new_multi_thread()
        .worker_threads(options.threads)
        .enable_all()
        .build()?
        .block_on(async {
            let listener = TcpListener::bind(options.listen).await?;
            let control = tokio::spawn(control::serve(Arc::clone(&app)));
            tokio::select! {
                stopped = control => Ok(stopped??),
                stopped = tokio::spawn(accept(listener, app)) => stopped?,
            }
        })
}

async fn accept(listener: TcpListener, app: Arc<App>) -> Result<(), Error> {
    let tls = tls::server_config(Arc::clone(&app.certificates))?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.set_connect_timeout(Some(upstream::CONNECT_LIMIT));
    let client = Client::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(upstream::IDLE_LIMIT)
        .pool_max_idle_per_host(upstream::MAX_IDLE)
        .build(connector);
    let gateway = Arc::new(Gateway { app, client });

    loop {
        // Accept fails when file descriptors run out. Give connections time to close.
        let Ok((stream, client)) = listener.accept().await else {
            sleep(ACCEPT_RETRY).await;
            continue;
        };
        tokio::spawn(serve(
            stream,
            client.ip(),
            acceptor.clone(),
            Arc::clone(&gateway),
        ));
    }
}

/// Errors here belong to one client, which is already gone.
async fn serve(stream: TcpStream, client: IpAddr, acceptor: TlsAcceptor, gateway: Arc<Gateway>) {
    let _ = stream.set_nodelay(true);
    let Ok(Ok(stream)) = timeout(TLS_HANDSHAKE_LIMIT, acceptor.accept(stream)).await else {
        return;
    };
    let service = service_fn(move |request| {
        let gateway = Arc::clone(&gateway);
        async move { Ok::<_, Infallible>(gateway.handle(request, client).await) }
    });
    let mut server = auto::Builder::new(TokioExecutor::new());
    server.http1().timer(TokioTimer::new());
    server.http2().timer(TokioTimer::new());
    let _ = server.serve_connection(TokioIo::new(stream), service).await;
}

impl Gateway {
    async fn handle(&self, request: Request<Incoming>, client: IpAddr) -> Response<ResponseBody> {
        match self.app.decide(request.uri(), request.headers(), client) {
            Decision::Refuse(status) => empty(status),
            Decision::Redirect(location) => match HeaderValue::try_from(location) {
                Ok(location) => {
                    let mut response = empty(StatusCode::PERMANENT_REDIRECT);
                    response.headers_mut().insert(header::LOCATION, location);
                    response
                }
                Err(_) => empty(StatusCode::BAD_REQUEST),
            },
            Decision::Proxy(lease, rewrite) => self
                .proxy(request, lease, rewrite)
                .await
                .unwrap_or_else(|_| empty(StatusCode::BAD_GATEWAY)),
        }
    }

    async fn proxy(
        &self,
        mut request: Request<Incoming>,
        lease: Lease,
        rewrite: Rewrite,
    ) -> Result<Response<ResponseBody>, Error> {
        let host = request.uri().authority().map(Authority::as_str);
        let host = host.map(HeaderValue::from_str).transpose()?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, lease.release().port));
        *request.uri_mut() = Uri::builder()
            .scheme(Scheme::HTTP)
            .authority(address.to_string())
            .path_and_query(
                request
                    .uri()
                    .path_and_query()
                    .map_or("/", PathAndQuery::as_str),
            )
            .build()?;
        *request.version_mut() = Version::HTTP_11;

        let headers = request.headers_mut();
        strip_hop_by_hop(headers);
        for name in rewrite.remove {
            headers.remove(name);
        }
        headers.extend(rewrite.set);
        if let Some(host) = host {
            headers.insert(header::HOST, host);
        }

        let mut response = self.client.request(request).await?;
        strip_hop_by_hop(response.headers_mut());
        *response.version_mut() = Version::HTTP_11;
        Ok(response.map(|body| {
            Either::Left(Leased {
                body,
                _lease: lease,
            })
        }))
    }
}

fn empty(status: StatusCode) -> Response<ResponseBody> {
    let mut response = Response::new(Either::Right(Empty::new()));
    *response.status_mut() = status;
    response
}

/// A response body that holds its release until the last byte is sent or the client leaves.
struct Leased {
    body: Incoming,
    _lease: Lease,
}

impl Body for Leased {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        Pin::new(&mut self.body).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
