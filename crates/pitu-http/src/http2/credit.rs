//! How much a visitor gets for nothing.
//!
//! There is one credit for requests that end early and one for frames that do nothing.
//! Every known way to make a server work for free uses up one of them.

use std::time::Duration;

use tokio::time::Instant;

/// Requests that may end early. A browser that leaves a page drops as many as it has
/// open, which is half of this.
pub(super) const RESETS: u32 = 200;
/// The price of a frame that does nothing.
pub(super) const FRAME: u32 = 70;
/// The price of a small `DATA` frame. It comes back when the application took the bytes.
///
/// A program that sends many small messages is no attack, so they cost much less.
pub(super) const SMALL_FRAME: u32 = 1;
/// All that a visitor can spend: 1,000 frames that do nothing, or 70,000 small ones that
/// wait. So one upload may fill its window of 65,536 bytes with frames of one byte.
pub(super) const FRAMES: u32 = 1_000 * FRAME;
/// What a request earns.
pub(super) const FOR_REQUEST: u32 = 10 * FRAME;
/// What a `DATA` frame to the visitor earns. The visitor answers it with up to two
/// `WINDOW_UPDATE`.
pub(super) const FOR_DATA: u32 = 4 * FRAME;
/// The price of one frame comes back each time that this passes.
const PAUSE: Duration = Duration::from_millis(100);

/// The credit is used up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Empty;

#[derive(Debug, Clone, Copy)]
pub(super) struct Credit {
    left: u32,
    most: u32,
}

impl Credit {
    pub(super) fn new(most: u32) -> Self {
        Self { left: most, most }
    }

    pub(super) fn earn(&mut self, amount: u32) {
        self.left = self.left.saturating_add(amount).min(self.most);
    }

    /// The last unit is not there to be used.
    pub(super) fn spend(&mut self, amount: u32) -> Result<(), Empty> {
        self.left = self.left.saturating_sub(amount);
        if self.left == 0 { Err(Empty) } else { Ok(()) }
    }
}

/// The credit for frames, which also grows with time.
#[derive(Debug, Clone, Copy)]
pub(super) struct Frames {
    credit: Credit,
    since: Instant,
}

impl Frames {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            credit: Credit::new(FRAMES),
            since: now,
        }
    }

    pub(super) fn earn(&mut self, amount: u32) {
        self.credit.earn(amount);
    }

    pub(super) fn spend(&mut self, price: u32, now: Instant) -> Result<(), Empty> {
        let pauses = now.saturating_duration_since(self.since).as_millis() / PAUSE.as_millis();
        match u32::try_from(pauses) {
            // The rest of a pause still counts for the next frame.
            Ok(pauses) if pauses < FRAMES / FRAME => {
                self.credit.earn(pauses * FRAME);
                self.since += PAUSE * pauses;
            }
            _ => *self = Self::new(now),
        }
        self.credit.spend(price)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lasts(mut spend: impl FnMut(u32) -> Result<(), Empty>, most: u32) -> u32 {
        (1..=most).find(|&n| spend(n).is_err()).unwrap_or(u32::MAX)
    }

    #[test]
    fn requests_that_end_early() {
        for (earned, spent, expected) in [
            (0, 1, 200),
            (0, 2, 100),
            // One answer for each one that is given up.
            (1, 1, u32::MAX),
            (1, 2, 199),
        ] {
            let mut credit = Credit::new(RESETS);
            let last = lasts(
                |_| {
                    credit.earn(earned);
                    credit.spend(spent)
                },
                10_000,
            );
            assert_eq!(last, expected, "{earned} {spent}");
        }
        // It never grows, so a long good time does not pay for a bad one.
        let mut credit = Credit::new(RESETS);
        (0..10_000).for_each(|_| credit.earn(1));
        assert_eq!(lasts(|_| credit.spend(1), 10_000), RESETS);
    }

    #[test]
    fn frames_that_do_nothing() {
        let start = Instant::now();
        for (pause, expected) in [
            // All at once, and at 20 or 9 a second.
            (0, 1_000),
            (50, 1_999),
            (110, u32::MAX),
        ] {
            let mut frames = Frames::new(start);
            let last = lasts(
                |number| frames.spend(FRAME, start + Duration::from_millis(pause) * number),
                20_000,
            );
            assert!(last.abs_diff(expected) <= 1, "{pause}: {last}");
        }
        // A quiet hour is worth no more than a new connection, and time that seems to
        // go back is worth nothing.
        let mut frames = Frames::new(start);
        let hour = start + Duration::from_secs(3600);
        assert_eq!(lasts(|_| frames.spend(FRAME, hour), 5_000), 1_000);
        let mut frames = Frames::new(hour);
        assert_eq!(lasts(|_| frames.spend(SMALL_FRAME, start), 80_000), 70_000);
    }
}
