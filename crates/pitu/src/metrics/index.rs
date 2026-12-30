//! Rows shared only between consecutive appearances of a site.

use std::collections::HashMap;
use std::sync::Arc;

use super::SiteMetrics;
use crate::config::Config;

#[derive(Debug)]
pub(crate) struct Index {
    workers: usize,
    sites: HashMap<Box<str>, Arc<[Arc<SiteMetrics>]>>,
}

impl Index {
    pub(crate) fn new(config: &Config, workers: usize) -> Self {
        Self {
            workers,
            sites: HashMap::new(),
        }
        .next(config)
    }

    pub(crate) fn next(&self, config: &Config) -> Self {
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
