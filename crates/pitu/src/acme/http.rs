//! One request to an issuer at a time, each on its own connection.
//!
//! Requests are rare, so there is no pool. Every size and every wait has a
//! limit, because the other end may be broken or slow.

use std::io;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::uri::Scheme;
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::version::{TLS12, TLS13};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use super::Failure;
use super::schedule::DAY;
use crate::certificates;

/// The most that Pitu reads of one answer. A chain is a few KiB.
const MOST_BYTES: usize = 256 * 1024;
/// The most for the headers of an answer.
const HEADER_BYTES: usize = 32 * 1024;
/// The time for one address of the issuer.
const CONNECT_LIMIT: Duration = Duration::from_secs(8);
/// The time for a whole request.
const LIMIT: Duration = Duration::from_secs(30);
const AGENT: &str = concat!("pitu/", env!("CARGO_PKG_VERSION"));

/// An `https` address. Nothing else is ever asked.
#[derive(Debug, Clone)]
pub(super) struct Address(Uri);

impl Address {
    pub(super) fn parse(text: &str) -> Result<Self, Failure> {
        let uri = Uri::try_from(text).ok().filter(|uri| {
            let user = uri
                .authority()
                .is_some_and(|all| all.as_str().contains('@'));
            uri.scheme() == Some(&Scheme::HTTPS) && uri.host().is_some() && !user
        });
        uri.map(Self)
            .ok_or_else(|| Failure::new("The issuer gave an address that is not https"))
    }

    /// The same directory with another last part.
    pub(super) fn join(&self, part: &str) -> Result<Self, Failure> {
        let base = self.0.to_string();
        Self::parse(&format!("{}/{part}", base.trim_end_matches('/')))
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// An answer with every status.
#[derive(Debug)]
pub(super) struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Answer {
    pub(super) fn header(&self, name: impl header::AsHeaderName) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// How many seconds the issuer wants Pitu to wait, at most a day.
    pub(super) fn retry_after(&self) -> Option<u64> {
        let text = self.header(header::RETRY_AFTER)?;
        let seconds = if text.bytes().all(|b| b.is_ascii_digit()) {
            text.parse().unwrap_or(DAY)
        } else {
            let date = httpdate::parse_http_date(text).ok()?;
            let left = date.duration_since(SystemTime::now());
            left.unwrap_or_default().as_secs()
        };
        Some(seconds.min(DAY))
    }
}

/// Connects to issuers.
#[derive(Clone)]
pub(super) struct Http(TlsConnector);

impl Http {
    /// Trust the authorities of the system, or only those in a file.
    pub(super) fn new(authorities: Option<&Path>) -> Result<Self, Failure> {
        let mut roots = RootCertStore::empty();
        if let Some(path) = authorities {
            let text = certificates::read(path, false);
            let found: Option<Vec<_>> = text.ok().and_then(|text| {
                let all: Result<_, _> = CertificateDer::pem_slice_iter(&text).collect();
                all.ok()
            });
            roots.add_parsable_certificates(found.unwrap_or_default());
            if roots.is_empty() {
                let path = path.display();
                let why = format!("directory_ca: {path}: there is no usable certificate");
                return Err(Failure::new(why));
            }
        } else {
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            if roots.is_empty() {
                let why = "This system has no list of certificate authorities. Install the \
                           package ca-certificates";
                return Err(Failure::new(why));
            }
        }
        let mut config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13, &TLS12])
            .map_err(|_| Failure::new("TLS could not start"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self(TlsConnector::from(Arc::new(config))))
    }

    /// Send a request and read the whole answer. Redirects are not followed.
    pub(super) async fn send(
        &self,
        method: Method,
        address: &Address,
        body: Option<(HeaderName, HeaderValue, String)>,
        accept: Option<HeaderValue>,
    ) -> Result<Answer, Failure> {
        let host = address.0.host().unwrap_or_default();
        let sent = timeout(LIMIT, self.exchange(method, address, body, accept)).await;
        let why = match sent {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(why)) => why,
            Err(_) => format!("no answer within {} seconds", LIMIT.as_secs()),
        };
        Err(Failure::new(format!("{host}: {why}")))
    }

    async fn exchange(
        &self,
        method: Method,
        address: &Address,
        body: Option<(HeaderName, HeaderValue, String)>,
        accept: Option<HeaderValue>,
    ) -> Result<Answer, String> {
        let uri = &address.0;
        let host = uri.host().unwrap_or_default();
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(bare.to_owned()).map_err(|error| error.to_string())?;
        let stream = connect(bare, uri.port_u16().unwrap_or(443)).await;
        let stream = stream.map_err(|error| format!("cannot connect: {error}"))?;
        let stream = self.0.connect(name, stream).await;
        let stream = stream.map_err(|error| format!("no TLS connection: {error}"))?;

        let path = uri.path_and_query().map_or("/", |path| path.as_str());
        let authority = uri.authority().map_or(host, |authority| authority.as_str());
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, authority)
            .header(header::USER_AGENT, AGENT)
            .header(header::CONNECTION, "close");
        let mut content = Bytes::new();
        if let Some((name, value, text)) = body {
            request = request.header(name, value);
            content = text.into();
        }
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        let request = request
            .body(Full::new(content))
            .map_err(|error| error.to_string())?;

        let (mut sender, connection) = http1::Builder::new()
            .max_buf_size(HEADER_BYTES)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
        let mut connection = pin!(connection);
        let mut answer = pin!(async {
            let answer = sender.send_request(request).await;
            let (head, body) = answer.map_err(|error| error.to_string())?.into_parts();
            let body = Limited::new(body, MOST_BYTES).collect().await;
            let body = body.map_err(|error| error.to_string())?.to_bytes();
            Ok(Answer {
                status: head.status,
                headers: head.headers,
                body,
            })
        });
        // The connection moves the bytes. It can end before the answer is read.
        tokio::select! {
            answer = &mut answer => return answer,
            _ = &mut connection => {}
        }
        answer.await
    }
}

/// Try each address of a host in turn.
async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for address in lookup_host((host, port)).await? {
        match timeout(CONNECT_LIMIT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => last = error,
            Err(_) => last = io::ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_https_addresses_only() {
        for text in [
            "https://acme.example.com/directory",
            "https://[::1]:14000/dir?a=b",
        ] {
            assert_eq!(Address::parse(text).unwrap().to_string(), text);
        }
        for text in [
            "",
            "/directory",
            "acme.example.com",
            "http://acme.example.com/",
            "file:///etc/passwd",
            "https://user@acme.example.com/",
            "https://acme.example.com/a b",
            "https://acme.example.com/\r\nHost: b",
        ] {
            assert!(Address::parse(text).is_err(), "{text}");
        }
        let base = Address::parse("https://acme.example.com/ari/").unwrap();
        assert_eq!(
            base.join("a.b").unwrap().to_string(),
            "https://acme.example.com/ari/a.b"
        );
    }

    #[test]
    fn the_wait_is_a_number_or_a_date_and_has_a_limit() {
        let future = SystemTime::now() + Duration::from_secs(100);
        let (future, past) = (
            httpdate::fmt_http_date(future),
            "Mon, 01 Jan 2024 00:00:00 GMT",
        );
        for (value, least, most) in [
            ("0", 0, 0),
            ("120", 120, 120),
            ("99999999", DAY, DAY),
            ("99999999999999999999999999", DAY, DAY),
            (&future, 95, 100),
            (past, 0, 0),
        ] {
            let headers = [(header::RETRY_AFTER, HeaderValue::try_from(value).unwrap())];
            let answer = Answer {
                status: StatusCode::TOO_MANY_REQUESTS,
                headers: headers.into_iter().collect(),
                body: Bytes::new(),
            };
            let wait = answer.retry_after().unwrap();
            assert!((least..=most).contains(&wait), "{value}: {wait}");
        }
        for value in ["-1", "soon", "1.5"] {
            let headers = [(header::RETRY_AFTER, HeaderValue::from_static(value))];
            let answer = Answer {
                status: StatusCode::OK,
                headers: headers.into_iter().collect(),
                body: Bytes::new(),
            };
            assert_eq!(answer.retry_after(), None, "{value}");
        }
    }
}
