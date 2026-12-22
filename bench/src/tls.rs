//! Certificates for each site and the TLS settings both engines share.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use pitu::config::{Config, Site};
use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::ResolvesServerCertUsingSni;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig};

use crate::Error;

fn names(site: &Site) -> Vec<String> {
    site.hosts()
        .map(str::to_ascii_lowercase)
        .chain(site.www_host().map(|host| host.to_ascii_lowercase()))
        .collect()
}

/// Write a self-signed certificate and key for every site.
///
/// # Errors
///
/// Returns an error if a certificate cannot be created or written.
pub fn generate(config: &Config, directory: &Path) -> Result<(), Error> {
    fs::create_dir_all(directory)?;
    for site in &config.sites {
        let certified = rcgen::generate_simple_self_signed(names(site))?;
        fs::write(certificate_path(directory, site), certified.cert.pem())?;
        fs::write(
            key_path(directory, site),
            certified.signing_key.serialize_pem(),
        )?;
    }
    Ok(())
}

/// Path of a site's certificate, in PEM format.
pub fn certificate_path(directory: &Path, site: &Site) -> std::path::PathBuf {
    directory.join(format!("{}.pem", site.host))
}

/// Path of a site's private key, in PEM format.
pub fn key_path(directory: &Path, site: &Site) -> std::path::PathBuf {
    directory.join(format!("{}.key", site.host))
}

/// Pingora's rustls back end installs ring, so hyper uses it here too.
#[expect(deprecated, reason = "ring lacks post-quantum key exchange")]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Select a certificate by TLS server name. An unknown name ends the handshake.
///
/// # Errors
///
/// Returns an error if a certificate or key is missing or invalid.
pub fn certificates(
    config: &Config,
    directory: &Path,
) -> Result<Arc<ResolvesServerCertUsingSni>, Error> {
    let mut resolver = ResolvesServerCertUsingSni::new();
    for site in &config.sites {
        let chain = CertificateDer::pem_file_iter(certificate_path(directory, site))?
            .collect::<Result<Vec<_>, _>>()?;
        let key = PrivateKeyDer::from_pem_file(key_path(directory, site))?;
        let certified = CertifiedKey::from_der(chain, key, &provider())?;
        for name in names(site) {
            resolver.add(&name, certified.clone())?;
        }
    }
    Ok(Arc::new(resolver))
}

/// Server settings for hyper. Pingora builds the equivalent from the same resolver.
///
/// # Errors
///
/// Returns an error if rustls rejects the protocol versions.
pub fn server_config(certificates: Arc<ResolvesServerCertUsingSni>) -> Result<ServerConfig, Error> {
    let mut server = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    server.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(server)
}

/// Client settings that trust only the generated certificates.
///
/// The client offers X25519 first, like browsers do. rustls with ring would
/// offer P-384, which costs about ten times as much on both sides.
///
/// # Errors
///
/// Returns an error if a certificate cannot be read.
pub fn client_config(
    config: &Config,
    directory: &Path,
    protocol: &[u8],
) -> Result<Arc<ClientConfig>, Error> {
    let mut roots = RootCertStore::empty();
    for site in &config.sites {
        let certificate = CertificateDer::from_pem_file(certificate_path(directory, site))
            .map_err(io::Error::other)?;
        roots.add(certificate)?;
    }
    let provider = CryptoProvider {
        kx_groups: vec![X25519, SECP256R1, SECP384R1],
        ..CryptoProvider::clone(&provider())
    };
    let mut client = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![protocol.to_vec()];
    Ok(Arc::new(client))
}
