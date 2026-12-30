//! A core can stop serving visitors without ending its thread.

use std::future::pending;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{io, thread};

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, sleep};

use crate::dates;
use crate::failures::{Failures, timed};
use crate::metrics::Counter;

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

/// The service manager's reporting interval and nonblocking notification.
#[doc(hidden)]
pub struct Watchdog {
    pub interval: Duration,
    pub report: Box<dyn Fn() + Send + Sync>,
}

pub(crate) struct Reporting {
    pub period: Duration,
    pub log: Option<Arc<Failures>>,
    pub stalls: Option<Arc<Counter>>,
    pub watchdog: Option<Watchdog>,
}

impl Reporting {
    pub(super) fn start(
        self,
        start: Instant,
        beats: Vec<Weak<AtomicU64>>,
        monitor: &mut JoinSet<()>,
    ) -> io::Result<()> {
        let Self {
            period,
            log,
            stalls,
            watchdog,
        } = self;
        let mut watch = Watch::new(beats, period, stalls);
        watch.previous = start.elapsed();
        let reminders = watchdog.is_some();
        let log_change = move |core, change, time| {
            if !reminders && matches!(change, Change::Still(_)) {
                return;
            }
            if let Some(log) = &log {
                report(log, core, change, time);
            }
        };
        let Some(watchdog) = watchdog else {
            monitor.spawn(async move {
                loop {
                    sleep(period).await;
                    watch.check(start.elapsed(), |core, change| {
                        log_change(core, change, SystemTime::now());
                    });
                }
            });
            return Ok(());
        };
        // The accept loop delivers the lines. Even a core holding the log lock
        // cannot delay the next check. Allow a warning, reminder and recovery per core.
        let (send, mut changes) = mpsc::channel(3 * watch.samples.len().max(1));
        thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                loop {
                    thread::sleep(watchdog.interval);
                    if send.is_closed() {
                        break;
                    }
                    let time = SystemTime::now();
                    let healthy = watch.check(start.elapsed(), |core, change| {
                        let _ = send.try_send((core, change, time));
                    });
                    if healthy {
                        (watchdog.report)();
                    }
                }
            })?;
        monitor.spawn(async move {
            while let Some((core, change, time)) = changes.recv().await {
                log_change(core, change, time);
            }
        });
        Ok(())
    }
}

struct Watch {
    samples: Vec<(Weak<AtomicU64>, Sample)>,
    previous: Duration,
    period: Duration,
    stalls: Option<Arc<Counter>>,
}

impl Watch {
    fn new(beats: Vec<Weak<AtomicU64>>, period: Duration, stalls: Option<Arc<Counter>>) -> Self {
        let samples = beats
            .into_iter()
            .map(|beat| (beat, Sample::new(period)))
            .collect();
        Self {
            samples,
            previous: Duration::ZERO,
            period,
            stalls,
        }
    }

    fn check(&mut self, now: Duration, mut emit: impl FnMut(usize, Change)) -> bool {
        let late = now.saturating_sub(self.previous) >= 2 * self.period;
        self.previous = now;
        let now = millis(now);
        let mut healthy = !self.samples.is_empty();
        for (core, (beat, sample)) in self.samples.iter_mut().enumerate() {
            let last = beat.upgrade().map(|beat| beat.load(Relaxed));
            let (recent, change) = sample.read(last, now, late);
            healthy &= recent;
            if let (Some(Change::Stalled(_)), Some(stalls)) = (change, &self.stalls) {
                stalls.add(1);
            }
            if let Some(change) = change {
                emit(core, change);
            }
        }
        healthy
    }
}

/// `time` is when the change was seen: the line can be written later.
fn report(log: &Failures, core: usize, change: Change, time: SystemTime) {
    match change {
        Change::Stalled(duration) => {
            let time = time.duration_since(UNIX_EPOCH).unwrap_or_default();
            let since = dates::utc(time.saturating_sub(duration).as_secs());
            log.say(timed(format_args!(
                "Core {core} has made no progress since {since}."
            )));
        }
        Change::Still(duration) => {
            let seconds = duration.as_secs();
            log.say(timed(format_args!(
                "Core {core} has made no progress for {seconds} seconds."
            )));
        }
        Change::Resumed(duration) => {
            let seconds = duration.as_secs();
            log.say(timed(format_args!(
                "Core {core} resumed after {seconds} seconds."
            )));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    Stalled(Duration),
    Resumed(Duration),
    Still(Duration),
}

struct Sample {
    limit: Duration,
    warned: Option<u64>,
    skipped: bool,
    reminded: bool,
}

impl Sample {
    fn new(period: Duration) -> Self {
        Self {
            limit: 5 * period,
            warned: None,
            skipped: false,
            reminded: false,
        }
    }

    fn read(&mut self, last: Option<u64>, now: u64, late: bool) -> (bool, Option<Change>) {
        // A core that ended or began draining no longer holds its beat.
        let Some(last) = last else {
            return (false, None);
        };
        let age = Duration::from_millis(now.saturating_sub(last));
        let recent = age < self.limit;
        // Defer the warning after a pause, but never certify a stale beat.
        self.skipped = late && !self.skipped;
        if self.skipped {
            return (recent, None);
        }
        let change = match self.warned {
            None if !recent => {
                self.warned = Some(last);
                self.reminded = false;
                Some(Change::Stalled(age))
            }
            Some(since) if last > since => {
                self.warned = None;
                Some(Change::Resumed(Duration::from_millis(last - since)))
            }
            Some(_) if !self.reminded && age >= Duration::from_secs(30) => {
                self.reminded = true;
                Some(Change::Still(age))
            }
            _ => None,
        };
        (recent, change)
    }

    #[cfg(test)]
    fn check(&mut self, last: Option<u64>, now: u64, late: bool) -> Option<Change> {
        self.read(last, now, late).1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::{Resumed, Stalled};

    const SECOND: Duration = Duration::from_secs(1);

    #[tokio::test]
    async fn reports_do_not_wait_for_the_accept_loop() {
        let (send, reports) = std::sync::mpsc::sync_channel(1);
        let watchdog = Watchdog {
            interval: Duration::from_millis(10),
            report: Box::new(move || {
                let _ = send.try_send(thread::current().id());
            }),
        };
        let mut monitor = JoinSet::new();
        let beat = Arc::new(AtomicU64::new(0));
        let reporting = Reporting {
            log: None,
            stalls: None,
            period: SECOND,
            watchdog: Some(watchdog),
        };
        reporting
            .start(Instant::now(), vec![Arc::downgrade(&beat)], &mut monitor)
            .unwrap();
        // This blocks the only runtime thread.
        assert_ne!(
            reports.recv_timeout(5 * SECOND).unwrap(),
            thread::current().id()
        );
        monitor.shutdown().await;
        // One report can be queued and one already in flight.
        for _ in 0..3 {
            match reports.recv_timeout(5 * SECOND) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                Err(error) => panic!("{error}"),
                Ok(_) => {}
            }
        }
        panic!("still reporting after shutdown");
    }

    #[test]
    fn all_cores_must_be_fresh_and_each_stall_counts_once() {
        use crate::config::Config;
        use crate::live::Live;
        use crate::load::Load;
        let config = Config::parse("[[sites]]\nhost='example.com'\nport=1\n").unwrap();
        let live = Live::new(config).unwrap().with_metrics(2);
        let load = Load::new(2);
        let stalls = || live.server_metrics(&load, None).unwrap().core_stalls;
        let first = Arc::new(AtomicU64::new(0));
        let second = Arc::new(AtomicU64::new(0));
        let beats = vec![Arc::downgrade(&first), Arc::downgrade(&second)];
        let mut watch = Watch::new(
            beats,
            SECOND,
            live.counts.as_ref().map(|c| Arc::clone(&c.core_stalls)),
        );
        let mut tick = |ms| watch.check(Duration::from_millis(ms), |_, _| {});
        for ms in (1000..=4000).step_by(1000) {
            assert!(tick(ms));
        }
        first.store(5_000, Relaxed);
        assert!(!tick(5_000));
        assert_eq!(stalls(), 1);
        for ms in (6000..=30_000).step_by(1000) {
            assert!(!tick(ms));
        }
        assert_eq!(stalls(), 2);
        second.store(30_001, Relaxed);
        assert!(!tick(31_000));
        first.store(31_100, Relaxed);
        assert!(tick(32_000));
        assert_eq!(stalls(), 2);
        assert!(!tick(92_000));
        first.store(92_100, Relaxed);
        second.store(92_100, Relaxed);
        assert!(tick(93_000));
        assert_eq!(stalls(), 2);
        drop(second);
        assert!(!tick(94_000));
    }

    #[test]
    fn recovery_just_before_thirty_seconds_reaches_the_manager_in_time() {
        for phase in 0..1000 {
            let beat = Arc::new(AtomicU64::new(phase));
            let mut watch = Watch::new(vec![Arc::downgrade(&beat)], SECOND, None);
            let mut sent = 0;
            for now in (1000..=32_000).step_by(1000) {
                if now >= phase + 1000 + 29_999 {
                    beat.store(now, Relaxed);
                }
                assert!(now < sent + 30_000);
                if watch.check(Duration::from_millis(now), |_, _| {}) {
                    sent = now;
                }
                if now == 30_000 {
                    assert!((34_000..35_000).contains(&(sent + 30_000 - phase)));
                }
            }
            assert_eq!(sent, 32_000);
        }
    }

    #[tokio::test]
    async fn a_standstill_is_reported_again_before_the_watchdog_expires() {
        let mut core = Sample::new(SECOND);
        assert_eq!(core.check(Some(0), 5_000, false), Some(Stalled(5 * SECOND)));
        assert_eq!(core.check(Some(0), 29_999, false), None);
        let change = core.check(Some(0), 30_000, false).unwrap();
        let (send, lines) = std::sync::mpsc::channel();
        let writer =
            crate::failures::Writer::start(move |line| send.send(line.to_owned()).unwrap())
                .unwrap();
        report(&writer.failures(), 2, change, SystemTime::now());
        let seen = UNIX_EPOCH + 1_000 * SECOND;
        report(&writer.failures(), 2, Stalled(5 * SECOND), seen);
        writer.finish().await;
        assert!(
            lines
                .try_recv()
                .unwrap()
                .ends_with("Core 2 has made no progress for 30 seconds.")
        );
        // The start of the standstill, however late the line is written.
        assert!(lines.try_recv().unwrap().contains(&dates::utc(995)));
        assert_eq!(core.check(Some(0), 31_000, false), None);
        assert_eq!(
            core.check(Some(32_000), 32_000, false),
            Some(Resumed(32 * SECOND))
        );
    }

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
