//! How long a visitor may leave bytes waiting. Nothing here has a clock.
//!
//! Every engine for visitors asks here, so a slow visitor has the same time everywhere.

use std::time::Duration;

use tokio::time::Instant;

/// How long an answer waits for a visitor who does not take it.
pub const PATIENCE: Duration = Duration::from_secs(60);
/// The same for a socket that takes no more. A window opens as soon as the visitor has
/// read, but a socket reports nothing until what is already on its way has arrived. On a
/// line that suddenly became slow, that alone can be longer than a minute.
pub const SOCKET_PATIENCE: Duration = Duration::from_secs(180);
/// The bytes that have to move in that time. For a window it is 500 a second, as for an
/// upload.
pub const ENOUGH: usize = 30_000;
/// How many times slower the time of a single answer runs while the visitor holds up the
/// whole connection, because its window is used up or the socket takes no more. The visitor
/// may be busy with the others then. But an answer that it does not want must not keep its
/// place for as long as it slowly takes another one.
///
/// An engine that knows the window of each answer uses this only for one that is shut. The
/// others wait for their turn, and their time stands still.
pub const HELD: u32 = 10;

/// The time for each reason to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Longest {
    /// The visitor allows no more bytes.
    pub window: Duration,
    /// The socket takes no more. The time for the window of a connection stands still
    /// meanwhile, and that of a single answer runs slowly. See [`HELD`].
    pub socket: Duration,
}

impl Default for Longest {
    fn default() -> Self {
        Self {
            window: PATIENCE,
            socket: SOCKET_PATIENCE,
        }
    }
}

/// Time that passes only while somebody is the reason for a wait.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Waited {
    pub(crate) before: Duration,
    pub(crate) since: Option<Instant>,
}

impl Waited {
    pub(crate) fn start(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    pub(crate) fn pause(&mut self, now: Instant) {
        if let Some(since) = self.since.take() {
            self.before += now.saturating_duration_since(since);
        }
    }

    /// When it has been this long, if it goes on.
    pub(crate) fn reaches(&self, limit: Duration) -> Option<Instant> {
        Some(self.since? + limit.saturating_sub(self.before))
    }
}

/// Patience with a visitor who does not take what is there.
///
/// While something waits for the visitor, [`ENOUGH`] bytes have to leave in a fixed time,
/// which [`Longest`] says. A wait that pauses goes on from where it
/// was, so nobody gets more time by changing the reason for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Patience {
    waited: Waited,
    /// The time runs slowly. See [`HELD`].
    is_held: bool,
    moved: usize,
}

impl Patience {
    /// The visitor is the reason that nothing moves.
    pub fn wait(&mut self, now: Instant) {
        self.run(false, now);
    }

    /// The visitor holds up the whole connection too, and this is a single answer. See
    /// [`HELD`].
    pub fn hold(&mut self, now: Instant) {
        self.run(true, now);
    }

    fn run(&mut self, is_held: bool, now: Instant) {
        if self.is_held != is_held {
            self.pause(now);
            self.is_held = is_held;
        }
        self.waited.start(now);
    }

    /// Something else is the reason.
    pub fn pause(&mut self, now: Instant) {
        let before = self.waited.before;
        self.waited.pause(now);
        if self.is_held {
            let passed = self.waited.before.saturating_sub(before);
            self.waited.before = before + passed / HELD;
        }
    }

    /// Bytes left. A few of them do not start the time again.
    pub fn moved(&mut self, bytes: usize, now: Instant) {
        self.moved += bytes;
        if self.moved >= ENOUGH {
            self.moved = 0;
            self.waited = Waited {
                before: Duration::ZERO,
                since: self.waited.since.map(|_| now),
            };
        }
    }

    /// Everything left that was there.
    pub fn end(&mut self) {
        *self = Self::default();
    }

    /// When the visitor had the whole `time`, if nothing happens before that.
    pub fn deadline(&self, time: Duration) -> Option<Instant> {
        if !self.is_held {
            return self.waited.reaches(time);
        }
        let left = time.saturating_sub(self.waited.before);
        Some(self.waited.since? + left.saturating_mul(HELD))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// Seconds until the deadline, for bytes that move each second.
    fn patience(bytes: usize) -> Option<u32> {
        let start = Instant::now();
        let mut patience = Patience::default();
        patience.wait(start);
        for second in 1..=300 {
            let now = start + SECOND * second;
            if patience.deadline(PATIENCE).unwrap() <= now {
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
    fn an_answer_behind_others_has_ten_times_as_long() {
        // Its own bytes each second, and the second in which it ends.
        for (bytes, expected) in [
            (0, Some(600)),
            (1, Some(600)),
            (49, Some(600)),
            // 100 answers side by side, on a line with 5,100 bytes a second for all.
            (5_100 / 100, None),
            (1 << 20, None),
        ] {
            let start = Instant::now();
            let mut patience = Patience::default();
            let ended = (1..=3_000).find(|&second| {
                let now = start + SECOND * second;
                patience.hold(now - SECOND);
                let is_late = patience.deadline(PATIENCE).unwrap() <= now;
                patience.moved(bytes, now);
                is_late
            });
            assert_eq!(ended, expected, "{bytes}");
        }
    }

    #[test]
    fn a_change_of_the_reason_keeps_the_time_that_passed() {
        let start = Instant::now();
        let at = |second: u32| start + SECOND * second;
        let mut patience = Patience::default();
        patience.wait(at(0));
        // 20 seconds passed, and the other 40 last ten times as long.
        patience.hold(at(20));
        assert_eq!(patience.deadline(PATIENCE), Some(at(20 + 400)));
        patience.hold(at(100));
        assert_eq!(patience.deadline(PATIENCE), Some(at(20 + 400)));
        // 30 of them are left.
        patience.wait(at(120));
        assert_eq!(patience.deadline(PATIENCE), Some(at(120 + 30)));
        patience.pause(at(130));
        patience.pause(at(1_000));
        assert_eq!(patience.deadline(PATIENCE), None);
        patience.hold(at(1_000));
        assert_eq!(patience.deadline(PATIENCE), Some(at(1_000 + 200)));
        // Nor does a visitor win time with many changes.
        for round in 0..19 {
            patience.wait(at(1_010 + 10 * round));
            patience.hold(at(1_010 + 10 * round));
        }
        assert_eq!(patience.deadline(PATIENCE), Some(at(1_200)));
        // Enough bytes start it again, and it runs as slowly as before.
        patience.moved(ENOUGH, at(1_195));
        assert_eq!(patience.deadline(PATIENCE), Some(at(1_195 + 600)));
        patience.wait(at(1_195));
        assert_eq!(patience.deadline(PATIENCE), Some(at(1_195 + 60)));
        patience.end();
        assert_eq!(patience.deadline(PATIENCE), None);
    }

    #[test]
    fn a_pause_does_not_start_the_time_again() {
        let start = Instant::now();
        let mut patience = Patience::default();
        assert_eq!(patience.deadline(PATIENCE), None);
        for round in 0..10 {
            patience.wait(start + SECOND * 20 * round);
            // Again and again changes nothing.
            patience.wait(start + SECOND * (20 * round + 4));
            patience.pause(start + SECOND * (20 * round + 5));
            assert_eq!(patience.deadline(PATIENCE), None);
        }
        patience.wait(start + SECOND * 200);
        assert_eq!(patience.deadline(PATIENCE), Some(start + SECOND * 210));
        patience.moved(ENOUGH, start + SECOND * 205);
        assert_eq!(patience.deadline(PATIENCE), Some(start + SECOND * 265));
        patience.end();
        assert_eq!(patience.deadline(PATIENCE), None);
    }
}
