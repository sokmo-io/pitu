//! Carry the identity and shared allowance of unchanged rules across reloads.

use std::borrow::Cow;
use std::collections::BTreeMap;

use super::Rule;
use crate::config::{Config, Site};

#[derive(Debug, Default)]
pub(crate) struct Rules {
    site: Option<Rule>,
    paths: Vec<(usize, Rule)>,
}

impl Rules {
    pub(crate) fn index(config: &Config, last: Option<(&Config, &[Self])>) -> Vec<Self> {
        let mut previous = BTreeMap::new();
        if let Some((old, rules)) = last {
            for (site, rules) in old.sites.iter().zip(rules) {
                previous.insert(site.id(), (site, rules));
            }
        }
        config
            .sites
            .iter()
            .map(|site| {
                let before = previous.get(&site.id()).copied();
                let whole = site.rate.map(|rate| {
                    before
                        .and_then(|(_, rules)| rules.site.as_ref())
                        .filter(|rule| rule.rate() == rate)
                        .cloned()
                        .unwrap_or_else(|| Rule::new(rate))
                });
                let mut kept = BTreeMap::new();
                if let Some((old, rules)) = before {
                    for (i, rule) in &rules.paths {
                        if let Some(key) = old.paths[*i].rate() {
                            kept.insert(key, rule);
                        }
                    }
                }
                let paths = site
                    .paths
                    .iter()
                    .enumerate()
                    .filter_map(|(i, path)| {
                        let key = path.rate()?;
                        let rule = kept
                            .get(&key)
                            .copied()
                            .cloned()
                            .unwrap_or_else(|| Rule::new(key.2));
                        Some((i, rule))
                    })
                    .collect();
                Self { site: whole, paths }
            })
            .collect()
    }

    // Look up the selector only on a warning, in the revision that matched.
    pub(crate) fn selector<'a>(&self, site: &'a Site, rule: &Rule) -> Option<(&'a str, &'a str)> {
        let (i, _) = self
            .paths
            .iter()
            .find(|(_, path)| path.0.number == rule.0.number)?;
        let (kind, path, _) = site.paths[*i].rate()?;
        Some((kind, path))
    }

    pub(crate) fn admit(
        &self,
        site: &Site,
        readings: &[Cow<'_, [u8]>],
        check: impl FnOnce(&[&Rule]) -> Result<(), u64>,
    ) -> Result<(), u64> {
        if self.paths.is_empty() {
            return match self.site.as_ref() {
                None => Ok(()),
                Some(rule) => check(&[rule]),
            };
        }
        // Match before taking the lock shared by cores.
        let paths = self
            .paths
            .iter()
            .filter_map(|(i, rule)| site.paths[*i].matches_any(readings).then_some(rule));
        let rules: Vec<_> = self.site.as_ref().into_iter().chain(paths).collect();
        check(&rules)
    }
}
