//! Certificates and keys on disk.
//!
//! Each site has two files in one folder, named after its id: `shop.crt` with
//! the certificate and its chain, and `shop.key` with the private key. A
//! problem with the files of one site leaves the others alone.
//!
//! A site without these files uses the certificate that [`acme`](crate::acme)
//! got for it, if the configuration turns that on.
//!
//! No message contains anything from inside a file. Errors of the PEM reader
//! can quote a line, so they are never passed on.

use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustls::client::verify_server_name;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use rustls::{Error, InconsistentKeys, RootCertStore};

use crate::acme;
use crate::config::{Config, Site};
use crate::tls::{Certificate, Certificates, Handshakes, Names};
use crate::x509::Facts;

/// Where certificates are, unless the operator names another folder.
pub const FOLDER: &str = "/var/lib/pitu/certs";
/// A chain is a few KiB. This only keeps a wrong file out of memory.
const MOST_BYTES: u64 = 256 * 1024;
/// A certificate from an issuer may start this many seconds later, for a clock that
/// is slow.
pub(crate) const CLOCK_ERROR: u64 = 5 * 60;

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
    /// it had none, it has no HTTPS. Dates are such a problem only while the last
    /// certificate is valid. Every problem is in the result.
    pub fn load(&self, config: &Config, last: &Certificates) -> (Certificates, Vec<Problem>) {
        let mut certificates = Certificates::new(&self.handshakes);
        let mut problems = Vec::new();
        let missing = self.missing(config);
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_secs();
        // One message instead of the same one for every site.
        if let Some(kind) = missing {
            problems.push(Problem {
                subject: Subject::AllSites,
                path: self.path.clone(),
                fault: Fault::Unreadable(kind),
            });
        }
        let authorities_file = config
            .acme
            .as_ref()
            .and_then(|acme| acme.directory_ca.as_ref());
        if let Some(path) = authorities_file {
            if let Err(fault) = authorities(path) {
                problems.push(Problem {
                    subject: Subject::Directory,
                    path: path.clone(),
                    fault,
                });
            }
        }
        for site in &config.sites {
            let read = missing.is_none();
            let certificate = self.site(config, site, last, read, now, &mut problems);
            if let Some(certificate) = certificate {
                certificates.insert(site.id().into_owned(), certificate);
            }
        }
        (certificates, problems)
    }

    /// Read the certificate of one site again, by its id. The other sites keep
    /// theirs. `now` is the time by which its order was checked.
    pub(crate) fn refresh(
        &self,
        config: &Config,
        last: &Certificates,
        id: &str,
        now: u64,
    ) -> (Certificates, Vec<Problem>) {
        let mut certificates = last.clone();
        let mut problems = Vec::new();
        if let Some(site) = config.sites.iter().find(|site| site.id() == id) {
            let certificate = self.site(config, site, last, true, now, &mut problems);
            certificates.remove(id);
            if let Some(certificate) = certificate {
                certificates.insert(id.to_owned(), certificate);
            }
        }
        (certificates, problems)
    }

    /// Why the folder cannot be read, if that is a problem. With automatic
    /// certificates, nobody has to create it.
    fn missing(&self, config: &Config) -> Option<io::ErrorKind> {
        let kind = fs::metadata(&self.path).err()?.kind();
        let optional = config.acme.is_some() && kind == io::ErrorKind::NotFound;
        (!optional).then_some(kind)
    }

    /// Whether the operator put a file for a site into the folder. When in
    /// doubt it is yes, and Pitu asks nobody for a certificate.
    pub(crate) fn provides(&self, id: &str) -> bool {
        ["crt", "key"].iter().any(|ending| {
            fs::symlink_metadata(self.file(id, ending))
                .map_or_else(|error| error.kind() != io::ErrorKind::NotFound, |_| true)
        })
    }

    fn site(
        &self,
        config: &Config,
        site: &Site,
        last: &Certificates,
        read: bool,
        now: u64,
        problems: &mut Vec<Problem>,
    ) -> Option<Certificate> {
        let id = site.id();
        let old = last.of_site(&id).map(|old| Arc::clone(old.key()));
        let automatic = config.acme.as_ref().filter(|_| !self.provides(&id));
        let source = match automatic {
            Some(acme) => acme::certificate_file(&acme.storage, &id),
            None => self.file(&id, "crt"),
        };
        let found = match automatic {
            _ if !read => None,
            Some(_) => self.automatic(&source).transpose(),
            None => Some(self.read(&id, site)),
        };
        let found = match found {
            Some(Ok(key)) => {
                // As much as an order allows, or else a new certificate is not used.
                let early = automatic.map_or(0, |_| CLOCK_ERROR);
                match out_of_date(&key, now, early) {
                    Some(fault) if old.as_ref().is_some_and(|old| is_good(old, site, now)) => {
                        Some(Err((source.clone(), fault)))
                    }
                    _ => Some(Ok(key)),
                }
            }
            found => found,
        };
        let found = match found {
            Some(Err((path, fault))) => {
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
            Some(Ok(key)) => Some(key),
            None => None,
        };
        let key = found.or(old)?;
        let (names, others) = covered(&key, site);
        // Pitu itself takes care of names that an automatic certificate lacks.
        if !others.is_empty() && automatic.is_none() {
            problems.push(Problem {
                subject: Subject::Names(id.to_string(), others),
                path: source.clone(),
                fault: Fault::NotCovered,
            });
        }
        if names.is_empty() {
            return None;
        }
        // Nobody can say more about dates that cannot be read.
        let fault = out_of_date(&key, now, 0).filter(|fault| *fault != Fault::NoDates);
        if let Some(fault) = fault {
            problems.push(Problem {
                subject: Subject::OutOfDate(id.to_string()),
                path: source.clone(),
                fault,
            });
        }
        let certificate = Certificate::new(key, names, &self.handshakes);
        if certificate.is_err() {
            let path = automatic.map_or_else(|| self.file(&id, "key"), |_| source);
            problems.push(Problem {
                subject: Subject::NoHttps(id.to_string()),
                path,
                fault: Fault::Unusable,
            });
        }
        certificate.ok()
    }

    /// An id has only lower-case letters, digits, hyphens and dots, so with an
    /// ending it cannot name anything outside the folder.
    fn file(&self, id: &str, ending: &str) -> PathBuf {
        self.path.join(format!("{id}.{ending}"))
    }

    fn read(&self, id: &str, site: &Site) -> Result<Arc<CertifiedKey>, (PathBuf, Fault)> {
        let path = self.file(id, "crt");
        let chain = read(&path, false).and_then(|text| {
            // This file may be open to everyone, so a key in it is a leak.
            if text.windows(12).any(|part| part == b"PRIVATE KEY-") {
                return Err(Fault::KeyInChain);
            }
            chain(&text)
        });
        let chain = chain.map_err(|fault| (path, fault))?;
        let path = self.file(id, "key");
        let key = read(&path, true).and_then(|text| {
            let key = private_key(&text)?;
            certified(chain, key, self.handshakes.provider())
        });
        let key = key.map_err(|fault| (path, fault))?;
        // The files of another site by mistake. The last certificate is better.
        if covered(&key, site).0.is_empty() {
            return Err((self.file(id, "crt"), Fault::NotCovered));
        }
        Ok(Arc::new(key))
    }

    /// The certificate that Pitu got for a site, with its key in one file.
    /// There is none until the first one is issued.
    fn automatic(&self, path: &Path) -> Result<Option<Arc<CertifiedKey>>, (PathBuf, Fault)> {
        let text = match read(path, true) {
            Err(Fault::Unreadable(io::ErrorKind::NotFound)) => return Ok(None),
            text => text,
        };
        let key = text.and_then(|text| {
            let key = private_key(&text)?;
            certified(chain(&text)?, key, self.handshakes.provider())
        });
        key.map(|key| Some(Arc::new(key)))
            .map_err(|fault| (path.to_owned(), fault))
    }
}

/// Read a small file. A private one must not be open to other users.
pub(crate) fn read(path: &Path, private: bool) -> Result<Vec<u8>, Fault> {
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

/// The certificates in a PEM text. The first one has to be readable.
pub(crate) fn chain(text: &[u8]) -> Result<Vec<CertificateDer<'static>>, Fault> {
    let chain: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(text).collect();
    let chain = chain.map_err(|_| Fault::NoCertificate)?;
    let first = chain.first().ok_or(Fault::NoCertificate)?;
    ParsedCertificate::try_from(first).map_err(|_| Fault::NoCertificate)?;
    Ok(chain)
}

/// The authorities in the PEM file of the `directory_ca` setting. There is at least one.
pub(crate) fn authorities(path: &Path) -> Result<RootCertStore, Fault> {
    let text = read(path, false)?;
    let found: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&text).collect();
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(found.map_err(|_| Fault::NoCertificate)?);
    if roots.is_empty() {
        Err(Fault::NoCertificate)
    } else {
        Ok(roots)
    }
}

fn private_key(text: &[u8]) -> Result<PrivateKeyDer<'static>, Fault> {
    let mut keys = PrivateKeyDer::pem_slice_iter(text);
    match (keys.next(), keys.next()) {
        (Some(Ok(key)), None) => Ok(key),
        _ => Err(Fault::NoKey),
    }
}

/// Put a certificate and its key together, if they belong together.
pub(crate) fn certified(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    provider: &CryptoProvider,
) -> Result<CertifiedKey, Fault> {
    CertifiedKey::from_der(chain, key, provider).map_err(|error| match error {
        Error::InconsistentKeys(InconsistentKeys::KeyMismatch) => Fault::OtherKey,
        _ => Fault::Unusable,
    })
}

/// Why browsers refuse a certificate now, if they do. It may start `early` seconds
/// later.
fn out_of_date(key: &CertifiedKey, now: u64, early: u64) -> Option<Fault> {
    let Some(facts) = key.cert.first().and_then(|first| Facts::read(first)) else {
        return Some(Fault::NoDates);
    };
    if facts.until < now {
        Some(Fault::Expired)
    } else if facts.from > now.saturating_add(early) {
        Some(Fault::TooEarly)
    } else {
        None
    }
}

/// Whether browsers accept a certificate now for a name of this site.
fn is_good(key: &CertifiedKey, site: &Site, now: u64) -> bool {
    out_of_date(key, now, 0).is_none() && !covered(key, site).0.is_empty()
}

/// The names of a site that its certificate covers, and those that it does not.
fn covered(key: &CertifiedKey, site: &Site) -> (Names, Vec<String>) {
    let covers = covers(key);
    let (names, others): (Vec<_>, Vec<_>) = site.names().partition(|name| covers(name));
    let others = others.into_iter().map(str::to_ascii_lowercase).collect();
    (names.into_iter().collect(), others)
}

/// Whether a certificate is for a name.
pub(crate) fn covers(key: &CertifiedKey) -> impl Fn(&str) -> bool {
    let certificate = key.cert.first().map(ParsedCertificate::try_from);
    move |name| {
        let Some(Ok(certificate)) = &certificate else {
            return false;
        };
        ServerName::try_from(name).is_ok_and(|name| verify_server_name(certificate, &name).is_ok())
    }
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
    /// The file with the authority of a test issuer.
    Directory,
    NoHttps(String),
    KeepsLast(String),
    Names(String, Vec<String>),
    OutOfDate(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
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
    Expired,
    TooEarly,
    NoDates,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.subject {
            Subject::AllSites => f.write_str("No certificate was read")?,
            Subject::Directory => {
                f.write_str("No certificate can be requested: directory_ca")?;
            }
            Subject::NoHttps(id) => write!(f, "Site {id} has no HTTPS")?,
            Subject::KeepsLast(id) => write!(f, "Site {id} keeps its last certificate")?,
            Subject::OutOfDate(id) => {
                write!(f, "Browsers refuse the certificate of site {id}")?;
            }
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
            Fault::Expired => f.write_str("the certificate has expired"),
            Fault::TooEarly => f.write_str("the certificate is not valid yet"),
            Fault::NoDates => f.write_str("its dates cannot be read"),
        }
    }
}
