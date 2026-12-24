//! The file that tells the Sokmo agent how the certificates are.

use serde::Serialize;

use super::Current;
use super::schedule::needs_help;
use super::store::State;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Health {
    /// The first certificate is on its way.
    Waiting,
    /// There is nothing to do.
    Valid,
    /// Something failed. Pitu tries again, and there is time.
    Retrying,
    /// A person should look at it.
    Failing,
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
        let names = current.map_or_else(Vec::new, |current| current.names.clone());
        let missing = wanted.iter().filter(|name| !names.contains(name));
        let missing: Vec<_> = missing.cloned().collect();
        let life = current.map(|current| current.life);
        let expired = life.is_some_and(|life| life.until <= now);
        let health = if expired || needs_help(state.failures, life, now) {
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
            expires_at: life.map(|life| life.until),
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
