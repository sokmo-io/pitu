//! Site rates are public numbers. Path selectors stay private.

use super::{Setting, Site, SiteSetting};
use pitu::config::PathRule;

pub(super) fn compare(old: Option<&Site>, new: Option<&Site>, settings: &mut Vec<SiteSetting<'_>>) {
    let from = old.and_then(|site| site.rate);
    let to = new.and_then(|site| site.rate);
    for (field, before, after) in [
        (
            "rate.requests",
            from.map(|r| r.requests),
            to.map(|r| r.requests),
        ),
        (
            "rate.per_seconds",
            from.map(|r| r.per_seconds),
            to.map(|r| r.per_seconds),
        ),
        ("rate.burst", from.map(|r| r.burst), to.map(|r| r.burst)),
    ] {
        if before != after {
            settings.push(SiteSetting::Number(Setting {
                field,
                before,
                after,
            }));
        }
    }
    let from = old
        .into_iter()
        .flat_map(|s| &s.paths)
        .filter_map(PathRule::rate);
    let to = new
        .into_iter()
        .flat_map(|s| &s.paths)
        .filter_map(PathRule::rate);
    if !from.clone().eq(to.clone()) {
        settings.push(SiteSetting::Private(Setting {
            field: "paths.rate",
            before: old.map(|_| from.count() != 0),
            after: new.map(|_| to.count() != 0),
        }));
    }
}
