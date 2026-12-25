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

/// The time for each reason to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Longest {
    /// The visitor allows no more bytes.
    pub window: Duration,
    /// The socket takes no more. The time for a window stands still meanwhile.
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
    moved: usize,
}

impl Patience {
    /// The visitor is the reason that nothing moves.
    pub fn wait(&mut self, now: Instant) {
        self.waited.start(now);
    }

    /// Something else is the reason.
    pub fn pause(&mut self, now: Instant) {
        self.waited.pause(now);
    }

    /// Bytes left. A few of them do not start the time again.
    pub fn moved(&mut self, bytes: usize, now: Instant) {
        self.moved += bytes;
        if self.moved >= ENOUGH {
            let is_running = self.waited.since.is_some();
            *self = Self::default();
            self.waited.since = is_running.then_some(now);
        }
    }

    /// Everything left that was there.
    pub fn end(&mut self) {
        *self = Self::default();
    }

    /// When the visitor had the whole `time`, if nothing happens before that.
    pub fn deadline(&self, time: Duration) -> Option<Instant> {
        self.waited.reaches(time)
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
