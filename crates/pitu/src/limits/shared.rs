//! The pace of the uploads of one HTTP/2 connection, on the clock of its window.

use std::ops::Range;
use std::time::Duration;

use tokio::time::Instant;

use super::{Hold, Pace};

#[derive(Debug, Default)]
pub(crate) struct Shared {
    pub window: Hold,
    open: u32,
    waiting: u32,
    last: Option<Instant>,
    /// In seconds of one upload, so no division loses fractions of a byte.
    due: Duration,
    /// From the first outstanding read through the last time all reads were paid for.
    paid: Option<Range<Instant>>,
}

impl Shared {
    #[cfg(test)]
    pub fn waiting(&self) -> u32 {
        self.waiting
    }

    pub fn opened(&mut self) {
        self.open += 1;
    }

    pub fn closed(&mut self) {
        self.open -= 1;
        // All reads can finish between two parts of the same uploads.
        if self.open == 0 {
            self.due = Duration::ZERO;
        }
    }

    // Charge at the old count. Ending an upload cannot make the past cheaper.
    fn charge(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now) {
            let cost = (now - last).saturating_mul(self.waiting);
            self.due = self.due.saturating_add(cost);
        }
    }

    pub fn begin(&mut self, now: Instant) {
        self.charge(now);
        self.paid.get_or_insert(now..now);
        self.waiting += 1;
    }

    pub fn leave(&mut self, now: Instant) {
        self.charge(now);
        self.waiting -= 1;
        if self.waiting == 0 {
            self.paid = None;
        }
    }

    /// A small part can arrive before the larger one that pays for both. In that
    /// case the wait for the small part comes back too, up to its original credit.
    fn balance(&self, since: Instant, pace: &Pace) -> (Instant, Duration) {
        let Some(paid) = &self.paid else {
            return (since, pace.credit());
        };
        let earlier = pace.before.filter(|(at, _)| paid.contains(at));
        let credit = earlier.map_or(pace.credit(), |(_, credit)| credit.max(pace.credit()));
        (since.max(paid.end), credit)
    }

    pub fn deadline(&self, since: Instant, pace: &Pace) -> Instant {
        let (since, credit) = self.balance(since, pace);
        since + credit
    }

    pub fn arrived(&mut self, now: Instant, since: Option<Instant>, pace: &mut Pace, bytes: usize) {
        let (since, credit) = self.balance(since.unwrap_or(now), pace);
        pace.credit = credit;
        let before = pace.before;
        pace.arrived(now - since, bytes);
        // Keep the best balance in this unpaid interval only.
        if let Some(paid) = &self.paid {
            pace.before = before
                .filter(|&(at, old)| at >= paid.end && old > credit)
                .or(Some((since, credit)));
        }
        if bytes == 0 {
            return;
        }
        self.charge(now);
        self.due = self.due.saturating_sub(Pace::earned(bytes));
        if self.due.is_zero() {
            // No advance payment, even from a very large first part.
            if let Some(paid) = &mut self.paid {
                paid.end = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::RATE_GRACE;

    #[test]
    fn every_extension_is_paid_for_and_never_runs_ahead() {
        let mut shared = Shared::default();
        let start = Instant::now();
        let silent = Pace::default();
        shared.begin(start);
        let mut deadline = start + RATE_GRACE;
        let mut count = 1;
        let mut cost = 0_u128;
        let mut sent = 0_u128;
        for step in 1..=10_000 {
            let now = start + Duration::from_millis(step * 2);
            // At 500 bytes per second each read needs one byte in these two milliseconds.
            cost += count;
            match step % 11 {
                0..=4 if count < 100 => {
                    shared.begin(now);
                    count += 1;
                }
                5..=8 if count > 1 => {
                    shared.leave(now);
                    count -= 1;
                }
                _ => {
                    let bytes = [0, 1, 37, 500, usize::MAX][usize::try_from(step % 5).unwrap()];
                    sent += bytes as u128;
                    shared.arrived(now, None, &mut Pace::default(), bytes);
                }
            }
            let next = shared.deadline(start, &silent);
            assert!((deadline..=now + RATE_GRACE).contains(&next));
            if next > deadline {
                assert!(sent >= cost);
                cost = 0;
                sent = 0;
                deadline = next;
            }
        }
    }
}
