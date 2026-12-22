//! Certificates and keys on disk.
//!
//! Each site has two files in one folder, named after its id: `shop.crt` with
//! the certificate and its chain, and `shop.key` with the private key. A
//! problem with the files of one site leaves the others alone.
//!
//! No message contains anything from inside a file. Errors of the PEM reader
//! can quote a line, so they are never passed on.

use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::verify_server_name;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use rustls::{Error, InconsistentKeys};

use crate::config::{Config, Site};
use crate::tls::{Certificate, Certificates, Handshakes, Names};

/// Where certificates are, unless the operator names another folder.
pub const FOLDER: &str = "/var/lib/pitu/certs";
/// A chain is a few KiB. This only keeps a wrong file out of memory.
const MOST_BYTES: u64 = 256 * 1024;

/// A folder with the certificates of all sites.
#[derive(Debug)]
pub struct Folder {
    path: PathBuf,
    handshakes: Handshakes,
}

impl Folder {
    /// Use the files in this folder. They are read by [`Folder::load`].
    ///
    /// # Errors
    ///
    /// Returns an error if the system has no random numbers.
    pub fn new(path: PathBuf) -> Result<Self, Error> {
        let handshakes = Handshakes::new()?;
        Ok(Self { path, handshakes })
    }

    /// Read the certificate of every site.
    ///
    /// A site whose files have a problem keeps its certificate from `last`. If
    /// it had none, it has no HTTPS. Every problem is in the result.
    pub fn load(&self, config: &Config, last: &Certificates) -> (Certificates, Vec<Problem>) {
        let mut certificates = Certificates::new(&self.handshakes);
        let mut problems = Vec::new();
        // One message instead of the same one for every site.
        let missing = fs::metadata(&self.path).err();
        if let Some(error) = &missing {
            problems.push(Problem {
                subject: Subject::AllSites,
                path: self.path.clone(),
                fault: Fault::Unreadable(error.kind()),
            });
        }
        for site in &config.sites {
            let id = site.id();
            let old = last.of_site(&id).map(|old| Arc::clone(old.key()));
            let read = if missing.is_some() {
                None
            } else {
                match self.read(&id, site) {
                    Ok(key) => Some(key),
                    Err((path, fault)) => {
                        let subject = if old.is_some() {
                            Subject::KeepsLast(id.to_string())
                        } else {
                            Subject::NoHttps(id.to_string())
                        };
                        problems.push(Problem {
                            subject,
                            path,
                            fault,
                        });
                        None
                    }
                }
            };
            let Some(key) = read.or(old) else { continue };
            let (names, others) = covered(&key, site);
            if !others.is_empty() {
                problems.push(Problem {
                    subject: Subject::Names(id.to_string(), others),
                    path: self.file(&id, "crt"),
                    fault: Fault::NotCovered,
                });
            }
            if names.is_empty() {
                continue;
            }
            match Certificate::new(key, names, &self.handshakes) {
                Ok(certificate) => certificates.insert(id.into_owned(), certificate),
                Err(_) => problems.push(Problem {
                    subject: Subject::NoHttps(id.to_string()),
                    path: self.file(&id, "key"),
                    fault: Fault::Unusable,
                }),
            }
        }
        (certificates, problems)
    }

    /// An id has only lower-case letters, digits, hyphens and dots, so with an
    /// ending it cannot name anything outside the folder.
    fn file(&self, id: &str, ending: &str) -> PathBuf {
        self.path.join(format!("{id}.{ending}"))
    }

    fn read(&self, id: &str, site: &Site) -> Result<Arc<CertifiedKey>, (PathBuf, Fault)> {
        let path = self.file(id, "crt");
        let chain = read(&path, false).and_then(|text| chain(&text));
        let chain = chain.map_err(|fault| (path, fault))?;
        let path = self.file(id, "key");
        let key = read(&path, true).and_then(|text| {
            let key = private_key(&text)?;
            let provider = self.handshakes.provider();
            CertifiedKey::from_der(chain, key, provider).map_err(|error| match error {
                Error::InconsistentKeys(InconsistentKeys::KeyMismatch) => Fault::OtherKey,
                _ => Fault::Unusable,
            })
        });
        let key = key.map_err(|fault| (path, fault))?;
        // The files of another site by mistake. The last certificate is better.
        if covered(&key, site).0.is_empty() {
            return Err((self.file(id, "crt"), Fault::NotCovered));
        }
        Ok(Arc::new(key))
    }
}

/// Read a small file. A private one must not be open to other users.
fn read(path: &Path, private: bool) -> Result<Vec<u8>, Fault> {
    let unreadable = |error: io::Error| Fault::Unreadable(error.kind());
    let check = |metadata: Metadata| {
        let mode = metadata.permissions().mode() & 0o777;
        if !metadata.is_file() {
            Err(Fault::NotAFile)
        } else if private && mode & 0o077 != 0 {
            Err(Fault::OpenToOthers(mode))
        } else {
            Ok(())
        }
    };
    // Opening a pipe would wait for its other end, so look at it first.
    check(fs::metadata(path).map_err(unreadable)?)?;
    let file = File::open(path).map_err(unreadable)?;
    // The name can belong to another file by now.
    check(file.metadata().map_err(unreadable)?)?;
    let mut bytes = Vec::new();
    let mut start = file.take(MOST_BYTES + 1);
    start.read_to_end(&mut bytes).map_err(unreadable)?;
    if u64::try_from(bytes.len()).is_ok_and(|length| length <= MOST_BYTES) {
        Ok(bytes)
    } else {
        Err(Fault::TooLarge)
    }
}

fn chain(text: &[u8]) -> Result<Vec<CertificateDer<'static>>, Fault> {
    // This file may be open to everyone, so a key in it is a leak.
    if text.windows(12).any(|part| part == b"PRIVATE KEY-") {
        return Err(Fault::KeyInChain);
    }
    let chain: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(text).collect();
    let chain = chain.map_err(|_| Fault::NoCertificate)?;
    let first = chain.first().ok_or(Fault::NoCertificate)?;
    ParsedCertificate::try_from(first).map_err(|_| Fault::NoCertificate)?;
    Ok(chain)
}

fn private_key(text: &[u8]) -> Result<PrivateKeyDer<'static>, Fault> {
    let mut keys = PrivateKeyDer::pem_slice_iter(text);
    match (keys.next(), keys.next()) {
        (Some(Ok(key)), None) => Ok(key),
        _ => Err(Fault::NoKey),
    }
}

/// The names of a site that its certificate covers, and those that it does not.
fn covered(key: &CertifiedKey, site: &Site) -> (Names, Vec<String>) {
    let certificate = key.cert.first().map(ParsedCertificate::try_from);
    let covers = |name: &&str| {
        let Some(Ok(certificate)) = &certificate else {
            return false;
        };
        ServerName::try_from(*name).is_ok_and(|name| verify_server_name(certificate, &name).is_ok())
    };
    let redirects = site.redirect_from.iter().map(String::as_str);
    let (names, others): (Vec<_>, Vec<_>) = site.hosts().chain(redirects).partition(covers);
    let others = others.into_iter().map(str::to_ascii_lowercase).collect();
    (names.into_iter().collect(), others)
}

/// Why some names have no HTTPS, or an old certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    subject: Subject,
    path: PathBuf,
    fault: Fault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    AllSites,
    NoHttps(String),
    KeepsLast(String),
    Names(String, Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Unreadable(io::ErrorKind),
    NotAFile,
    TooLarge,
    OpenToOthers(u32),
    NoCertificate,
    KeyInChain,
    NoKey,
    OtherKey,
    Unusable,
    NotCovered,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.subject {
            Subject::AllSites => f.write_str("No certificate was read")?,
            Subject::NoHttps(id) => write!(f, "Site {id} has no HTTPS")?,
            Subject::KeepsLast(id) => write!(f, "Site {id} keeps its last certificate")?,
            Subject::Names(id, names) => {
                write!(f, "Site {id} has no HTTPS for {}", names.join(", "))?;
            }
        }
        write!(f, ": {}: ", self.path.display())?;
        match self.fault {
            Fault::Unreadable(io::ErrorKind::NotFound) => f.write_str("it does not exist"),
            Fault::Unreadable(kind) => write!(f, "{kind}"),
            Fault::NotAFile => f.write_str("this is not a file"),
            Fault::TooLarge => write!(f, "the file is larger than {} KiB", MOST_BYTES / 1024),
            Fault::OpenToOthers(mode) => write!(
                f,
                "other users can use this key (mode {mode:04o}). Set the mode to 0600, and \
                 replace the key if someone else may have read it"
            ),
            Fault::NoCertificate => f.write_str("there is no valid PEM certificate in it"),
            Fault::KeyInChain => {
                f.write_str("there is a private key in it. Only certificates belong here")
            }
            Fault::NoKey => f.write_str("there must be exactly one PEM private key in it"),
            Fault::OtherKey => f.write_str("the key does not belong to the certificate"),
            Fault::Unusable => f.write_str("this type of key is not supported"),
            Fault::NotCovered => f.write_str("the certificate is for other names"),
        }
    }
}
