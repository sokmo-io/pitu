//! How long a visitor may hold something up. Nothing here has a clock.

use std::time::Duration;

use tokio::time::Instant;

use crate::patience::Waited;

/// The time that one byte of an upload pays for: 500 bytes a second.
const FOR_BYTE: Duration = Duration::from_millis(2);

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

    /// It is the turn of the visitor.
    pub(super) fn is_waiting(&self) -> bool {
        self.0.since.is_some()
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
