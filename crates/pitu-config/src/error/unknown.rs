//! Use the same field names as the editor schema, including optional settings.

use crate::names::names;
use crate::rules::{Entry, PathLimits};
use crate::spelling::nearest;
use crate::{
    Access, Acme, Config, Limits, Maintenance, Php, Rate, Response, Server, Site, TrustedProxies,
};

type Keys = &'static [&'static str];

// [networks] takes names chosen by the operator, not a fixed set of keys.
fn tables() -> Vec<(&'static str, Keys)> {
    vec![
        ("", names::<Config>()),
        ("[server]", names::<Server>()),
        ("[acme]", names::<Acme>()),
        ("[[sites]]", names::<Site>()),
        ("[sites.php]", names::<Php>()),
        ("[sites.trusted_proxies]", names::<TrustedProxies>()),
        ("[sites.limits]", names::<Limits>()),
        ("[sites.access]", names::<Access>()),
        ("[sites.rate]", names::<Rate>()),
        ("[sites.response]", names::<Response>()),
        ("[sites.maintenance]", names::<Maintenance>()),
        ("[[sites.paths]]", names::<Entry>()),
        ("[sites.paths.limits]", names::<PathLimits>()),
        ("[sites.paths.access]", names::<Access>()),
        ("[sites.paths.rate]", names::<Rate>()),
    ]
}

/// What to do about an unknown key.
pub(super) struct Unknown {
    pub message: String,
    /// The key looks like a setting. Another one can be a path or an address that stands
    /// in the wrong place, so a report for a program leaves it out.
    pub is_plain: bool,
}

pub(super) fn explain(message: &str) -> Option<Unknown> {
    const PREFIX: &str = "unknown field `";
    let rest = message.strip_prefix(PREFIX)?;
    // A quoted key can itself contain backticks and "expected". Match the
    // entire suffix Serde writes for a known table, from the right.
    let tables = tables();
    let (key, allowed) = tables.iter().find_map(|&(_, fields)| {
        let template: toml::de::Error = serde::de::Error::unknown_field("", fields);
        let suffix = template.message().strip_prefix(PREFIX)?;
        Some((rest.strip_suffix(suffix)?, fields))
    })?;
    let is_letter = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let is_plain = !key.is_empty() && key.bytes().all(is_letter);
    Some(Unknown {
        message: advice(key, allowed, &tables),
        is_plain,
    })
}

fn advice(key: &str, allowed: Keys, tables: &[(&'static str, Keys)]) -> String {
    let places: Vec<_> = tables
        .iter()
        .filter_map(|&(place, fields)| fields.contains(&key).then_some(place))
        .collect();
    let shown = escaped(key);
    if !places.is_empty() {
        if places == [""] {
            // It can stand at the top already, as in [server.acme].
            let header = tables.iter().map(|&(place, _)| place);
            let mut header = header.filter(|place| place.trim_matches(['[', ']']) == key);
            let header = header.next().unwrap_or("[networks]");
            return format!("`{shown}` is no setting here. Write it as `{header}`.");
        }
        let places = places.join("` or `");
        return format!("`{shown}` is no setting here. It belongs directly below `{places}`.");
    }
    if let Some(right) = nearest(key, allowed) {
        return format!("`{shown}` is no setting. Did you mean `{right}`?");
    }
    let original: toml::de::Error = serde::de::Error::unknown_field(&shown, allowed);
    original.message().to_owned()
}

fn escaped(key: &str) -> String {
    let mut shown = String::new();
    for ch in key.chars() {
        if shown.len() >= 64 {
            shown.push_str("...");
            break;
        }
        if ch == '`' {
            shown.push_str("\\`");
        } else {
            shown.extend(ch.escape_default());
        }
    }
    shown
}
