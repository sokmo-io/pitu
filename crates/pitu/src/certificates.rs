//! Certificates and keys on disk.
//!
//! Each site has two files in one folder, named after its id: `shop.crt` with
//! the certificate and its chain, and `shop.key` with the private key. A
//! problem with the files of one site leaves the others alone.
//!
//! A site without these files uses the certificate that [`crate::acme`]
//! got for it, if the configuration turns that on.
//!
//! Only the end date may appear in a message. Errors of the PEM reader can
//! quote a line, so they are never passed on.

mod report;

use std::cmp::Reverse;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::verify_server_name;
use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use rustls::{Error, InconsistentKeys, RootCertStore};

use crate::acme;
use crate::config::{Acme, Config, Site, open_without_waiting};
use crate::dates::utc;
use crate::tls::{Certificate, Certificates, Handshakes, Names, seconds_now};
use crate::x509::Facts;

/// Where certificates are, unless the operator names another folder.
pub const FOLDER: &str = "/var/lib/pitu/certs";
/// A chain is a few KiB. This only keeps a wrong file out of memory.
pub(crate) const MOST_BYTES: u64 = 256 * 1024;
/// Earlier certificates of a site that Pitu keeps for names which the current one lacks.
const MOST_EARLIER: usize = 8;
/// The size of a file with all of them. Each can be as large as a file with one.
/// While a new one takes its place, the file has one more.
pub(crate) const MOST_EARLIER_BYTES: u64 = (MOST_EARLIER as u64 + 1) * MOST_BYTES;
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
    ///
    /// A name that a new certificate does not cover keeps an earlier one as long as that
    /// is valid.
    pub fn load(&self, config: &Config, last: &Certificates) -> (Certificates, Vec<Problem>) {
        let mut certificates = Certificates::new(&self.handshakes);
        let mut problems = Vec::new();
        let missing = self.missing(config);
        let now = seconds_now();
        // One message instead of the same one for every site.
        if let Some(kind) = missing {
            problems.push(Problem {
                subject: Subject::AllSites,
                path: Some(self.path.clone()),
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
                    path: Some(path.clone()),
                    fault,
                });
            }
        }
        for site in &config.sites {
            let read = missing.is_none();
            let automatic = self.issuer(config, &site.id());
            let certificate = self.site(automatic, site, last, read, now, &mut problems);
            if let Some((current, earlier)) = certificate {
                certificates.insert(site.id().into_owned(), current, earlier);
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
            let automatic = self.issuer(config, id);
            let certificate = self.site(automatic, site, last, true, now, &mut problems);
            certificates.remove(id);
            if let Some((current, earlier)) = certificate {
                certificates.insert(id.to_owned(), current, earlier);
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

    fn issuer<'a>(&self, config: &'a Config, id: &str) -> Option<&'a Acme> {
        config.acme.as_ref().filter(|_| !self.provides(id))
    }

    fn site(
        &self,
        automatic: Option<&Acme>,
        site: &Site,
        last: &Certificates,
        read: bool,
        now: u64,
        problems: &mut Vec<Problem>,
    ) -> Option<(Certificate, Vec<Certificate>)> {
        let id = site.id();
        let last_one = last.of_site(&id);
        let old = last_one.map(|old| Arc::clone(old.key()));
        let source = match automatic {
            Some(acme) => acme::certificate_file(&acme.storage, &id),
            None => self.file(&id, "crt"),
        };
        let found = if read {
            self.current(site, automatic, &source, old.as_deref(), now)
        } else {
            Ok(None)
        };
        let (found, mut trouble) = match found {
            Ok(found) => (found, None),
            Err(trouble) => (None, Some(trouble)),
        };
        // The file is not the reason for anything that is wrong with the last certificate.
        let mut reason = found.is_some().then(|| source.clone());
        // One that was an earlier one still ends at its time.
        let mut until = last_one
            .filter(|_| found.is_none())
            .and_then(|old| old.end());
        let mut key = found.or_else(|| old.clone());
        let fault = key
            .as_ref()
            .and_then(|key| out_of_date(key, now, early(automatic)));
        // If one from an issuer begins later, the clock is wrong. Then nobody can say which
        // of the earlier ones are valid.
        let is_clock = |fault: &Fault| automatic.is_some() && *fault == Fault::TooEarly;
        let fault = fault.filter(|fault| !is_clock(fault));
        let in_memory = last.earlier(&id).iter().map(|earlier| earlier.key());
        let mut candidates: Vec<_> = old.iter().chain(in_memory).cloned().collect();
        let mut broken = None;
        let is_enough = |key| fault.is_none() && covered(key, site).1.is_empty();
        if let Some(acme) = automatic.filter(|_| read && !key.as_deref().is_some_and(is_enough)) {
            match self.saved(&acme::earlier_file(&acme.storage, &id)) {
                Ok(saved) => candidates.extend(saved),
                Err(error) => broken = Some(error),
            }
        }
        // One outside its dates is only for names that no valid one has.
        let valid = |other: &&Arc<_>| fault.is_some() && out_of_date(other, now, 0).is_none();
        let better: Vec<_> = candidates.iter().filter(valid).collect();
        let (mut names, mut others) = divide(key.as_deref(), &better, site);
        let mut subject = Subject::NoHttps(id.to_string());
        if old.is_some() {
            subject = Subject::KeepsLast(id.to_string());
        }
        if names.is_empty() {
            // The current one is gone, or the configuration changed.
            if let Some((index, end)) = useful(&others, &candidates, now).first() {
                trouble = trouble.or_else(|| Some((reason.take()?, fault?)));
                key = Some(Arc::clone(&candidates[*index]));
                until = Some(*end);
                (names, others) = divide(key.as_deref(), &[], site);
                let served = site.names().map(str::to_ascii_lowercase);
                let served = served.filter(|name| names.allow(name)).collect();
                subject = Subject::KeepsEarlier(id.to_string(), served);
            }
        }
        problems.extend(trouble.map(|error| Problem::file(subject, error, automatic)));
        let earlier = self.earlier(site, &others, &candidates, now);
        let is_kept = |name: &String| earlier.iter().any(|kept| kept.names().allow(name));
        let (kept, missing): (Vec<_>, Vec<_>) = others.into_iter().partition(is_kept);
        if automatic.is_some() {
            // Pitu itself takes care of names that an automatic certificate lacks. Only
            // a file that it cannot use is a matter for the operator.
            if let Some((path, fault)) = broken.filter(|_| !missing.is_empty()) {
                problems.push(Problem {
                    subject: Subject::Names(id.to_string(), missing),
                    path: Some(path),
                    fault,
                });
            }
        } else if key.is_some() {
            problems.extend(not_covered(&id, kept, missing, reason.as_ref()));
        }
        let key = key.filter(|_| !names.is_empty())?;
        problems.extend(Problem::dates(&id, &key, now, reason, automatic));
        let certificate = Certificate::new(key, names, &self.handshakes);
        if certificate.is_err() {
            let path = automatic.map_or_else(|| self.file(&id, "key"), |_| source);
            problems.push(Problem {
                subject: Subject::NoHttps(id.to_string()),
                path: Some(path),
                fault: Fault::Unusable,
            });
        }
        Some((certificate.ok()?.until(until), earlier))
    }

    /// Read the current certificate of a site. One outside its dates is a fault as long as
    /// the last one is good. There can be no automatic one.
    fn current(
        &self,
        site: &Site,
        automatic: Option<&Acme>,
        source: &Path,
        last: Option<&CertifiedKey>,
        now: u64,
    ) -> Result<Option<Arc<CertifiedKey>>, (PathBuf, Fault)> {
        let found = match automatic {
            Some(_) => self.automatic(source)?,
            None => Some(self.read(&site.id(), site)?),
        };
        let fault = found
            .as_ref()
            .and_then(|key| out_of_date(key, now, early(automatic)));
        match fault.filter(|_| last.is_some_and(|last| is_good(last, site, now))) {
            Some(fault) => Err((source.to_owned(), fault)),
            None => Ok(found),
        }
    }

    /// Those of the `candidates` that still serve one of the `missing` names, for which
    /// an earlier candidate is no help.
    fn earlier(
        &self,
        site: &Site,
        missing: &[String],
        candidates: &[Arc<CertifiedKey>],
        now: u64,
    ) -> Vec<Certificate> {
        let useful = useful(missing, candidates, now).into_iter();
        let made = useful.filter_map(|(index, until)| {
            let key = Arc::clone(&candidates[index]);
            let names = covered(&key, site).0;
            let certificate = Certificate::new(key, names, &self.handshakes);
            Some(certificate.ok()?.until(Some(until)))
        });
        made.collect()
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
        let text = read_saved(path, MOST_BYTES);
        let key = text.and_then(|text| {
            let key = text.map(|text| pair(&text, self.handshakes.provider()));
            key.transpose()
        });
        key.map(|key| key.map(Arc::new))
            .map_err(|fault| (path.to_owned(), fault))
    }

    /// All certificates in a file that Pitu wrote, each with its key. Without a file there
    /// is none.
    fn saved(&self, path: &Path) -> Result<Vec<Arc<CertifiedKey>>, (PathBuf, Fault)> {
        let provider = self.handshakes.provider();
        let pairs = read_saved(path, MOST_EARLIER_BYTES).and_then(|text| {
            let text = text.unwrap_or_default();
            let pairs = pairs(&text).into_iter();
            pairs
                .map(|text| pair(text, provider).map(Arc::new))
                .collect()
        });
        pairs.map_err(|fault| (path.to_owned(), fault))
    }
}

/// What the operator should know about names that the certificate of a site lacks: those
/// that an earlier one still serves, and those without HTTPS.
fn not_covered(
    id: &str,
    kept: Vec<String>,
    missing: Vec<String>,
    path: Option<&PathBuf>,
) -> impl Iterator<Item = Problem> {
    let subjects = [
        (Subject::KeepsEarlier as fn(_, _) -> _, kept),
        (Subject::Names, missing),
    ];
    let subjects = subjects.into_iter().filter(|(_, names)| !names.is_empty());
    subjects.map(move |(subject, names)| Problem {
        subject: subject(id.to_owned(), names),
        path: path.cloned(),
        fault: Fault::NotCovered,
    })
}

/// Which of the `candidates` are valid now and needed for the `missing` names, and when each
/// ends. A name gets the one that lasts longest, so none has to take over from another.
fn useful(missing: &[String], candidates: &[Arc<CertifiedKey>], now: u64) -> Vec<(usize, u64)> {
    let valid = candidates.iter().enumerate().filter_map(|(index, key)| {
        let facts = Facts::read(key.cert.first()?)?;
        let is_valid = out_of_date(key, now, 0).is_none();
        is_valid.then_some((index, facts.until))
    });
    let mut useful: Vec<_> = valid.collect();
    // Of two that end together, the newer one stays first.
    useful.sort_by_key(|(_, until)| Reverse(*until));
    let mut missing: Vec<_> = missing.iter().collect();
    useful.retain(|(index, _)| {
        let (covers, before) = (covers(&candidates[*index]), missing.len());
        missing.retain(|name| !covers(name));
        missing.len() < before
    });
    useful.truncate(MOST_EARLIER);
    useful
}

/// Whether this file has the certificate and its key, so a restart can use it as well.
pub(crate) fn is_saved(path: &Path, used: &CertifiedKey) -> bool {
    let text = read_saved(path, MOST_BYTES).ok().flatten();
    let saved = text.and_then(|text| pair(&text, &default_provider()).ok());
    saved.is_some_and(|saved| saved.cert == used.cert)
}

/// What to save of the certificates that a site had, when it gets a new one.
#[derive(Debug)]
pub(crate) struct Kept {
    /// The names that the new one lacks.
    pub missing: Vec<String>,
    /// Those of them for which there is nothing to save.
    pub unsaved: Vec<String>,
    /// Those of them that a valid certificate in memory serves.
    pub lost: Vec<String>,
    /// Until the new one has its place. It is enough for the names before and after that.
    pub before: Vec<u8>,
    /// From then on.
    pub after: Vec<u8>,
}

/// Choose from the text of the `current` certificate and those of the `earlier` ones.
/// Whatever cannot be read is no help. The certificates in use only show what is lost,
/// because nobody can read their keys from memory.
pub(crate) fn worth_keeping(
    current: &[u8],
    earlier: &[u8],
    new: &[u8],
    used: &[Arc<CertifiedKey>],
    site: &Site,
    now: u64,
) -> Kept {
    let provider = default_provider();
    // One that has expired covers no name, or the only good one for it could go.
    let is_good = |key: &_| !matches!(out_of_date(key, now, 0), Some(Fault::Expired(_)));
    let missing = |text| match pair(text, &provider) {
        Ok(key) if is_good(&key) => covered(&key, site).1,
        _ => site.names().map(str::to_ascii_lowercase).collect(),
    };
    let texts = pairs(current).into_iter().chain(pairs(earlier));
    let texts = texts.filter(|text| text.len() as u64 <= MOST_BYTES);
    let read = texts.filter_map(|text| Some((text, Arc::new(pair(text, &provider).ok()?))));
    let (texts, keys): (Vec<_>, Vec<_>) = read.unzip();
    let needed = |missing: &[String]| {
        let useful = useful(missing, &keys, now).into_iter();
        useful.map(|(index, _)| index).collect::<Vec<_>>()
    };
    let serves =
        |key: &CertifiedKey, name: &str| out_of_date(key, now, 0).is_none() && covers(key)(name);
    let lacks = missing(new);
    let after = needed(&lacks);
    let is_unsaved = |name: &&String| !after.iter().any(|&index| serves(&keys[index], name));
    let unsaved: Vec<_> = lacks.iter().filter(is_unsaved).cloned().collect();
    let is_used = |name: &&String| used.iter().any(|key| serves(key, name));
    let lost = unsaved.iter().filter(is_used).cloned().collect();
    let mut before = after.clone();
    let others = needed(&missing(current)).into_iter();
    before.extend(others.filter(|index| !after.contains(index)));
    // The current one can be needed from then on, and all others until then.
    before.truncate(MOST_EARLIER + 1);
    let concat = |chosen: &[usize]| {
        let chosen = chosen.iter().map(|&index| texts[index]);
        chosen.collect::<Vec<_>>().concat()
    };
    Kept {
        missing: lacks,
        unsaved,
        lost,
        before: concat(&before),
        after: concat(&after),
    }
}

/// Cut a text into parts that each start with a private key.
fn pairs(text: &[u8]) -> Vec<&[u8]> {
    const START: &[u8] = b"-----BEGIN PRIVATE KEY-----";
    let windows = text.windows(START.len()).enumerate();
    let starts = windows.filter_map(|(at, part)| (part == START).then_some(at));
    let starts: Vec<_> = starts.collect();
    let ends = starts.iter().skip(1).copied().chain([text.len()]);
    let parts = starts.iter().zip(ends);
    parts.map(|(&start, end)| &text[start..end]).collect()
}

/// A certificate and its key from one text.
fn pair(text: &[u8], provider: &CryptoProvider) -> Result<CertifiedKey, Fault> {
    let key = private_key(text)?;
    certified(chain(text)?, key, provider)
}

/// Read a file with keys that Pitu wrote, of `most` bytes. There can be none.
pub(crate) fn read_saved(path: &Path, most: u64) -> Result<Option<Vec<u8>>, Fault> {
    match read_most(path, true, most) {
        Err(Fault::Unreadable(io::ErrorKind::NotFound)) => Ok(None),
        text => text.map(Some),
    }
}

/// Read a small file. A private one must not be open to other users.
pub(crate) fn read(path: &Path, private: bool) -> Result<Vec<u8>, Fault> {
    read_most(path, private, MOST_BYTES)
}

fn read_most(path: &Path, private: bool, most: u64) -> Result<Vec<u8>, Fault> {
    let unreadable = |error: io::Error| Fault::Unreadable(error.kind());
    let file = open_without_waiting(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.is_file() {
        return Err(Fault::NotAFile);
    }
    if private && mode & 0o077 != 0 {
        return Err(Fault::OpenToOthers(mode));
    }
    let mut bytes = Vec::new();
    let mut start = file.take(most + 1);
    start.read_to_end(&mut bytes).map_err(unreadable)?;
    if u64::try_from(bytes.len()).is_ok_and(|length| length <= most) {
        Ok(bytes)
    } else {
        Err(Fault::TooLarge(most))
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
    valid_dates(key, now, early).err()
}

fn valid_dates(key: &CertifiedKey, now: u64, early: u64) -> Result<Facts<'_>, Fault> {
    let facts = key
        .cert
        .first()
        .and_then(|first| Facts::read(first))
        .ok_or(Fault::NoDates)?;
    if facts.until < now {
        Err(Fault::Expired(facts.until))
    } else if facts.from > now.saturating_add(early) {
        Err(Fault::TooEarly)
    } else {
        Ok(facts)
    }
}

fn last_third(lifetime: u64, left: u64) -> bool {
    left < lifetime.div_ceil(3)
}

/// How many seconds later a certificate may start. For an automatic one it is as much as an
/// order allows, or else a new one is not used.
fn early(automatic: Option<&Acme>) -> u64 {
    automatic.map_or(0, |_| CLOCK_ERROR)
}

/// Whether browsers accept a certificate now for a name of this site.
fn is_good(key: &CertifiedKey, site: &Site, now: u64) -> bool {
    out_of_date(key, now, 0).is_none() && !covered(key, site).0.is_empty()
}

/// The names of a site that its certificate covers, and those that it does not.
fn covered(key: &CertifiedKey, site: &Site) -> (Names, Vec<String>) {
    divide(Some(key), &[], site)
}

/// The names of a site that get this certificate, and the others. A name for which there
/// is a `better` one is among the others.
fn divide(
    key: Option<&CertifiedKey>,
    better: &[&Arc<CertifiedKey>],
    site: &Site,
) -> (Names, Vec<String>) {
    let has = key.map(covers);
    let better: Vec<_> = better.iter().map(|key| covers(key)).collect();
    let gets = |name: &&str| {
        has.as_ref().is_some_and(|has| has(name)) && !better.iter().any(|has| has(name))
    };
    let (names, others): (Vec<_>, Vec<_>) = site.names().partition(gets);
    let others = others.into_iter().map(str::to_ascii_lowercase).collect();
    (Names::new(&site.id(), names), others)
}

/// A name that the certificate verifier can check, even when no certificate is on disk.
pub fn server_name(name: &str) -> Option<ServerName<'_>> {
    ServerName::try_from(name).ok()
}

/// Whether a certificate is for a name.
pub(crate) fn covers(key: &CertifiedKey) -> impl Fn(&str) -> bool {
    let certificate = key.cert.first().map(ParsedCertificate::try_from);
    move |name| {
        let Some(Ok(certificate)) = &certificate else {
            return false;
        };
        server_name(name).is_some_and(|name| verify_server_name(certificate, &name).is_ok())
    }
}

/// What the operator needs to know about a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    subject: Subject,
    /// Absent if it is about a certificate that Pitu only has in memory.
    path: Option<PathBuf>,
    fault: Fault,
}

impl Problem {
    fn file(subject: Subject, (path, fault): (PathBuf, Fault), automatic: Option<&Acme>) -> Self {
        let fault = match fault {
            Fault::Expired(end) if automatic.is_none() => Fault::ExpiredFile(end),
            other => other,
        };
        Self {
            subject,
            path: Some(path),
            fault,
        }
    }

    fn dates(
        id: &str,
        key: &CertifiedKey,
        now: u64,
        path: Option<PathBuf>,
        automatic: Option<&Acme>,
    ) -> Option<Self> {
        let (subject, fault) = match valid_dates(key, now, 0) {
            Ok(facts)
                if automatic.is_none()
                    && path.is_some()
                    && last_third(facts.lifetime(), facts.until - now) =>
            {
                (Subject::Site(id.to_owned()), Fault::Expiring(facts.until))
            }
            Ok(_) | Err(Fault::NoDates) => return None,
            Err(fault) => (Subject::OutOfDate(id.to_owned()), fault),
        };
        Some(match path {
            Some(path) => Self::file(subject, (path, fault), automatic),
            None => Self {
                subject,
                path,
                fault,
            },
        })
    }

    /// Whether the certificate works and only has to be renewed soon.
    pub(crate) fn is_advice(&self) -> bool {
        matches!(self.fault, Fault::Expiring(_))
    }

    /// The setting to inspect, if it comes from the file.
    pub fn location(&self, locations: &pitu_config::Locations) -> Option<pitu_config::Location> {
        let id = match &self.subject {
            Subject::AllSites => return None,
            Subject::Directory => return locations.directory_ca,
            Subject::Site(id)
            | Subject::NoHttps(id)
            | Subject::KeepsLast(id)
            | Subject::OutOfDate(id)
            | Subject::KeepsEarlier(id, _)
            | Subject::Names(id, _) => id,
        };
        Some(locations.sites.get(id)?.host)
    }

    /// Whether checking the certificates as the service user may help.
    pub fn permission_denied(&self) -> bool {
        self.fault == Fault::Unreadable(io::ErrorKind::PermissionDenied)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    AllSites,
    /// The file with the authority of a test issuer.
    Directory,
    NoHttps(String),
    KeepsLast(String),
    KeepsEarlier(String, Vec<String>),
    Names(String, Vec<String>),
    Site(String),
    OutOfDate(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    Unreadable(io::ErrorKind),
    NotAFile,
    TooLarge(u64),
    OpenToOthers(u32),
    NoCertificate,
    KeyInChain,
    NoKey,
    OtherKey,
    Unusable,
    NotCovered,
    Expired(u64),
    ExpiredFile(u64),
    Expiring(u64),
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
            Subject::Site(id) => write!(f, "Site {id}")?,
            Subject::KeepsLast(id) => write!(f, "Site {id} keeps its last certificate")?,
            Subject::OutOfDate(id) => {
                write!(f, "Browsers refuse the certificate of site {id}")?;
            }
            Subject::KeepsEarlier(id, names) => {
                let names = names.join(", ");
                write!(f, "Site {id} keeps an earlier certificate for {names}")?;
            }
            Subject::Names(id, names) => {
                write!(f, "Site {id} has no HTTPS for {}", names.join(", "))?;
            }
        }
        let certificate = if let Some(path) = &self.path {
            write!(f, ": {}: ", path.display())?;
            "the certificate"
        } else {
            f.write_str(": ")?;
            "its last certificate"
        };
        match self.fault {
            Fault::Unreadable(io::ErrorKind::NotFound) => f.write_str("it does not exist"),
            Fault::Unreadable(kind) => write!(f, "{kind}"),
            Fault::NotAFile => f.write_str("this is not a file"),
            Fault::TooLarge(most) => write!(f, "the file is larger than {} KiB", most / 1024),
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
            Fault::NotCovered => write!(f, "{certificate} is for other names"),
            Fault::Expired(_) => write!(f, "{certificate} has expired"),
            Fault::ExpiredFile(end) => write!(
                f,
                "{certificate} has expired (valid until {}). Replace it and reload Pitu",
                utc(end)
            ),
            Fault::Expiring(end) => write!(
                f,
                "{certificate} expires at {}. Renew it and reload Pitu",
                utc(end)
            ),
            Fault::TooEarly => write!(f, "{certificate} is not valid yet"),
            Fault::NoDates => f.write_str("its dates cannot be read"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn less_than_a_third_is_strict_even_for_short_certificates() {
        const DAY: u64 = 86_400;
        for (lifetime, left, warn) in [
            (6 * DAY, 3 * DAY, false),
            (6 * DAY, 2 * DAY, false),
            (6 * DAY, 2 * DAY - 1, true),
            (90 * DAY, 29 * DAY, true),
            (4, 1, true),
            (1, 0, true),
            (0, 0, false),
            (u64::MAX, u64::MAX, false),
        ] {
            assert_eq!(last_third(lifetime, left), warn, "{lifetime}, {left}");
        }
        for lifetime in (0..100).chain([u64::MAX]) {
            for left in (0..100).chain([lifetime / 3, u64::MAX]) {
                assert_eq!(
                    last_third(lifetime, left),
                    3 * u128::from(left) < u128::from(lifetime)
                );
            }
        }
    }
}
