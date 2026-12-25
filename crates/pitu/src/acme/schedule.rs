//! When to ask for a certificate, as decisions without a clock or a network.
//!
//! All times are seconds, since 1970 where they name a moment. A random share
//! comes from outside too. It is between 0 and [`u16::MAX`].

pub(super) const MINUTE: u64 = 60;
pub(super) const HOUR: u64 = 60 * MINUTE;
pub(super) const DAY: u64 = 24 * HOUR;

/// The first pause after a failure.
const FIRST_PAUSE: u64 = 10 * MINUTE;
/// The longest pause. Four failures a day for a name stay far from the point
/// where an issuer stops answering for it.
const LONGEST_PAUSE: u64 = 6 * HOUR;
/// How often to try names again that the issuer refused, while the certificate
/// covers all others.
const REFUSED_PAUSE: u64 = DAY;
/// No attempt is ever put off for longer than this.
pub(super) const LONGEST: u64 = REFUSED_PAUSE + REFUSED_PAUSE / 4;
/// Failures in a row that need a person.
const MANY: u32 = 3;

/// When a certificate is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Life {
    pub from: u64,
    pub until: u64,
}

impl Life {
    fn length(self) -> u64 {
        self.until.saturating_sub(self.from)
    }
}

/// A point between two others.
fn between(start: u64, end: u64, share: u16) -> u64 {
    let part = u128::from(end.saturating_sub(start)) * u128::from(share) / u128::from(u16::MAX);
    start.saturating_add(u64::try_from(part).unwrap_or(u64::MAX))
}

/// When to renew. The issuer can suggest a window. Without one, it is when a
/// third of the lifetime is left, or a little earlier.
pub(super) fn renew_at(life: Life, window: Option<(u64, u64)>, share: u16) -> u64 {
    let length = life.length();
    let third = life.until.saturating_sub(length / 3);
    let own = between(third.saturating_sub(length / 24), third, share);
    match window {
        // Whatever the issuer says, leave time for failures.
        Some((start, end)) if start < end => {
            between(start, end, share).min(life.until.saturating_sub(length / 6))
        }
        _ => own,
    }
}

/// The pause after a number of failures in a row. It doubles, and a random part
/// keeps sites from asking together.
pub(super) fn pause(failures: u32, share: u16) -> u64 {
    let doubled = FIRST_PAUSE << failures.saturating_sub(1).min(10);
    let pause = doubled.min(LONGEST_PAUSE);
    between(pause, pause + pause / 4, share)
}

/// The pause before Pitu asks again for names that were refused. `left` is how long an
/// earlier certificate still serves one of them, if there is one. A short disturbance must
/// not last until that ends, so the pauses become shorter towards it.
pub(super) fn refused_pause(left: Option<u64>, share: u16) -> u64 {
    let sooner = left.map_or(u64::MAX, |left| (left / 4).max(HOUR));
    let pause = REFUSED_PAUSE.min(sooner);
    between(pause, pause + pause / 4, share)
}

/// The least time between two certificates for the same names. A wrong clock or
/// a strange answer must not use up what the issuer allows in a week.
pub(super) fn least_age(life: Life) -> u64 {
    (life.length() / 6).min(6 * HOUR)
}

/// What the schedule needs to know about a site.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Situation {
    /// The time to renew the certificate and the time it was issued, if there
    /// is one from this issuer that covers all names, except refused ones.
    pub covered: Option<Covered>,
    /// When to ask again for names that were refused, if there are some.
    pub refused: Option<u64>,
    /// Not before this time, after a failure.
    pub not_before: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Covered {
    pub renew_at: u64,
    pub again_at: u64,
}

/// When to ask for a certificate.
pub(super) fn order_at(situation: Situation) -> u64 {
    let Some(covered) = situation.covered else {
        return situation.not_before;
    };
    // Whatever comes first. A refused name does not put off the renewal.
    let due = situation.refused.unwrap_or(u64::MAX).min(covered.renew_at);
    due.max(covered.again_at).max(situation.not_before)
}

/// Whether a person should look at a site, while there is still time.
pub(super) fn needs_help(failures: u32, life: Option<Life>, now: u64) -> bool {
    let short = |life: Life| {
        let left = life.until.saturating_sub(now);
        left < (life.length() / 4).min(21 * DAY)
    };
    failures >= MANY || failures > 0 && life.is_some_and(short)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Life = Life {
        from: 1000 * DAY,
        until: 1006 * DAY,
    };
    const LONG: Life = Life {
        from: 1000 * DAY,
        until: 1090 * DAY,
    };

    #[test]
    fn renews_with_a_third_left_or_a_little_earlier() {
        assert_eq!(renew_at(SHORT, None, u16::MAX), 1004 * DAY);
        assert_eq!(renew_at(SHORT, None, 0), 1004 * DAY - 6 * HOUR);
        assert_eq!(renew_at(LONG, None, u16::MAX), 1060 * DAY);
        let nothing = Life { from: 5, until: 5 };
        assert_eq!(renew_at(nothing, None, 7), 5);
    }

    #[test]
    fn a_window_from_the_issuer_wins_while_time_is_left() {
        for (window, share, expected) in [
            ((1002 * DAY, 1003 * DAY), 0, 1002 * DAY),
            ((1002 * DAY, 1003 * DAY), u16::MAX, 1003 * DAY),
            // The issuer revokes the certificate: renew at once.
            ((1, 2), u16::MAX, 2),
            // Too late, or never.
            ((1006 * DAY, 1007 * DAY), 0, 1005 * DAY),
            ((u64::MAX - 1, u64::MAX), u16::MAX, 1005 * DAY),
            // An empty window or one from back to front is no answer.
            ((1002 * DAY, 1002 * DAY), u16::MAX, 1004 * DAY),
            ((1003 * DAY, 1002 * DAY), u16::MAX, 1004 * DAY),
        ] {
            assert_eq!(renew_at(SHORT, Some(window), share), expected, "{window:?}");
        }
    }

    #[test]
    fn pauses_grow_and_stay_apart() {
        for (failures, least) in [
            (0, 10 * MINUTE),
            (1, 10 * MINUTE),
            (2, 20 * MINUTE),
            (3, 40 * MINUTE),
            (6, 320 * MINUTE),
            (7, 6 * HOUR),
            (u32::MAX, 6 * HOUR),
        ] {
            assert_eq!(pause(failures, 0), least, "{failures}");
            assert_eq!(pause(failures, u16::MAX), least + least / 4, "{failures}");
        }
        assert_eq!(refused_pause(None, 0), DAY);
    }

    #[test]
    fn asks_more_often_for_a_refused_name_whose_certificate_ends() {
        for (left, least) in [
            (u64::MAX, DAY),
            (30 * DAY, DAY),
            (4 * DAY, DAY),
            (2 * DAY, 12 * HOUR),
            (4 * HOUR, HOUR),
            (HOUR, HOUR),
            (0, HOUR),
        ] {
            assert_eq!(refused_pause(Some(left), 0), least, "{left}");
            assert_eq!(refused_pause(Some(left), u16::MAX), least + least / 4);
        }
        // With a third of the lifetime left, and never close to what an issuer allows.
        for (life, attempts) in [(SHORT, 6..16), (LONG, 30..50)] {
            for share in [0, u16::MAX] {
                let mut now = renew_at(life, None, share);
                let mut count = 0;
                while now < life.until {
                    count += 1;
                    now += refused_pause(Some(life.until - now), share);
                }
                assert!(attempts.contains(&count), "{life:?}: {count}");
            }
        }
    }

    #[test]
    fn many_attempts_fit_between_the_renewal_and_the_end() {
        let mut now = renew_at(SHORT, None, u16::MAX);
        let mut failures = 0;
        let mut warned = None;
        while now < SHORT.until {
            failures += 1;
            if warned.is_none() && needs_help(failures, Some(SHORT), now) {
                warned = Some(SHORT.until - now);
            }
            now += pause(failures, u16::MAX);
        }
        assert!(failures >= 10, "{failures}");
        assert!(warned.unwrap() > 46 * HOUR, "{warned:?}");
    }

    #[test]
    fn orders_when_something_is_missing_or_due() {
        let covered = Covered {
            renew_at: 500,
            again_at: 100,
        };
        let covered = Some(covered);
        for (situation, expected) in [
            (Situation::default(), 0),
            (
                Situation {
                    not_before: 50,
                    ..Situation::default()
                },
                50,
            ),
            (
                Situation {
                    covered,
                    ..Situation::default()
                },
                500,
            ),
            (
                Situation {
                    covered,
                    not_before: 700,
                    ..Situation::default()
                },
                700,
            ),
            (
                Situation {
                    covered,
                    refused: Some(0),
                    not_before: 300,
                },
                300,
            ),
            // The refused names alone.
            (
                Situation {
                    covered,
                    refused: Some(300),
                    not_before: 0,
                },
                300,
            ),
            // The renewal comes before them.
            (
                Situation {
                    covered,
                    refused: Some(900),
                    not_before: 0,
                },
                500,
            ),
            (
                Situation {
                    covered,
                    refused: Some(900),
                    not_before: 700,
                },
                700,
            ),
            (
                Situation {
                    covered,
                    refused: Some(0),
                    not_before: 0,
                },
                100,
            ),
        ] {
            assert_eq!(order_at(situation), expected, "{situation:?}");
        }
        assert_eq!(least_age(SHORT), 6 * HOUR);
        assert_eq!(least_age(Life { from: 0, until: 6 }), 1);
    }

    #[test]
    fn asks_for_help_while_there_is_time() {
        for (failures, life, now, expected) in [
            (0, Some(SHORT), SHORT.until, false),
            (1, None, 0, false),
            (3, None, 0, true),
            (1, Some(SHORT), 1004 * DAY, false),
            (3, Some(SHORT), 1004 * DAY, true),
            (1, Some(SHORT), 1005 * DAY, true),
            (1, Some(LONG), 1068 * DAY, false),
            (1, Some(LONG), 1070 * DAY, true),
        ] {
            assert_eq!(
                needs_help(failures, life, now),
                expected,
                "{failures} {now}"
            );
        }
    }
}
