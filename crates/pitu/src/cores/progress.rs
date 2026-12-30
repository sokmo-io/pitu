//! A core can stop serving visitors without ending its thread.

use std::future::pending;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::time::{MissedTickBehavior, interval, sleep};

use crate::dates;
use crate::failures::{Failures, timed};

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

pub(super) struct Beat {
    start: Instant,
    last: Arc<AtomicU64>,
    period: Duration,
}

impl Beat {
    pub(super) fn new(start: Instant, period: Duration) -> (Self, Weak<AtomicU64>) {
        let last = Arc::new(AtomicU64::new(millis(start.elapsed())));
        let reading = Arc::downgrade(&last);
        (
            Self {
                start,
                last,
                period,
            },
            reading,
        )
    }
}

/// Polled by the core itself, so a beat never queues behind the ready connections.
pub(super) async fn beat(beat: Option<Beat>) {
    let Some(beat) = beat else {
        return pending().await;
    };
    let mut ticks = interval(beat.period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        beat.last.store(millis(beat.start.elapsed()), Relaxed);
    }
}

pub(super) async fn watch(
    start: Instant,
    period: Duration,
    beats: Vec<Weak<AtomicU64>>,
    log: Arc<Failures>,
) {
    let mut samples: Vec<_> = beats
        .into_iter()
        .map(|beat| (beat, Sample::new(period)))
        .collect();
    let mut previous = start.elapsed();
    loop {
        sleep(period).await;
        let now = start.elapsed();
        let late = now.saturating_sub(previous) >= 2 * period;
        previous = now;
        let now = millis(now);
        for (core, (beat, sample)) in samples.iter_mut().enumerate() {
            let last = beat.upgrade().map(|beat| beat.load(Relaxed));
            match sample.check(last, now, late) {
                Some(Change::Stalled(duration)) => {
                    let time = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default();
                    let since = dates::utc(time.saturating_sub(duration).as_secs());
                    log.say(timed(format_args!(
                        "Core {core} has made no progress since {since}."
                    )));
                }
                Some(Change::Resumed(duration)) => {
                    let seconds = duration.as_secs();
                    log.say(timed(format_args!(
                        "Core {core} resumed after {seconds} seconds."
                    )));
                }
                None => {}
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Change {
    Stalled(Duration),
    Resumed(Duration),
}

struct Sample {
    limit: Duration,
    warned: Option<u64>,
    skipped: bool,
}

impl Sample {
    fn new(period: Duration) -> Self {
        Self {
            limit: 5 * period,
            warned: None,
            skipped: false,
        }
    }

    fn check(&mut self, last: Option<u64>, now: u64, late: bool) -> Option<Change> {
        // A core that ended or began draining no longer holds its beat.
        let last = last?;
        // After a pause give every core a turn, then look even if late again.
        self.skipped = late && !self.skipped;
        if self.skipped {
            return None;
        }
        let age = Duration::from_millis(now.saturating_sub(last));
        match self.warned {
            None if age >= self.limit => {
                self.warned = Some(last);
                Some(Change::Stalled(age))
            }
            Some(since) if last > since => {
                self.warned = None;
                Some(Change::Resumed(Duration::from_millis(last - since)))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::{Resumed, Stalled};

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn one_line_per_change_and_the_length_between_beats() {
        let mut core = Sample::new(SECOND);
        assert_eq!(core.check(Some(1_250), 6_249, false), None);
        assert_eq!(
            core.check(Some(1_250), 6_250, false),
            Some(Stalled(Duration::from_secs(5)))
        );
        assert_eq!(core.check(Some(1_250), 7_250, false), None);
        assert_eq!(
            core.check(Some(8_123), 9_000, false),
            Some(Resumed(Duration::from_millis(6_873)))
        );
        assert_eq!(core.check(Some(9_123), 10_000, false), None);
        assert_eq!(
            core.check(Some(9_123), 14_500, false),
            Some(Stalled(Duration::from_millis(5_377)))
        );
    }

    #[test]
    fn two_cores_can_stall_together_and_resume_separately() {
        let mut cores = [Sample::new(SECOND), Sample::new(SECOND)];
        for core in &mut cores {
            assert_eq!(core.check(Some(0), 5_000, false), Some(Stalled(5 * SECOND)));
        }
        assert_eq!(cores[0].check(Some(0), 6_000, false), None);
        assert_eq!(
            cores[1].check(Some(6_000), 6_000, false),
            Some(Resumed(6 * SECOND))
        );
        assert_eq!(
            cores[0].check(Some(7_000), 7_000, false),
            Some(Resumed(7 * SECOND))
        );
        assert_eq!(cores[1].check(Some(7_000), 7_000, false), None);
    }

    #[test]
    fn a_pause_gives_each_core_one_turn_to_beat() {
        let mut cores = [Sample::new(SECOND), Sample::new(SECOND)];
        for core in &mut cores {
            assert_eq!(core.check(Some(0), 4_000, false), None);
            assert_eq!(core.check(Some(0), 64_000, true), None);
        }
        assert_eq!(cores[0].check(Some(64_100), 65_000, false), None);
        assert_eq!(
            cores[1].check(Some(0), 65_000, false),
            Some(Stalled(Duration::from_secs(65)))
        );
        assert_eq!(cores[1].check(Some(0), 125_000, true), None);
        assert_eq!(
            cores[1].check(Some(125_500), 126_000, false),
            Some(Resumed(Duration::from_millis(125_500)))
        );
    }

    #[test]
    fn repeated_late_checks_cannot_hide_a_blocked_core() {
        let mut core = Sample::new(SECOND);
        assert_eq!(core.check(Some(0), 3_000, true), None);
        assert_eq!(
            core.check(Some(0), 6_000, true),
            Some(Stalled(Duration::from_secs(6)))
        );
        assert_eq!(core.check(Some(0), 9_000, true), None);
        assert_eq!(core.check(Some(0), 12_000, true), None);
        assert_eq!(core.check(Some(14_000), 15_000, true), None);
        assert_eq!(
            core.check(Some(14_000), 18_000, true),
            Some(Resumed(Duration::from_secs(14)))
        );
    }

    #[test]
    fn an_ended_or_draining_core_is_neither_stalled_nor_resumed() {
        let mut core = Sample::new(SECOND);
        assert_eq!(core.check(None, 10_000, false), None);
        let mut core = Sample::new(SECOND);
        assert_eq!(
            core.check(Some(0), 11_000, false),
            Some(Stalled(Duration::from_secs(11)))
        );
        assert_eq!(core.check(None, 12_000, false), None);
    }
}
