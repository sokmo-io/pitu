//! What both protocols share: TLS, the headers of a browser, and what a client saw.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pitu_bench::Error;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CipherSuite, ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::{h1, h2};

pub const HOST: &str = "example.com";

/// About 700 bytes, as from a browser with one cookie.
pub const HEADERS: [(&str, &str); 7] = [
    (
        "user-agent",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/140.0.0.0 Safari/537.36",
    ),
    (
        "accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
    ),
    ("accept-language", "en-GB,en;q=0.9,ms;q=0.8"),
    ("accept-encoding", "gzip, deflate, br, zstd"),
    ("referer", "https://example.com/posts?page=2"),
    ("sec-fetch-mode", "navigate"),
    (
        "cookie",
        "session=eyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6Ik\
         eyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6IkeyJpdiI6Ik",
    ),
];

/// The certificate of a benchmark is made on the spot, so nobody signed it.
#[derive(Debug)]
struct Anyone(Arc<CryptoProvider>);

impl ServerCertVerifier for Anyone {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// TLS that offers one protocol, and prefers AES-128 like browsers do.
pub fn connector(h2: bool) -> Result<TlsConnector, Error> {
    #[expect(deprecated, reason = "every server here offers X25519")]
    let mut provider = ring::default_provider();
    let first = CipherSuite::TLS13_AES_128_GCM_SHA256;
    provider
        .cipher_suites
        .sort_by_key(|suite| suite.suite() != first);
    let provider = Arc::new(provider);
    let mut config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anyone(provider)))
        .with_no_client_auth();
    let protocol: &[u8] = if h2 { b"h2" } else { b"http/1.1" };
    config.alpn_protocols = vec![protocol.to_vec()];
    Ok(Arc::new(config).into())
}

/// What all connections saw together.
#[derive(Debug, Default)]
pub struct Seen {
    /// The warm-up is over.
    pub recording: bool,
    pub complete: u64,
    /// Complete answers by time in microseconds, in steps of about 1%.
    pub latencies: BTreeMap<u32, u64>,
    /// The server closed the connection before it answered. Browsers send such
    /// a request again.
    pub retried: u64,
    /// Requests that a visitor would notice, by reason.
    pub failed: BTreeMap<String, u64>,
    pub reopened: u64,
    /// Cipher, key exchange and protocol.
    pub negotiated: String,
}

impl Seen {
    pub fn complete(&mut self, since: Instant) {
        if !self.recording {
            return;
        }
        self.complete += 1;
        let time = since.elapsed().as_micros() as u32;
        let step = 1 << (32 - time.leading_zeros()).saturating_sub(7);
        *self.latencies.entry(time / step * step).or_default() += 1;
    }

    pub fn fail(&mut self, reason: &str) {
        *self.failed.entry(reason.to_owned()).or_default() += 1;
    }

    /// The time that this part of the requests did not exceed, in microseconds.
    pub fn quantile(&self, part: f64) -> u32 {
        let rank = (self.complete as f64 * part).ceil() as u64;
        let mut sum = 0;
        let slowest = self.latencies.iter().find(|(_, count)| {
            sum += **count;
            sum >= rank
        });
        slowest.map_or(0, |(time, _)| *time)
    }
}

/// When each request that a connection may have open has to start, the earliest first.
pub type Slots = VecDeque<Instant>;

/// Add a request. Answers can end in another order than their requests began, and one
/// that is due must not wait behind a later one.
pub fn plan(slots: &mut Slots, due: Instant) {
    let place = slots.partition_point(|&other| other <= due);
    slots.insert(place, due);
}

pub struct Client {
    pub address: String,
    pub h2: bool,
    /// Requests at the same time on one connection.
    pub slots: u32,
    pub path: String,
    pub size: usize,
    /// Bytes that each request sends to the application.
    pub upload: usize,
    /// The request says how many bytes that are.
    pub announced: bool,
    /// Time between two requests of a slot, or none to send the next at once.
    pub interval: Option<Duration>,
    pub tls: TlsConnector,
    pub seen: RefCell<Seen>,
}

impl Client {
    /// The start of the request after one that was due at `due`.
    pub fn next(&self, due: Instant) -> Instant {
        self.interval
            .map_or_else(Instant::now, |interval| due + interval)
    }

    async fn open(&self) -> Result<TlsStream<TcpStream>, String> {
        let stream = TcpStream::connect(&self.address).await;
        let stream = stream.map_err(|error| format!("connect: {error}"))?;
        let _ = stream.set_nodelay(true);
        let name = ServerName::try_from(HOST).map_err(|error| error.to_string())?;
        let stream = self.tls.connect(name, stream).await;
        let stream = stream.map_err(|error| format!("handshake: {error}"))?;
        let session = stream.get_ref().1;
        self.seen.borrow_mut().negotiated = format!(
            "{:?} {:?} {:?}",
            session.negotiated_cipher_suite().map(|suite| suite.suite()),
            session
                .negotiated_key_exchange_group()
                .map(rustls::crypto::SupportedKxGroup::name),
            session.alpn_protocol().map(String::from_utf8_lossy),
        );
        Ok(stream)
    }

    /// Send requests for ever, and connect again whenever the server closes.
    pub async fn run(self: Rc<Self>, first: Instant) {
        let interval = self.interval.unwrap_or_default();
        let slots = 0..self.slots;
        let mut slots: Slots = slots
            .map(|slot| first + interval * slot / self.slots)
            .collect();
        loop {
            let stream = match self.open().await {
                Ok(stream) => stream,
                Err(reason) => {
                    self.seen.borrow_mut().fail(&reason);
                    sleep(Duration::from_millis(5)).await;
                    continue;
                }
            };
            let end = if self.h2 {
                h2::connection(&self, stream, &mut slots).await
            } else {
                h1::connection(&self, stream, &mut slots).await
            };
            let mut seen = self.seen.borrow_mut();
            seen.reopened += 1;
            if let Err(reason) = end {
                seen.fail(&reason);
            }
        }
    }
}
