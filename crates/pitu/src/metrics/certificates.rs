//! Dates belong to the certificates offered to new connections.
//! No keys or request rows are kept by a job.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use crate::acme::wanted;
use crate::config::Config;
use crate::tls::Certificates;
use crate::x509::Facts;

#[doc(hidden)]
#[derive(Debug)]
pub struct CertificateMetrics {
    pub expiry: Option<u64>,
    pub last_failure: Option<u64>,
}

#[derive(Debug)]
struct Leaf {
    expiry: Option<u64>,
    serve_until: Option<u64>,
}

#[derive(Debug)]
struct Site {
    leaves: Vec<Leaf>,
    names: Vec<String>,
    failure: Arc<LastFailure>,
}

impl Site {
    fn expiry(&self, now: u64) -> Option<u64> {
        let mut first = None;
        for leaf in &self.leaves {
            if leaf.serve_until.is_some_and(|end| now > end) {
                continue;
            }
            // An unknown date can be earlier than every known one.
            let end = leaf.expiry?;
            first = Some(first.map_or(end, |earlier: u64| earlier.min(end)));
        }
        first
    }
}

// Zero is a real Unix timestamp. The first failure makes the gauge present.
#[derive(Debug, Default)]
pub(crate) struct LastFailure(OnceLock<AtomicU64>);

impl LastFailure {
    pub(crate) fn record(&self, now: u64) {
        self.0
            .get_or_init(|| AtomicU64::new(now))
            .store(now, Relaxed);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Dates {
    issuer: Option<(String, PathBuf)>,
    sites: HashMap<Box<str>, Site>,
}

impl Dates {
    pub(super) fn next(&self, config: &Config, certificates: &Certificates) -> Self {
        let issuer = config
            .acme
            .as_ref()
            .map(|acme| (acme.directory.clone(), acme.storage.clone()));
        let sites = config
            .sites
            .iter()
            .map(|site| {
                let id = site.id();
                let names = wanted(site);
                // Reuse only across consecutive matching configurations. A late
                // job still has its old gauge even if these names have returned.
                let failure = self
                    .sites
                    .get(&*id)
                    .filter(|old| issuer == self.issuer && old.names == names)
                    .map(|old| Arc::clone(&old.failure))
                    .unwrap_or_default();
                let current = certificates.of_site(&id).into_iter();
                let leaves = current
                    .chain(certificates.earlier(&id))
                    .map(|cert| {
                        let leaf = cert.key().cert.first();
                        Leaf {
                            expiry: leaf
                                .and_then(|der| Facts::read(der))
                                .map(|facts| facts.until),
                            serve_until: cert.end(),
                        }
                    })
                    .collect();
                (
                    id.into(),
                    Site {
                        leaves,
                        names,
                        failure,
                    },
                )
            })
            .collect();
        Self { issuer, sites }
    }

    pub(crate) fn failure(&self, id: &str) -> Option<Arc<LastFailure>> {
        Some(Arc::clone(&self.sites.get(id)?.failure))
    }

    pub(crate) fn snapshot(&self, id: &str, now: u64) -> Option<CertificateMetrics> {
        let site = self.sites.get(id)?;
        Some(CertificateMetrics {
            expiry: site.expiry(now),
            last_failure: site.failure.0.get().map(|date| date.load(Relaxed)),
        })
    }
}
