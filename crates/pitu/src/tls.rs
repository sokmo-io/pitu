//! TLS settings, the certificate for each name, and the names that a secured
//! connection may ask for.
//!
//! [`certificates`](crate::certificates) reads the files. This module does not
//! touch a socket.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustls::crypto::aws_lc_rs::kx_group::{SECP256R1, X25519, X25519MLKEM768};
use rustls::crypto::aws_lc_rs::{Ticketer, default_provider};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::server::{
    NoServerSessionStorage, ProducesTickets, ResolvesServerCert, ResolvesServerCertUsingSni,
};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::version::{TLS12, TLS13};
use rustls::{Error, NamedGroup, ServerConfig};

use crate::config::Site;

/// The protocols that Pitu offers after a handshake, best first.
const PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// The groups for the key exchange in Pitu's own order, fastest first. This one
/// is for every client that knows it.
///
/// There are two lists because rustls ranks groups by itself, in whatever order
/// they are listed: post-quantum ones, then P-384, then the others. P-384 is in
/// neither list. It costs an extra round trip and several times the processor
/// time.
const FIRST: &[&dyn SupportedKxGroup] = &[X25519];
/// For all other clients. The first of these is safe against quantum computers.
const OTHERS: &[&dyn SupportedKxGroup] = &[X25519MLKEM768, SECP256R1];

/// What every handshake of a server shares. It lives as long as the server, so
/// that a reload does not make returning visitors start over.
#[derive(Debug)]
pub struct Handshakes {
    first: Arc<CryptoProvider>,
    others: Arc<CryptoProvider>,
    /// One set of keys for all cores. It replaces them every six hours and
    /// accepts a ticket for twelve hours at most.
    tickets: Arc<dyn ProducesTickets>,
    /// For a name without a certificate. It refuses in the words of TLS.
    refusal: Arc<ServerConfig>,
}

impl Handshakes {
    /// Create the first keys for tickets.
    ///
    /// # Errors
    ///
    /// Returns an error if the system has no random numbers.
    pub fn new() -> Result<Self, Error> {
        let provider = |groups: &[&'static dyn SupportedKxGroup]| {
            Arc::new(CryptoProvider {
                kx_groups: groups.to_vec(),
                ..default_provider()
            })
        };
        let first = provider(FIRST);
        let tickets = Ticketer::new()?;
        let nobody = Arc::new(ResolvesServerCertUsingSni::new());
        Ok(Self {
            refusal: config(&first, &tickets, nobody)?,
            others: provider(OTHERS),
            first,
            tickets,
        })
    }

    /// The algorithms, for reading keys.
    pub(crate) fn provider(&self) -> &CryptoProvider {
        &self.first
    }
}

fn config(
    provider: &Arc<CryptoProvider>,
    tickets: &Arc<dyn ProducesTickets>,
    resolver: Arc<dyn ResolvesServerCert>,
) -> Result<Arc<ServerConfig>, Error> {
    let mut config = ServerConfig::builder_with_provider(Arc::clone(provider))
        .with_protocol_versions(&[&TLS13, &TLS12])?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = PROTOCOLS.map(<[u8]>::to_vec).into();
    config.ticketer = Arc::clone(tickets);
    // Tickets do the same without memory on this side.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(Arc::new(config))
}

/// Names that a certificate covers and that belong to its site.
///
/// A secured connection may ask for these only. The client checked the
/// certificate for one of them, and may use the connection for the others. RFC
/// 9110, section 7.4, wants a server to refuse any other name. Pitu also refuses
/// a name of another site that shares the certificate, so that one connection
/// never reaches two sites. A client then opens another one.
///
/// A connection keeps these over a reload, which can give a name to another site. So
/// they know whose they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    /// The id of the site.
    site: String,
    hosts: HashSet<String>,
}

impl Names {
    /// Names of the site with this id.
    pub fn new<S: AsRef<str>>(site: &str, hosts: impl IntoIterator<Item = S>) -> Self {
        let hosts = hosts.into_iter();
        Self {
            site: site.to_owned(),
            hosts: hosts
                .map(|name| name.as_ref().to_ascii_lowercase())
                .collect(),
        }
    }

    /// Whether they belong to this site.
    pub fn are_of(&self, site: &Site) -> bool {
        site.has_id(&self.site)
    }

    /// Whether a connection for these names may ask for `host`, which is in
    /// lower case and has no final dot.
    pub fn allow(&self, host: &str) -> bool {
        self.hosts.contains(host)
    }

    /// Whether there is no name.
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

/// The certificate of one site, ready for handshakes.
#[derive(Debug)]
pub struct Certificate {
    key: Arc<CertifiedKey>,
    names: Names,
    first: Arc<ServerConfig>,
    others: Arc<ServerConfig>,
    /// The last second in which it is used. Only an earlier certificate has one, which
    /// serves the names that a newer one lacks.
    until: Option<u64>,
}

impl Certificate {
    pub(crate) fn new(
        key: Arc<CertifiedKey>,
        names: Names,
        handshakes: &Handshakes,
    ) -> Result<Self, Error> {
        let build = |provider| {
            let resolver = Arc::new(SingleCertAndKey::from(Arc::clone(&key)));
            config(provider, &handshakes.tickets, resolver)
        };
        Ok(Self {
            first: build(&handshakes.first)?,
            others: build(&handshakes.others)?,
            names,
            key,
            until: None,
        })
    }

    /// Use it only until this second, if there is one.
    pub(crate) fn until(self, until: Option<u64>) -> Self {
        Self { until, ..self }
    }

    /// The last second in which it is used, if it has one.
    pub(crate) fn end(&self) -> Option<u64> {
        self.until
    }

    pub(crate) fn has_ended(&self) -> bool {
        // Most certificates have no end here, so a handshake reads no clock for them.
        self.until.is_some_and(|until| until < seconds_now())
    }

    pub(crate) fn key(&self) -> &Arc<CertifiedKey> {
        &self.key
    }

    /// The names that a connection with this certificate may ask for.
    pub fn names(&self) -> &Names {
        &self.names
    }

    /// The settings for a client that knows these key exchange groups.
    pub fn settings(&self, groups: Option<&[NamedGroup]>) -> &Arc<ServerConfig> {
        let first = |groups: &[NamedGroup]| FIRST.iter().any(|own| groups.contains(&own.name()));
        if groups.is_some_and(first) {
            &self.first
        } else {
            &self.others
        }
    }
}

/// Seconds since 1970.
pub(crate) fn seconds_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// The certificate of a site, and earlier ones for names that it lacks. Those that last longest
/// come first.
#[derive(Debug, Clone)]
struct OfSite {
    current: Arc<Certificate>,
    earlier: Vec<Arc<Certificate>>,
}

/// The certificates of one revision.
#[derive(Debug, Clone, Default)]
pub struct Certificates {
    names: HashMap<String, Arc<Certificate>>,
    sites: HashMap<String, OfSite>,
    refusal: Option<Arc<ServerConfig>>,
}

impl Certificates {
    pub(crate) fn new(handshakes: &Handshakes) -> Self {
        Self {
            refusal: Some(Arc::clone(&handshakes.refusal)),
            ..Self::default()
        }
    }

    /// Use a certificate for the names that it covers, and `earlier` ones for the others.
    pub(crate) fn insert(&mut self, site: String, current: Certificate, earlier: Vec<Certificate>) {
        let current = Arc::new(current);
        let earlier: Vec<_> = earlier.into_iter().map(Arc::new).collect();
        for certificate in std::iter::once(&current).chain(&earlier) {
            for name in &certificate.names.hosts {
                let name = self.names.entry(name.clone());
                name.or_insert_with(|| Arc::clone(certificate));
            }
        }
        self.sites.insert(site, OfSite { current, earlier });
    }

    /// Forget the certificates of a site.
    pub(crate) fn remove(&mut self, site: &str) {
        if let Some(OfSite { current, earlier }) = self.sites.remove(site) {
            let is_old = |other: &Arc<Certificate>| {
                let mut old = std::iter::once(&current).chain(&earlier);
                old.any(|old| Arc::ptr_eq(other, old))
            };
            self.names.retain(|_, other| !is_old(other));
        }
    }

    /// The certificate of a site, by its id.
    pub fn of_site(&self, id: &str) -> Option<&Arc<Certificate>> {
        self.sites.get(id).map(|site| &site.current)
    }

    /// Earlier certificates of a site that still serve a name.
    pub(crate) fn earlier(&self, id: &str) -> &[Arc<Certificate>] {
        self.sites.get(id).map_or(&[], |site| &site.earlier)
    }

    /// The certificate for the name in a handshake. There is no default, so an
    /// unknown name never gets the certificate of some site.
    pub fn find(&self, name: &str) -> Option<&Arc<Certificate>> {
        let certificate = self.names.get(name);
        certificate.filter(|certificate| !certificate.has_ended())
    }

    /// Settings that refuse a handshake.
    pub fn refusal(&self) -> Option<&Arc<ServerConfig>> {
        self.refusal.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use rustls::CipherSuite::*;

    use super::*;

    #[test]
    fn names_are_compared_in_lower_case_and_in_full() {
        let names = Names::new("example", ["Example.com", "www.example.com"]);
        for (host, allowed) in [
            ("example.com", true),
            ("www.example.com", true),
            ("shop.example.com", false),
            ("example.co", false),
            ("example.com.", false),
            ("", false),
        ] {
            assert_eq!(names.allow(host), allowed, "{host}");
        }
        assert!(!Names::default().allow("example.com"));
    }

    #[test]
    fn p_384_is_not_offered() {
        let offered: Vec<_> = FIRST.iter().chain(OTHERS).map(|own| own.name()).collect();
        let expected = [
            NamedGroup::X25519,
            NamedGroup::X25519MLKEM768,
            NamedGroup::secp256r1,
        ];
        assert_eq!(offered, expected);
    }

    /// RFC 9113, appendix A, lists the ones that HTTP/2 does not want.
    #[test]
    fn every_cipher_suite_is_good_for_http2() {
        let handshakes = Handshakes::new().unwrap();
        for provider in [&handshakes.first, &handshakes.others] {
            let suites = provider
                .cipher_suites
                .iter()
                .map(rustls::SupportedCipherSuite::suite);
            let mut offered: Vec<_> = suites.collect();
            offered.sort_by_key(|&suite| u16::from(suite));
            let expected = [
                TLS13_AES_128_GCM_SHA256,
                TLS13_AES_256_GCM_SHA384,
                TLS13_CHACHA20_POLY1305_SHA256,
                TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
                TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
                TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
                TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
                TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
                TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
            ];
            assert_eq!(offered, expected);
        }
    }
}
