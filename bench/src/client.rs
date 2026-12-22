//! A small HTTP client for health checks, tests and load generation.

use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::request::Builder;
use http::{Method, Request, Response, Version, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::crypto::SupportedKxGroup;
use rustls::pki_types::ServerName;
use rustls::{CipherSuite, ClientConfig, NamedGroup, ProtocolVersion};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::Error;

/// Body of a request, streamed or empty.
pub type RequestBody = BoxBody<Bytes, Error>;

/// A request body with no content.
pub fn empty() -> RequestBody {
    Empty::new().map_err(|never| match never {}).boxed()
}

/// Where to connect, and whether to use TLS.
#[derive(Debug, Clone)]
pub struct Target {
    address: SocketAddr,
    tls: Option<(ServerName<'static>, Arc<ClientConfig>)>,
}

impl Target {
    /// HTTP/1.1 without TLS.
    pub fn plain(address: SocketAddr) -> Self {
        Self { address, tls: None }
    }

    /// TLS for `host`. The protocol follows the ALPN names in `config`.
    ///
    /// # Errors
    ///
    /// Returns an error if `host` is not a valid server name.
    pub fn tls(address: SocketAddr, host: &str, config: &Arc<ClientConfig>) -> Result<Self, Error> {
        let name = ServerName::try_from(host.to_owned())?;
        Ok(Self {
            address,
            tls: Some((name, Arc::clone(config))),
        })
    }
}

enum Sender {
    Http1(http1::SendRequest<RequestBody>),
    Http2(http2::SendRequest<RequestBody>),
}

/// TLS version, cipher and key exchange that a handshake settled on.
pub type Negotiated = (
    Option<ProtocolVersion>,
    Option<CipherSuite>,
    Option<NamedGroup>,
);

/// One open connection.
pub struct Connection {
    sender: Sender,
    /// `None` without TLS.
    pub negotiated: Option<Negotiated>,
}

impl Connection {
    /// Connect, then negotiate TLS and the protocol.
    ///
    /// # Errors
    ///
    /// Returns an error if any handshake fails.
    pub async fn open(target: &Target) -> Result<Self, Error> {
        let stream = TcpStream::connect(target.address).await?;
        stream.set_nodelay(true)?;
        let Some((name, config)) = &target.tls else {
            return Self::http1(stream, None).await;
        };
        let stream = TlsConnector::from(Arc::clone(config))
            .connect(name.clone(), stream)
            .await?;
        let session = stream.get_ref().1;
        let negotiated = Some((
            session.protocol_version(),
            session.negotiated_cipher_suite().map(|suite| suite.suite()),
            session
                .negotiated_key_exchange_group()
                .map(SupportedKxGroup::name),
        ));
        if session.alpn_protocol() != Some(b"h2") {
            return Self::http1(stream, negotiated).await;
        }
        let (sender, connection) =
            http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        Ok(Self {
            sender: Sender::Http2(sender),
            negotiated,
        })
    }

    async fn http1(
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        negotiated: Option<Negotiated>,
    ) -> Result<Self, Error> {
        let (sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        Ok(Self {
            sender: Sender::Http1(sender),
            negotiated,
        })
    }

    /// Another handle to the same HTTP/2 connection. HTTP/1.1 has no streams to share.
    pub fn share(&self) -> Option<Self> {
        match &self.sender {
            Sender::Http1(_) => None,
            Sender::Http2(sender) => Some(Self {
                sender: Sender::Http2(sender.clone()),
                negotiated: self.negotiated,
            }),
        }
    }

    /// Protocol in use.
    pub fn version(&self) -> Version {
        match self.sender {
            Sender::Http1(_) => Version::HTTP_11,
            Sender::Http2(_) => Version::HTTP_2,
        }
    }

    /// Begin a request that names `host` the way this protocol does.
    pub fn request(&self, method: &Method, host: &str, path: &str) -> Builder {
        let request = Request::builder().method(method);
        match self.sender {
            Sender::Http1(_) => request.uri(path).header(header::HOST, host),
            Sender::Http2(_) => request
                .version(Version::HTTP_2)
                .uri(format!("https://{host}{path}")),
        }
    }

    /// Send a request once the connection can take it.
    ///
    /// # Errors
    ///
    /// Returns an error if the connection closes before the response head arrives.
    pub async fn send(
        &mut self,
        request: Request<RequestBody>,
    ) -> Result<Response<Incoming>, hyper::Error> {
        match &mut self.sender {
            Sender::Http1(sender) => {
                sender.ready().await?;
                sender.send_request(request).await
            }
            Sender::Http2(sender) => {
                sender.ready().await?;
                sender.send_request(request).await
            }
        }
    }
}
