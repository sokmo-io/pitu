//! The file that tells the Sokmo agent how the certificates are.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Current;
use super::client::clean;
use super::schedule::needs_help;
use super::store::{STATUS, State};

/// The version of the format. It changes when a reader would misunderstand.
const VERSION: u32 = 1;

/// The content of `status.json`. All times are seconds since 1970.
#[derive(Debug, Serialize)]
pub(super) struct File<'a> {
    version: u32,
    /// The time of the last change.
    updated_at: u64,
    sites: &'a [Status],
}

impl<'a> File<'a> {
    pub(super) fn new(sites: &'a [Status], now: u64) -> Self {
        Self {
            version: VERSION,
            updated_at: now,
            sites,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Health {
    /// The first certificate is on its way.
    Waiting,
    /// There is nothing to do.
    Valid,
    /// Something failed. Pitu tries again, and there is time.
    Retrying,
    /// A person should look at it.
    Failing,
}

/// Only the fields that the certificate files cannot tell us.
#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    sites: Vec<Entry>,
}

// One broken entry need not cost the other sites their last error.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Site {
        id: String,
        state: Health,
        names: Vec<String>,
        missing: Vec<String>,
        error: Option<String>,
    },
    Broken {
        id: String,
    },
    Other(serde::de::IgnoredAny),
}

type Last = Result<(Vec<String>, Health, Option<String>), &'static str>;

pub(crate) struct Saved(Result<HashMap<String, Last>, &'static str>);

impl Saved {
    pub(crate) fn read(storage: &Path) -> Self {
        // Like the configuration, one file holds all sites.
        let bytes =
            pitu_config::read_file(&storage.join(STATUS)).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => "no status file",
                _ => "cannot read status file",
            });
        Self(bytes.and_then(|(_, bytes)| Self::parse(&bytes)))
    }

    fn parse(bytes: &[u8]) -> Result<HashMap<String, Last>, &'static str> {
        let file: Snapshot = serde_json::from_slice(bytes).map_err(|_| "invalid status file")?;
        if file.version != VERSION {
            return Err("unknown status version");
        }
        let mut sites = HashMap::new();
        for entry in file.sites {
            let (id, last) = match entry {
                Entry::Site {
                    id,
                    state,
                    mut names,
                    missing,
                    error,
                } => {
                    names.extend(missing);
                    names.sort_unstable();
                    (id, Ok((names, state, error.as_deref().map(clean))))
                }
                Entry::Broken { id } => (id, Err("invalid status")),
                Entry::Other(_) => continue,
            };
            sites
                .entry(id)
                .and_modify(|old| *old = Err("duplicate status"))
                .or_insert(last);
        }
        Ok(sites)
    }

    pub(crate) fn for_site(
        &self,
        id: &str,
        wanted: &[String],
        fallback: Health,
    ) -> Result<(Health, Option<&str>), &'static str> {
        let sites = self.0.as_ref().map_err(|why| *why)?;
        let last = sites.get(id).ok_or("no status for site")?;
        let (names, state, error) = last.as_ref().map_err(|why| *why)?;
        if names != wanted {
            return Ok((fallback, None));
        }
        Ok((*state, error.as_deref()))
    }
}

/// How one site is.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Status {
    id: String,
    state: Health,
    /// Names with a certificate.
    names: Vec<String>,
    /// Names without one.
    missing: Vec<String>,
    /// When the first of its certificates ends.
    expires_at: Option<u64>,
    renew_at: Option<u64>,
    /// Failures in a row.
    failures: u32,
    error: Option<String>,
    next_attempt_at: Option<u64>,
}

impl Status {
    pub(super) fn of(
        id: &str,
        wanted: &[String],
        current: Option<&Current>,
        state: &State,
        next: u64,
        now: u64,
    ) -> Self {
        let has_one = |name: &String| {
            current.is_some_and(|current| {
                current.names.contains(name) || current.earlier.contains(name)
            })
        };
        let (names, missing): (Vec<_>, Vec<_>) = wanted.iter().cloned().partition(has_one);
        let life = current.map(|current| current.life);
        let expired = life.is_some_and(|life| life.until <= now);
        let lives = current.map_or(&[][..], |current| &current.lives);
        let help = |life| needs_help(state.failures, life, now);
        // A name without a certificate is worse than one whose certificate ends soon.
        let lost = state.failures > 0 && current.is_some() && !missing.is_empty();
        let health = if expired || lost || help(None) || lives.iter().any(|life| help(Some(*life)))
        {
            Health::Failing
        } else if state.error.is_some() {
            Health::Retrying
        } else if life.is_none() || !missing.is_empty() {
            Health::Waiting
        } else {
            Health::Valid
        };
        Self {
            id: id.to_owned(),
            state: health,
            missing,
            expires_at: lives.iter().map(|life| life.until).min(),
            renew_at: current
                .and(state.renewal.as_ref())
                .map(|renewal| renewal.at),
            failures: state.failures,
            next_attempt_at: state.error.as_ref().map(|_| next),
            error: state.error.clone(),
            names,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::schedule::{DAY, Life};
    use super::*;

    #[test]
    fn a_problem_is_visible_while_there_is_time() {
        let wanted = ["a.example.com".to_owned(), "b.example.com".to_owned()];
        let current = |count| Current {
            life: Life {
                from: 0,
                until: 6 * DAY,
            },
            renewal_id: None,
            names: wanted[..count].to_vec(),
            earlier: Vec::new(),
            lives: vec![Life {
                from: 0,
                until: 6 * DAY,
            }],
        };
        let failed = |failures| State {
            failures,
            error: Some("why".into()),
            ..State::default()
        };
        for (current, state, now, expected) in [
            (None, State::default(), 0, Health::Waiting),
            (None, failed(1), 0, Health::Retrying),
            (None, failed(3), 0, Health::Failing),
            (Some(current(2)), State::default(), 0, Health::Valid),
            (Some(current(1)), State::default(), 0, Health::Waiting),
            (Some(current(1)), failed(0), 0, Health::Retrying),
            (Some(current(2)), failed(1), 4 * DAY, Health::Retrying),
            (Some(current(2)), failed(3), 4 * DAY, Health::Failing),
            (Some(current(2)), failed(1), 5 * DAY, Health::Failing),
            (Some(current(2)), State::default(), 6 * DAY, Health::Failing),
        ] {
            let status = Status::of("shop", &wanted, current.as_ref(), &state, 0, now);
            assert_eq!(status.state, expected, "{current:?} {state:?} {now}");
        }
    }

    #[test]
    fn an_earlier_certificate_that_ends_soon_is_a_problem_too() {
        let wanted = ["a.example.com".to_owned(), "b.example.com".to_owned()];
        let life = |until| Life {
            from: 0,
            until: until * DAY,
        };
        let current = Current {
            life: life(90),
            renewal_id: None,
            names: wanted[..1].to_vec(),
            earlier: wanted[1..].to_vec(),
            lives: vec![life(90), life(80)],
        };
        for (failures, day, expected) in [
            (1, 50, Health::Retrying),
            (1, 61, Health::Failing),
            (0, 61, Health::Retrying),
        ] {
            let state = State {
                failures,
                error: Some("why".into()),
                ..State::default()
            };
            let status = Status::of("shop", &wanted, Some(&current), &state, 0, day * DAY);
            assert_eq!(status.state, expected, "{failures} {day}");
            assert_eq!(status.expires_at, Some(80 * DAY));
        }
        // When it has ended, its name has no HTTPS. That is no better.
        let current = Current {
            earlier: Vec::new(),
            lives: vec![life(90)],
            ..current
        };
        for (failures, expected) in [(0, Health::Retrying), (1, Health::Failing)] {
            let state = State {
                failures,
                error: Some("why".into()),
                ..State::default()
            };
            let status = Status::of("shop", &wanted, Some(&current), &state, 0, 50 * DAY);
            assert_eq!(status.state, expected, "{failures}");
        }
    }

    #[test]
    fn the_format_is_fixed() {
        let status = Status::of(
            "shop",
            &["a.example.com".into()],
            None,
            &State::default(),
            0,
            0,
        );
        let text = serde_json::to_string(&File::new(&[status], 7)).unwrap();
        assert_eq!(
            text,
            r#"{"version":1,"updated_at":7,"sites":[{"id":"shop","state":"waiting","names":[],"missing":["a.example.com"],"expires_at":null,"renew_at":null,"failures":0,"error":null,"next_attempt_at":null}]}"#
        );
    }
}
