//! Rows shared only between consecutive appearances of a site.

use std::collections::HashMap;
use std::sync::Arc;

use super::{Dates, SiteMetrics};
use crate::config::Config;
use crate::tls::Certificates;

#[derive(Debug)]
pub(crate) struct Index {
    workers: usize,
    pub(crate) dates: Arc<Dates>,
    sites: HashMap<Box<str>, Arc<[Arc<SiteMetrics>]>>,
}

impl Index {
    pub(crate) fn new(config: &Config, certificates: &Certificates, workers: usize) -> Self {
        Self {
            workers,
            sites: HashMap::new(),
            dates: Arc::default(),
        }
        .next(config, certificates)
    }

    pub(crate) fn next(&self, config: &Config, certificates: &Certificates) -> Self {
        let sites = config.sites.iter().map(|site| {
            let id = site.id();
            let rows = self
                .sites
                .get(&*id)
                .cloned()
                .unwrap_or_else(|| (0..self.workers).map(|_| Arc::default()).collect());
            (id.into(), rows)
        });
        Self {
            workers: self.workers,
            dates: Arc::new(self.dates.next(config, certificates)),
            sites: sites.collect(),
        }
    }

    pub(crate) fn row(&self, id: &str, core: usize) -> Option<Arc<SiteMetrics>> {
        self.sites.get(id)?.get(core).cloned()
    }

    pub(crate) fn total(&self, id: &str) -> Option<SiteMetrics> {
        Some(self.sites.get(id)?.iter().map(AsRef::as_ref).sum())
    }
}
