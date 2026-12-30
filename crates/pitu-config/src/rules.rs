//! Blocks, access rules and limits protect every reading. Only the normal form selects a port.

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::limits::{optional_number, out_of_range, port};
use crate::{Access, Config, Field, Limits, Rate, Site, paths};

/// One path and what to do when it matches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "Entry", into = "Entry")]
pub struct PathRule {
    selector: Selector,
    action: Action,
    access: Option<Access>,
    rate: Option<Rate>,
    public: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Selector {
    Prefix(String),
    Exact(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Block,
    Forward {
        port: Option<u16>,
        limits: PathLimits,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// This path and everything below it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Only this path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact: Option<String>,
    /// Set to true to answer with 404.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<bool>,
    /// Additional client address rules for this path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
    /// Additional request rate for each client of this path.
    #[serde(
        default,
        deserialize_with = "crate::rate::table",
        skip_serializing_if = "Option::is_none"
    )]
    pub rate: Option<Rate>,
    /// Set to true to lift access rules and maintenance for one exact path as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    /// TCP port of the application on 127.0.0.1.
    #[serde(
        default,
        deserialize_with = "port",
        skip_serializing_if = "Option::is_none"
    )]
    pub port: Option<u16>,
    /// Override only the limits given here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<PathLimits>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathLimits {
    /// Size of a request body.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub body_mib: Option<u32>,
    /// Time to connect to the application.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub connect_seconds: Option<u32>,
    /// Time to wait for the response headers after the request was sent.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub response_seconds: Option<u32>,
    /// Time without a byte in any direction while a body is open.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub stream_idle_seconds: Option<u32>,
    /// Time to wait for an application that refuses connections.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub restart_wait_seconds: Option<u32>,
}

impl TryFrom<Entry> for PathRule {
    type Error = &'static str;

    fn try_from(entry: Entry) -> Result<Self, Self::Error> {
        let selector = match (entry.prefix, entry.exact) {
            (Some(path), None) => Selector::Prefix(path),
            (None, Some(path)) => Selector::Exact(path),
            _ => return Err("in [[sites.paths]], give exactly one of prefix or exact."),
        };
        let alone = entry.access.is_none() && entry.public.is_none() && entry.rate.is_none();
        let action = match (entry.block, entry.port, entry.limits) {
            (Some(false), ..) => return Err("in [[sites.paths]], write block = true."),
            (Some(true), None, None) if alone => Action::Block,
            (Some(true), ..) => {
                return Err(
                    "write block = true on its own, without port, limits, access, rate or public.",
                );
            }
            (None, None, None) if alone => {
                return Err(
                    "in [[sites.paths]], give port, limits, access, rate, public = true or block = true.",
                );
            }
            (None, _, Some(limits)) if limits == PathLimits::default() => {
                return Err("give at least one path limit or remove the empty limits table.");
            }
            (None, port, limits) => Action::Forward {
                port,
                limits: limits.unwrap_or_default(),
            },
        };
        Ok(Self {
            selector,
            action,
            access: entry.access,
            rate: entry.rate,
            public: entry.public,
        })
    }
}

impl From<PathRule> for Entry {
    fn from(rule: PathRule) -> Self {
        let (prefix, exact) = match rule.selector {
            Selector::Prefix(path) => (Some(path), None),
            Selector::Exact(path) => (None, Some(path)),
        };
        let (block, port, limits) = match rule.action {
            Action::Block => (Some(true), None, None),
            Action::Forward { port, limits } => (
                None,
                port,
                Some(limits).filter(|l| *l != PathLimits::default()),
            ),
        };
        Self {
            prefix,
            exact,
            block,
            access: rule.access,
            rate: rule.rate,
            public: rule.public,
            port,
            limits,
        }
    }
}

impl Selector {
    fn field(&self) -> (&'static str, &str) {
        match self {
            Self::Prefix(path) => ("prefix", path),
            Self::Exact(path) => ("exact", path),
        }
    }

    fn matches(&self, path: &[u8]) -> bool {
        match self {
            Self::Exact(exact) => path == exact.as_bytes(),
            Self::Prefix(prefix) => path
                .strip_prefix(prefix.as_bytes())
                .is_some_and(|rest| prefix == "/" || rest.is_empty() || rest.starts_with(b"/")),
        }
    }
}

impl PathRule {
    /// The configured prefix or exact path.
    pub fn path(&self) -> &str {
        self.selector.field().1
    }

    /// Whether this is an exact exception to the site's access rules.
    pub fn is_public(&self) -> bool {
        self.public == Some(true) && matches!(self.selector, Selector::Exact(_))
    }

    /// The selector and rule, for comparing access across revisions.
    pub fn access(&self) -> Option<(&str, &str, &Access)> {
        let (kind, path) = self.selector.field();
        Some((kind, path, self.access.as_ref()?))
    }

    /// The selector and rate, for comparing rules across revisions.
    pub fn rate(&self) -> Option<(&str, &str, Rate)> {
        let (kind, path) = self.selector.field();
        Some((kind, path, self.rate?))
    }

    /// Test a rule once, even if several readings match it.
    pub fn matches_any(&self, readings: &[Cow<'_, [u8]>]) -> bool {
        readings.iter().any(|path| self.selector.matches(path))
    }

    /// The application port explicitly set by this rule.
    pub fn port(&self) -> Option<u16> {
        match self.action {
            Action::Block => None,
            Action::Forward { port, .. } => port,
        }
    }

    /// Whether this rule blocks a path in normal form.
    pub fn blocks(&self, path: &[u8]) -> bool {
        self.action == Action::Block && self.selector.matches(path)
    }
}

/// Keep the longest match that sets a value. An exact match already has the full
/// length of the request path, and the checker rules out ties.
#[derive(Default)]
struct Closest<T> {
    length: usize,
    value: Option<T>,
}

impl<T> Closest<T> {
    fn consider(&mut self, length: usize, value: Option<T>) {
        if length > self.length && value.is_some() {
            self.length = length;
            self.value = value;
        }
    }
}

#[derive(Default)]
struct Matches {
    port: Closest<u16>,
    body_mib: Closest<u32>,
    connect_seconds: Closest<u32>,
    response_seconds: Closest<u32>,
    stream_idle_seconds: Closest<u32>,
    restart_wait_seconds: Closest<u32>,
}

impl Matches {
    fn add(&mut self, length: usize, port: Option<u16>, limits: &PathLimits) {
        self.port.consider(length, port);
        self.body_mib.consider(length, limits.body_mib);
        self.connect_seconds
            .consider(length, limits.connect_seconds);
        self.response_seconds
            .consider(length, limits.response_seconds);
        self.stream_idle_seconds
            .consider(length, limits.stream_idle_seconds);
        self.restart_wait_seconds
            .consider(length, limits.restart_wait_seconds);
    }

    fn limits(&self, base: &Limits) -> Limits {
        Limits {
            body_mib: self.body_mib.value.unwrap_or(base.body_mib),
            connect_seconds: self.connect_seconds.value.unwrap_or(base.connect_seconds),
            response_seconds: self.response_seconds.value.unwrap_or(base.response_seconds),
            stream_idle_seconds: self
                .stream_idle_seconds
                .value
                .unwrap_or(base.stream_idle_seconds),
            restart_wait_seconds: self
                .restart_wait_seconds
                .value
                .unwrap_or(base.restart_wait_seconds),
        }
    }
}

fn resolve(
    readings: &[Cow<'_, [u8]>],
    mut lookup: impl FnMut(&[u8]) -> (Option<u16>, Limits),
) -> Option<(Option<u16>, Limits)> {
    let (normal, others) = readings.split_first()?;
    let (port, mut limits) = lookup(normal);
    for path in others {
        let (_, other) = lookup(path);
        limits = Limits {
            body_mib: limits.body_mib.min(other.body_mib),
            connect_seconds: limits.connect_seconds.min(other.connect_seconds),
            response_seconds: limits.response_seconds.min(other.response_seconds),
            stream_idle_seconds: limits.stream_idle_seconds.min(other.stream_idle_seconds),
            restart_wait_seconds: limits.restart_wait_seconds.min(other.restart_wait_seconds),
        };
    }
    Some((port, limits))
}

impl Site {
    /// Put address lists in a stable order when comparing two revisions.
    pub fn sort_access(&mut self) {
        let paths = self
            .paths
            .iter_mut()
            .filter_map(|rule| rule.access.as_mut());
        for rule in self.access.iter_mut().chain(paths) {
            for list in [&mut rule.allow, &mut rule.deny].into_iter().flatten() {
                list.sort_unstable();
            }
        }
    }

    /// Every application port that this site can use, including path overrides.
    pub fn ports(&self) -> impl Iterator<Item = u16> + '_ {
        self.port_fields().map(|(_, port)| port)
    }

    pub(super) fn port_fields(&self) -> impl Iterator<Item = (Field, u16)> + '_ {
        let paths = self
            .paths
            .iter()
            .enumerate()
            .filter_map(|(i, rule)| rule.port().map(|port| (Field::Path(i, "port"), port)));
        self.port
            .map(|port| (Field::Port, port))
            .into_iter()
            .chain(paths)
    }

    /// Whether every request that matches this forwarding rule is blocked.
    pub(super) fn never_uses(&self, rule: &PathRule) -> bool {
        let path = rule.path().as_bytes();
        let prefix = matches!(rule.selector, Selector::Prefix(_));
        // The file cannot repeat a path, so a block on this one is a prefix above it and covers its children.
        // Other readings of the path do not count: a request can match the rule without having them.
        self.paths.iter().any(|other| other.blocks(path)) || self.sensitive_reading(path, prefix)
    }

    /// Whether a rule blocks one of these [readings](paths::readings) of a path.
    pub fn blocks(&self, readings: &[Cow<'_, [u8]>]) -> bool {
        self.paths
            .iter()
            .any(|rule| readings.iter().any(|path| rule.blocks(path)))
    }

    /// Only an exact, unambiguous spelling can lift access rules and maintenance.
    pub fn is_public_path(&self, raw: &[u8], readings: &[Cow<'_, [u8]>]) -> bool {
        !readings.is_empty()
            && self.paths.iter().any(|rule| {
                rule.is_public()
                    && rule.selector.matches(raw)
                    && readings.iter().all(|path| path.as_ref() == raw)
            })
    }

    /// A restriction applies on any reading. An exception needs the original
    /// spelling too, and cannot lift a restriction on another reading.
    pub fn permits(
        &self,
        config: &Config,
        address: IpAddr,
        raw: &[u8],
        readings: &[Cow<'_, [u8]>],
    ) -> bool {
        let passes = |access: &Access| access.permits(config, address);
        if self.is_public_path(raw, readings) {
            return true;
        }
        self.access.as_ref().is_none_or(passes)
            && self.paths.iter().all(|rule| {
                rule.access.as_ref().is_none_or(|access| {
                    !readings.iter().any(|path| rule.selector.matches(path)) || passes(access)
                })
            })
    }

    /// Route by the normal form and keep the lowest resolved value of each limit.
    /// Returns None for an empty list of [readings](paths::readings).
    pub fn settings_for_readings(
        &self,
        readings: &[Cow<'_, [u8]>],
    ) -> Option<(Option<u16>, Limits)> {
        resolve(readings, |path| self.settings(path))
    }

    /// Application port and limits for a single reading in normal form.
    pub fn settings(&self, path: &[u8]) -> (Option<u16>, Limits) {
        let mut found = Matches::default();
        for rule in &self.paths {
            if let Action::Forward { port, limits } = &rule.action {
                if rule.selector.matches(path) {
                    found.add(rule.selector.field().1.len(), *port, limits);
                }
            }
        }
        (found.port.value.or(self.port), found.limits(&self.limits))
    }

    pub(super) fn check_paths(&self, config: &Config) -> Result<(), (Field, String)> {
        let mut seen = HashSet::new();
        for (index, rule) in self.paths.iter().enumerate() {
            let (key, path) = rule.selector.field();
            let field = Field::Path(index, key);
            paths::check(path).map_err(|problem| (field, problem.into()))?;
            if !seen.insert(path) {
                return Err((
                    field,
                    "this site already has a rule for this path. Keep only one.".into(),
                ));
            }
            if let Some(public) = rule.public {
                let field = Field::Path(index, "public");
                if !public {
                    return Err((field, "write public = true or remove public.".into()));
                }
                if !rule.is_public() {
                    return Err((field, "public needs an exact path.".into()));
                }
                if rule.access.is_some() {
                    return Err((field, "choose either public or access on this path.".into()));
                }
            }
            if let Some(rate) = rule.rate {
                rate.check(Some(index))?;
            }
            if let Some(access) = &rule.access {
                access.check(config, Some(index))?;
            }
            if let Action::Forward { port, limits } = &rule.action {
                if *port == Some(0) {
                    return Err((
                        Field::Path(index, "port"),
                        "choose a port between 1 and 65535.".into(),
                    ));
                }
                let mut own = Matches::default();
                own.add(path.len(), *port, limits);
                if let Some((key, problem)) = out_of_range(&own.limits(&self.limits).numbers()) {
                    return Err((Field::PathLimit(index, key), problem));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_path_needs_one_lookup() {
        let readings = paths::readings(b"/login").unwrap();
        let mut lookups = 0;
        let result = resolve(&readings, |path| {
            lookups += 1;
            assert_eq!(path, b"/login");
            (Some(8001), Limits::default())
        });
        assert_eq!(lookups, 1);
        assert_eq!(result, Some((Some(8001), Limits::default())));
    }
}
