//! Certificates, and a TLS and HTTP/2 client that can break every rule.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{
    CipherSuite, ClientConfig, ClientConnection, HandshakeKind, NamedGroup, RootCertStore,
    SupportedProtocolVersion,
};

use crate::issue::{KINDS, issue, issue_rsa};
use crate::support::{Proxy, Socket, Wire, file};

/// A folder with certificates for one test.
pub struct Certificates(PathBuf);

impl Certificates {
    pub fn new(test: &str) -> Self {
        let path = file(&format!("{test}-certs"));
        // Left over from an earlier run of the same test.
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// Issue a certificate for one site, and return a client that trusts it.
    pub fn issue(&self, site: &str, names: &[&str]) -> Client {
        self.trust(site, issue(&KINDS[0], names))
    }

    /// The same with an RSA key.
    pub fn issue_rsa(&self, site: &str, names: &[&str]) -> Client {
        self.trust(site, issue_rsa(names))
    }

    fn trust(&self, site: &str, issued: (Vec<u8>, String, String)) -> Client {
        let (der, certificate, key) = issued;
        self.write(site, &certificate, &key);
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(der)).unwrap();
        Client {
            roots: Arc::new(roots),
            ..Client::default()
        }
    }

    pub fn write(&self, site: &str, certificate: &str, key: &str) {
        fs::write(self.0.join(format!("{site}.crt")), certificate).unwrap();
        let path = self.0.join(format!("{site}.key"));
        fs::write(&path, key).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

pub type Tls = rustls::StreamOwned<ClientConnection, TcpStream>;

impl Socket for Tls {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}

/// How a client starts its connections. Connections of one client share its
/// tickets.
#[derive(Clone)]
pub struct Client {
    pub roots: Arc<RootCertStore>,
    pub versions: Vec<&'static SupportedProtocolVersion>,
    pub protocols: &'static [&'static str],
    pub groups: Option<Vec<NamedGroup>>,
    /// The only cipher suite that it offers.
    pub suite: Option<CipherSuite>,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            roots: Arc::new(RootCertStore::empty()),
            versions: rustls::ALL_VERSIONS.to_vec(),
            protocols: &[],
            groups: None,
            suite: None,
        }
    }
}

impl Client {
    pub fn config(&self) -> Arc<ClientConfig> {
        let mut provider: CryptoProvider = aws_lc_rs::default_provider();
        if let Some(groups) = &self.groups {
            let known = aws_lc_rs::ALL_KX_GROUPS;
            let find = |name| known.iter().find(|group| group.name() == name);
            let groups = groups.iter().map(|&name| *find(name).unwrap());
            provider.kx_groups = groups.collect();
        }
        if let Some(suite) = self.suite {
            provider.cipher_suites.retain(|own| own.suite() == suite);
        }
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&self.versions)
            .unwrap()
            .with_root_certificates(Arc::clone(&self.roots))
            .with_no_client_auth();
        let protocols = self.protocols.iter();
        config.alpn_protocols = protocols.map(|name| name.as_bytes().to_vec()).collect();
        Arc::new(config)
    }

    /// Finish a handshake for `name`.
    pub fn connect(&self, proxy: &Proxy, name: &str) -> Result<Wire<Tls>, String> {
        connect(&self.config(), proxy.https.unwrap(), name)
    }
}

pub fn connect(
    config: &Arc<ClientConfig>,
    address: SocketAddr,
    name: &str,
) -> Result<Wire<Tls>, String> {
    let name = ServerName::try_from(name.to_owned()).unwrap();
    let mut session = ClientConnection::new(Arc::clone(config), name).unwrap();
    let mut socket = TcpStream::connect(address).unwrap();
    while session.is_handshaking() {
        let done = session.complete_io(&mut socket);
        done.map_err(|error| error.to_string())?;
    }
    Ok(Wire::new(Tls::new(session, socket)))
}

impl Wire<Tls> {
    pub fn session(&self) -> &ClientConnection {
        &self.socket().conn
    }

    pub fn is_resumed(&self) -> bool {
        self.session().handshake_kind() == Some(HandshakeKind::Resumed)
    }

    pub fn group(&self) -> NamedGroup {
        self.session()
            .negotiated_key_exchange_group()
            .unwrap()
            .name()
    }
}
