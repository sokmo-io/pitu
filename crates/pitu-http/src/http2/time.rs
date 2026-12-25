//! How long a visitor may hold something up. Nothing here has a clock.

use std::time::Duration;

use tokio::time::Instant;

/// How long an answer waits for a visitor who does not take it.
pub(super) const PATIENCE: Duration = Duration::from_secs(60);
/// The bytes that have to move in that time. It is 500 a second, as for an upload.
pub(super) const ENOUGH: usize = 30_000;
/// The time that one byte of an upload pays for: 500 bytes a second.
const FOR_BYTE: Duration = Duration::from_millis(2);

/// Time that passes only while somebody is the reason for a wait.
#[derive(Debug, Clone, Copy, Default)]
struct Waited {
    before: Duration,
    since: Option<Instant>,
}

impl Waited {
    fn start(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    fn pause(&mut self, now: Instant) {
        if let Some(since) = self.since.take() {
            self.before += now.saturating_duration_since(since);
        }
    }

    /// When it has been this long, if it goes on.
    fn reaches(&self, limit: Duration) -> Option<Instant> {
        Some(self.since? + limit.saturating_sub(self.before))
    }
}

/// Patience with a visitor who does not take what is there.
///
/// A wait that pauses goes on from where it was, so nobody gets more time by changing
/// the reason for it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Patience {
    waited: Waited,
    moved: usize,
}

impl Patience {
    /// The visitor is the reason that nothing moves.
    pub(super) fn wait(&mut self, now: Instant) {
        self.waited.start(now);
    }

    /// Something else is the reason.
    pub(super) fn pause(&mut self, now: Instant) {
        self.waited.pause(now);
    }

    /// Bytes left. A few of them do not start the time again.
    pub(super) fn moved(&mut self, bytes: usize, now: Instant) {
        self.moved += bytes;
        if self.moved >= ENOUGH {
            let is_running = self.waited.since.is_some();
            *self = Self::default();
            self.waited.since = is_running.then_some(now);
        }
    }

    /// Everything left that was there.
    pub(super) fn end(&mut self) {
        *self = Self::default();
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.waited.reaches(PATIENCE)
    }
}

/// How long nothing of an answer may move, whoever is the reason. The application says
/// it with the head, and before that it has limits of its own.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Quiet(Option<(Duration, Instant)>);

impl Quiet {
    pub(super) fn start(&mut self, limit: Option<Duration>, now: Instant) {
        self.0 = limit.map(|limit| (limit, now));
    }

    /// The answer is over. An upload that goes on has its pace, and the application has
    /// limits of its own.
    pub(super) fn end(&mut self) {
        self.0 = None;
    }

    /// Something of the answer left, or of the request arrived.
    pub(super) fn moved(&mut self, now: Instant) {
        if let Some((_, since)) = &mut self.0 {
            *since = now;
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0.map(|(limit, since)| since + limit)
    }
}

/// Whether an upload arrives fast enough. Waiting uses up the grace and bytes earn it
/// back, but never more than it was, so a fast start does not pay for a standstill.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Pace(Waited);

impl Pace {
    /// Somebody wants more, and the visitor may send it.
    pub(super) fn wait(&mut self, now: Instant) {
        self.0.start(now);
    }

    /// Nobody wants more, or the visitor may not send it.
    pub(super) fn pause(&mut self, now: Instant) {
        self.0.pause(now);
    }

    pub(super) fn arrived(&mut self, bytes: u32, now: Instant) {
        let is_running = self.0.since.is_some();
        self.0.pause(now);
        self.0.before = self.0.before.saturating_sub(FOR_BYTE * bytes);
        self.0.since = is_running.then_some(now);
    }

    /// `grace` is how long an upload may stand still before its speed matters.
    pub(super) fn deadline(&self, grace: Duration) -> Option<Instant> {
        self.0.reaches(grace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const GRACE: Duration = Duration::from_secs(20);

    /// Seconds until the deadline, for bytes that move each second.
    fn patience(bytes: usize) -> Option<u32> {
        let start = Instant::now();
        let mut patience = Patience::default();
        patience.wait(start);
        for second in 1..=300 {
            let now = start + SECOND * second;
            if patience.deadline().unwrap() <= now {
                return Some(second);
            }
            patience.moved(bytes, now);
        }
        None
    }

    #[test]
    fn a_few_bytes_buy_no_time() {
        for (bytes, expected) in [
            (0, Some(60)),
            (1, Some(60)),
            (490, Some(60)),
            // 30,000 bytes in 59 seconds.
            (510, None),
            (1 << 20, None),
        ] {
            assert_eq!(patience(bytes), expected, "{bytes}");
        }
    }

    #[test]
    fn a_pause_does_not_start_the_time_again() {
        let start = Instant::now();
        let mut patience = Patience::default();
        assert_eq!(patience.deadline(), None);
        for round in 0..10 {
            patience.wait(start + SECOND * 20 * round);
            // Again and again changes nothing.
            patience.wait(start + SECOND * (20 * round + 4));
            patience.pause(start + SECOND * (20 * round + 5));
            assert_eq!(patience.deadline(), None);
        }
        patience.wait(start + SECOND * 200);
        assert_eq!(patience.deadline(), Some(start + SECOND * 210));
        patience.moved(ENOUGH, start + SECOND * 205);
        assert_eq!(patience.deadline(), Some(start + SECOND * 265));
        patience.end();
        assert_eq!(patience.deadline(), None);
    }

    #[test]
    fn the_pace_of_an_upload() {
        let start = Instant::now();
        // Bytes each second, and the second in which it ends.
        for (bytes, expected) in [
            (0, Some(20)),
            (1, Some(21)),
            (250, Some(39)),
            (499, Some(9_501)),
            (500, None),
        ] {
            let mut pace = Pace::default();
            pace.wait(start);
            let ended = (1..=20_000).find(|&second| {
                let now = start + SECOND * second;
                let is_late = pace.deadline(GRACE).unwrap() <= now;
                pace.arrived(bytes, now);
                is_late
            });
            match (ended, expected) {
                (Some(ended), Some(expected)) => assert!(ended.abs_diff(expected) < 3, "{ended}"),
                (ended, expected) => assert_eq!(ended, expected),
            }
        }
        // A fast start does not pay for a standstill, and neither does our own delay.
        let mut pace = Pace::default();
        pace.wait(start);
        pace.arrived(1 << 20, start);
        assert_eq!(pace.deadline(GRACE), Some(start + GRACE));
        pace.pause(start + SECOND * 5);
        pace.wait(start + SECOND * 100);
        assert_eq!(pace.deadline(GRACE), Some(start + SECOND * 115));
    }
}
