//! One request to an issuer at a time, each on its own connection.
//!
//! Requests are rare, so there is no pool. Every size and every wait has a
//! limit, because the other end may be broken or slow.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::uri::Scheme;
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use pitu_http::{Connection, Error, Refusal, Settings};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::ServerName;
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
    pub body: Vec<u8>,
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
pub(super) struct Http {
    tls: TlsConnector,
    /// Where the directory came from, once there is one.
    directory: Option<IpAddr>,
}

impl Http {
    /// Trust the authorities of the system, or only those in a file.
    pub(super) fn new(authorities: Option<&Path>) -> Result<Self, Failure> {
        let roots = if let Some(path) = authorities {
            certificates::authorities(path).map_err(|_| {
                let path = path.display();
                Failure::new(format!(
                    "directory_ca: {path}: there is no usable certificate"
                ))
            })?
        } else {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            if roots.is_empty() {
                let why = "This system has no list of certificate authorities. Install the \
                           package ca-certificates";
                return Err(Failure::new(why));
            }
            roots
        };
        let mut config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13, &TLS12])
            .map_err(|_| Failure::new("TLS could not start"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            tls: TlsConnector::from(Arc::new(config)),
            directory: None,
        })
    }

    /// Read the directory of an issuer. What it names is asked with the returned client. See
    /// [`may_name`].
    pub(super) async fn open(mut self, directory: &Address) -> Result<(Self, Answer), Failure> {
        self.directory = None;
        let (answer, from) = self.ask(Method::GET, directory, None, None).await?;
        self.directory = Some(from);
        Ok((self, answer))
    }

    /// Send a request and read the whole answer. Redirects are not followed.
    pub(super) async fn send(
        &self,
        method: Method,
        address: &Address,
        body: Option<(HeaderName, HeaderValue, String)>,
        accept: Option<HeaderValue>,
    ) -> Result<Answer, Failure> {
        let asked = self.ask(method, address, body, accept).await;
        asked.map(|(answer, _)| answer)
    }

    /// The same, with the address that answered.
    async fn ask(
        &self,
        method: Method,
        address: &Address,
        body: Option<(HeaderName, HeaderValue, String)>,
        accept: Option<HeaderValue>,
    ) -> Result<(Answer, IpAddr), Failure> {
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
    ) -> Result<(Answer, IpAddr), String> {
        let uri = &address.0;
        let host = uri.host().unwrap_or_default();
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(bare.to_owned()).map_err(|error| error.to_string())?;
        let port = uri.port_u16().unwrap_or(443);
        let connected = connect(bare, port, self.directory).await;
        let (stream, from) = connected.map_err(|error| format!("cannot connect: {error}"))?;
        let stream = self.tls.connect(name, stream).await;
        let stream = stream.map_err(|error| format!("no TLS connection: {error}"))?;

        let path = uri.path_and_query().map_or("/", |path| path.as_str());
        let authority = uri.authority().map_or(host, |authority| authority.as_str());
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, authority)
            .header(header::USER_AGENT, AGENT)
            .header(header::CONNECTION, "close");
        let mut content = String::new();
        if let Some((name, value, text)) = body {
            request = request.header(name, value);
            content = text;
        }
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        let request = request
            .body(Full::new(content.into()))
            .map_err(|error| error.to_string())?;

        let settings = Settings {
            head_bytes: HEADER_BYTES,
            ..Settings::default()
        };
        let exchange = Connection::new(stream).send(request, settings);
        let mut exchange = exchange.map_err(|error| why(&error))?;
        let head = exchange.head().await.map_err(|error| why(&error))?;
        let (head, ()) = head.into_parts();
        let body = Limited::new(exchange, MOST_BYTES).collect().await;
        let body = body.map_err(|error| {
            if error.is::<LengthLimitError>() {
                error.to_string()
            } else {
                "error reading a body from connection".to_owned()
            }
        })?;
        let answer = Answer {
            status: head.status,
            headers: head.headers,
            body: body.to_bytes().to_vec(),
        };
        Ok((answer, from))
    }
}

/// Why there is no head of an answer. The texts of `pitu_http` speak of an application, and
/// these are the ones that the log and the status always had.
fn why(error: &Error) -> String {
    let text = match error {
        // Almost always closed. An issuer that speaks before it was asked gets the same text.
        Error::Unsent | Error::Closed | Error::Cut => "connection closed before message completed",
        Error::Io(_) => "connection error",
        Error::Refused(refusal) => match refusal {
            Refusal::StatusLine => "invalid HTTP status line",
            Refusal::HeaderLine => "invalid HTTP header parsed",
            Refusal::HeadTooLarge | Refusal::TooManyHeaders => "message head is too large",
            Refusal::Length => "invalid content-length parsed",
            Refusal::TransferCoding => "unexpected transfer-encoding parsed",
            _ => return error.to_string(),
        },
        _ => return error.to_string(),
    };
    text.to_owned()
}

/// Try each address of a host in turn that the `directory` may name. The name can lead
/// somewhere else each time, so this looks at the address that it connects to.
async fn connect(
    host: &str,
    port: u16,
    directory: Option<IpAddr>,
) -> io::Result<(TcpStream, IpAddr)> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for address in lookup_host((host, port)).await? {
        let ip = address.ip();
        if !may_name(directory, ip) {
            let why = "which is not public, but the directory is at a public address";
            last = io::Error::other(format!("it leads to {ip}, {why}"));
            continue;
        }
        match timeout(CONNECT_LIMIT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok((stream, ip)),
            Ok(Err(error)) => last = error,
            Err(_) => last = io::ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

/// Whether an issuer with its `directory` at one address may send Pitu to another one.
///
/// Somebody on the internet has no business in the networks of this server. The owner chose
/// the directory itself, and an issuer inside a network can name others there.
fn may_name(directory: Option<IpAddr>, address: IpAddr) -> bool {
    !directory.is_some_and(is_public) || is_public(address)
}

/// Networks of IPv4 that are not part of the internet, and how many bits name each.
const SPECIAL: [(Ipv4Addr, u32); 15] = [
    (Ipv4Addr::UNSPECIFIED, 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    // Groups, and everything above them.
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

/// Whether an address belongs to the whole internet. The registries of RFC 6890 list the
/// others. The standard library has no stable function for this.
fn is_public(address: IpAddr) -> bool {
    let address = match address {
        IpAddr::V4(address) => address,
        IpAddr::V6(address) => match (address.to_ipv4_mapped(), address.segments()) {
            (Some(inner), _) => inner,
            // A server without IPv4 reaches every address of it like this, see RFC 6052.
            (_, [0x64, 0xff9b, 0, 0, 0, 0, high, low]) => {
                Ipv4Addr::from(u32::from(high) << 16 | u32::from(low))
            }
            // Protocols such as Teredo, examples, and IPv4 inside of 6to4.
            (_, [0x2001, ..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, ..=0xfff, ..]) => {
                return false;
            }
            (_, [first, ..]) => return first & 0xe000 == 0x2000,
        },
    };
    let is_in = |(network, bits): &(Ipv4Addr, u32)| {
        (u32::from(address) ^ u32::from(*network)) >> (32 - bits) == 0
    };
    !SPECIAL.iter().any(is_in)
}

#[cfg(test)]
mod wire;

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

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

    /// An address of the whole internet.
    const PUBLIC: &str = "172.65.32.248";

    #[test]
    fn a_public_issuer_names_no_address_inside_a_network() {
        for (named, expected) in [
            (PUBLIC, true),
            ("1.1.1.1", true),
            ("9.255.255.255", true),
            ("11.0.0.0", true),
            ("100.63.255.255", true),
            ("100.128.0.0", true),
            ("172.15.255.255", true),
            ("172.32.0.0", true),
            ("223.255.255.255", true),
            ("2606:4700:60:0:f53d:5624:85c7:3a2c", true),
            ("2001:200::1", true),
            // The way of a server without IPv4 to a public address.
            ("64:ff9b::ac41:20f8", true),
            ("::ffff:172.65.32.248", true),
            // This server.
            ("127.0.0.1", false),
            ("127.255.255.254", false),
            ("0.0.0.0", false),
            ("0.1.2.3", false),
            ("::1", false),
            ("::", false),
            // Its networks, and what a hosting company offers there.
            ("10.0.0.1", false),
            ("10.255.255.255", false),
            ("100.64.0.1", false),
            ("100.127.255.255", false),
            ("169.254.169.254", false),
            ("172.16.0.1", false),
            ("172.31.255.255", false),
            ("192.168.0.1", false),
            ("fc00::1", false),
            ("fd00:ec2::254", false),
            ("fe80::1", false),
            ("fec0::1", false),
            // For tests, examples, groups and later.
            ("192.0.0.1", false),
            ("192.0.2.1", false),
            ("192.88.99.1", false),
            ("198.18.0.1", false),
            ("198.19.255.255", false),
            ("198.51.100.1", false),
            ("203.0.113.1", false),
            ("224.0.0.1", false),
            ("239.255.255.255", false),
            ("240.0.0.1", false),
            ("255.255.255.255", false),
            ("100::1", false),
            ("2001:db8::1", false),
            ("3fff::1", false),
            ("5f00::1", false),
            ("ff02::1", false),
            // One of these inside of an address with IPv6.
            ("::ffff:127.0.0.1", false),
            ("::ffff:10.0.0.1", false),
            ("::ffff:169.254.169.254", false),
            ("::127.0.0.1", false),
            ("64:ff9b::a00:1", false),
            ("64:ff9b::a9fe:a9fe", false),
            ("64:ff9b:1::a00:1", false),
            ("2001:0:4136:e378:8000:63bf:3fff:fdd2", false),
            ("2002:a00:1::1", false),
        ] {
            let ip: IpAddr = named.parse().unwrap();
            let public = PUBLIC.parse().unwrap();
            assert_eq!(may_name(Some(public), ip), expected, "{named}");
            // The owner chose the directory, wherever it is.
            assert!(may_name(None, ip), "{named}");
            // One inside a network can name others there, and public ones.
            for private in ["127.0.0.1", "10.0.0.1", "fd00::1", "::ffff:10.0.0.1"] {
                assert!(
                    may_name(Some(private.parse().unwrap()), ip),
                    "{private} {named}"
                );
            }
        }
    }

    #[tokio::test]
    async fn nobody_connects_to_an_address_that_an_issuer_may_not_name() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let public = Some(PUBLIC.parse().unwrap());
        for host in ["127.0.0.1", "localhost", "127.1", "2130706433"] {
            let error = connect(host, port, public).await.unwrap_err().to_string();
            let why = "which is not public, but the directory is at a public address";
            assert!(error.ends_with(why), "{host}: {error}");
        }
        let nobody = timeout(Duration::from_millis(100), listener.accept()).await;
        assert!(nobody.is_err(), "somebody connected");
        // The issuer of a company.
        for directory in [None, Some("10.0.0.1".parse().unwrap())] {
            let (_, from) = connect("127.0.0.1", port, directory).await.unwrap();
            assert_eq!(from.to_string(), "127.0.0.1");
        }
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
                body: Vec::new(),
            };
            let wait = answer.retry_after().unwrap();
            assert!((least..=most).contains(&wait), "{value}: {wait}");
        }
        for value in ["-1", "soon", "1.5"] {
            let headers = [(header::RETRY_AFTER, HeaderValue::from_static(value))];
            let answer = Answer {
                status: StatusCode::OK,
                headers: headers.into_iter().collect(),
                body: Vec::new(),
            };
            assert_eq!(answer.retry_after(), None, "{value}");
        }
    }
}
