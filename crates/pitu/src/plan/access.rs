//! Compare rules without exposing paths, names or addresses in either plan.

use std::collections::BTreeSet;

use pitu::config::{Access, Config, PathRule, Site, Source};

use super::Setting;

pub(super) fn changed_lists<'a>(old: &'a Config, new: &Config) -> BTreeSet<&'a str> {
    old.networks
        .iter()
        .filter(|(name, ranges)| new.networks.get(*name) != Some(*ranges))
        .map(|(name, _)| name.as_str())
        .collect()
}

pub(super) fn compare(
    old: Option<&Site>,
    new: Option<&Site>,
    changed: &BTreeSet<&str>,
    mut private: impl FnMut(Option<Setting<bool>>),
) {
    let depends = |access: &Access| {
        access
            .allow
            .iter()
            .chain(&access.deny)
            .flatten()
            .filter_map(Source::name)
            .any(|name| changed.contains(name))
    };
    let before = old.and_then(|site| site.access.as_ref());
    let after = new.and_then(|site| site.access.as_ref());
    if before != after || before.is_some_and(depends) {
        private(Some(Setting {
            field: "access",
            before: before.is_some(),
            after: after.is_some(),
        }));
    }

    let before = old.into_iter().flat_map(|site| &site.paths);
    let after = new.into_iter().flat_map(|site| &site.paths);
    let from = before.clone().filter_map(PathRule::access);
    let to = after.clone().filter_map(PathRule::access);
    if !from.clone().eq(to.clone()) || from.clone().any(|(_, _, rule)| depends(rule)) {
        private(Some(Setting {
            field: "paths.access",
            before: from.count() != 0,
            after: to.count() != 0,
        }));
    }
    let from = before.filter(|rule| rule.is_public()).map(PathRule::path);
    let to = after.filter(|rule| rule.is_public()).map(PathRule::path);
    if !from.clone().eq(to.clone()) {
        private(Some(Setting {
            field: "paths.public",
            before: from.count() != 0,
            after: to.count() != 0,
        }));
    }
}
