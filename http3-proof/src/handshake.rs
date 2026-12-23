//! TLS inside of QUIC, with Pitu's own certificates.
//!
//! For TCP, Pitu reads the first message and then picks the settings. A QUIC library
//! does not show that message, so the certificate is picked in the middle of the
//! handshake.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pitu::live::Live;
use pitu::tls::Certificate;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{IdleTimeout, TransportConfig};
use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::kx_group::{SECP256R1, X25519};
use rustls::crypto::aws_lc_rs::{Ticketer, default_provider};
use rustls::server::{ClientHello, NoServerSessionStorage, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::version::TLS13;
use rustls::{Error, ServerConfig};

/// The most requests at the same time on one connection.
const MOST_REQUESTS: u32 = 100;
/// The most one-way streams of a visitor. The standard needs three.
const MOST_ONE_WAY: u32 = 8;
/// The most bytes of a request that wait for Pitu.
const STREAM_BYTES: u32 = 64 * 1024;
/// The same for a whole connection, in each direction.
const CONNECTION_BYTES: u32 = 1024 * 1024;
/// A connection without any packet for this long is gone.
const SILENT: Duration = Duration::from_secs(60);

/// What the handshakes of all connections have in common.
#[derive(Debug)]
pub(crate) struct Handshakes {
    live: Arc<Live>,
    base: ServerConfig,
    transport: Arc<TransportConfig>,
}

impl Handshakes {
    pub fn new(live: Arc<Live>) -> Result<Self, Error> {
        let provider = CryptoProvider {
            kx_groups: vec![X25519, SECP256R1],
            ..default_provider()
        };
        let nobody = Arc::new(Choice {
            live: Arc::clone(&live),
            certificate: OnceLock::new(),
        });
        let mut base = ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&TLS13])?
            .with_no_client_auth()
            .with_cert_resolver(nobody);
        base.alpn_protocols = vec![b"h3".to_vec()];
        base.ticketer = Ticketer::new()?;
        base.session_storage = Arc::new(NoServerSessionStorage {});
        // Early data can be sent again by anybody who saw it.
        base.max_early_data_size = 0;
        Ok(Self {
            live,
            base,
            transport: Arc::new(transport()),
        })
    }

    /// Settings for one connection, and where its certificate will be.
    pub fn next(&self) -> Result<(quinn::ServerConfig, Arc<Choice>), Error> {
        let choice = Arc::new(Choice {
            live: Arc::clone(&self.live),
            certificate: OnceLock::new(),
        });
        let mut tls = self.base.clone();
        tls.cert_resolver = Arc::clone(&choice) as _;
        let crypto =
            QuicServerConfig::try_from(tls).map_err(|error| Error::General(error.to_string()))?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        config.transport_config(Arc::clone(&self.transport));
        Ok((config, choice))
    }
}

/// Finds the certificate for the name that a visitor asks for, and remembers it.
#[derive(Debug)]
pub(crate) struct Choice {
    live: Arc<Live>,
    certificate: OnceLock<Arc<Certificate>>,
}

impl Choice {
    /// Whether the connection may ask for this name.
    pub fn allows(&self, host: &str) -> bool {
        let certificate = self.certificate.get();
        certificate.is_some_and(|certificate| certificate.names().allow(host))
    }
}

impl ResolvesServerCert for Choice {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.to_ascii_lowercase();
        let revision = self.live.current();
        let certificate = Arc::clone(revision.certificates().find(&name)?);
        let settings = Arc::clone(certificate.settings(None));
        let _ = self.certificate.set(certificate);
        settings.cert_resolver.resolve(hello)
    }
}

fn transport() -> TransportConfig {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(MOST_REQUESTS.into())
        .max_concurrent_uni_streams(MOST_ONE_WAY.into())
        .stream_receive_window(STREAM_BYTES.into())
        // Without this line it is unlimited.
        .receive_window(CONNECTION_BYTES.into())
        .send_window(CONNECTION_BYTES.into())
        .max_idle_timeout(IdleTimeout::try_from(SILENT).ok())
        // Nothing in HTTP/3 needs datagrams.
        .datagram_receive_buffer_size(None)
        .datagram_send_buffer_size(0);
    transport
}
