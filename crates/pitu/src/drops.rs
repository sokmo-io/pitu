//! Requests that visitors drop, on a connection that many of them share.
//!
//! Opening and dropping requests costs a visitor almost nothing, and an application a lot
//! (CVE-2023-44487). A visitor who does it on a connection of their own loses that
//! connection. A proxy has requests of many visitors in one connection, and its end would
//! hit all of them. So Pitu counts for each visitor there, and answers new requests of
//! whoever dropped too many itself. Requests that are open go on.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::config::counted;
use crate::failures::Reason;
use crate::streams::MOST_CANCELLED;

/// The time that makes up for one dropped request of a visitor.
const PAUSE: Duration = Duration::from_millis(100);
/// All visitors of a connection together may drop as much as this many could. The addresses
/// come from the proxy, so a proxy that is broken could state a new one each time.
const TOGETHER: u32 = 50;
/// Fewer entries than this are not worth a look for those that are over.
const FEW: usize = 64;

/// Dropped requests that nothing made up for yet.
#[derive(Debug, Clone, Copy)]
struct Debt {
    requests: u32,
    since: Instant,
}

impl Debt {
    fn new(now: Instant) -> Self {
        Self {
            requests: 0,
            since: now,
        }
    }

    /// Take off what time made up for, one request with each `pause`.
    fn at(&mut self, now: Instant, pause: Duration) -> u32 {
        let time = now.saturating_duration_since(self.since);
        let pauses = time.as_nanos() / pause.as_nanos();
        match u32::try_from(pauses) {
            // The rest of a pause still counts for the next one.
            Ok(pauses) if pauses < self.requests => {
                self.requests -= pauses;
                self.since += pause * pauses;
            }
            _ => *self = Self::new(now),
        }
        self.requests
    }

    fn add(&mut self, now: Instant, pause: Duration) {
        self.requests = self.at(now, pause).saturating_add(1);
    }

    fn make_up(&mut self) {
        self.requests = self.requests.saturating_sub(1);
    }

    /// How long nothing more is taken, if there is too much.
    fn wait(&mut self, now: Instant, most: u32, pause: Duration) -> Option<Duration> {
        let above = self.at(now, pause).checked_sub(most)?;
        Some(pause * (above + 1))
    }
}

#[derive(Debug)]
struct Counts {
    all: Debt,
    /// Only those who dropped something. A visitor over IPv6 is a whole network.
    each: HashMap<IpAddr, Debt>,
    /// With so many entries, those that time made up for go.
    full: usize,
}

/// The dropped requests of one connection.
#[derive(Debug)]
pub struct Drops(Mutex<Counts>);

impl Drops {
    /// Nobody dropped anything yet.
    pub fn new(now: Instant) -> Self {
        Self(Mutex::new(Counts {
            all: Debt::new(now),
            each: HashMap::new(),
            full: FEW,
        }))
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count a request of a visitor until the result ends.
    ///
    /// # Errors
    ///
    /// Returns how long the visitor has to wait after too many dropped requests, and whose
    /// they were.
    pub fn begin(
        self: &Arc<Self>,
        visitor: IpAddr,
        now: Instant,
    ) -> Result<Pending, (Duration, Reason)> {
        let visitor = counted(visitor);
        let mut counts = self.counts();
        let own = counts.each.get_mut(&visitor);
        let own = own.and_then(|debt| debt.wait(now, MOST_CANCELLED, PAUSE));
        let all = (counts.all).wait(now, MOST_CANCELLED * TOGETHER, PAUSE / TOGETHER);
        let reason = match own {
            Some(_) => Reason::Dropped,
            None => Reason::DroppedTogether,
        };
        // The longer one, and `None` is less than any.
        if let Some(wait) = own.max(all) {
            return Err((wait, reason));
        }
        Ok(Pending(Some(Box::new((Arc::clone(self), visitor)))))
    }

    fn dropped(&self, visitor: IpAddr, now: Instant) {
        let mut counts = self.counts();
        counts.all.add(now, PAUSE / TOGETHER);
        if counts.each.len() >= counts.full {
            counts.each.retain(|_, debt| debt.at(now, PAUSE) > 0);
            counts.full = (counts.each.len() * 2).max(FEW);
        }
        let own = counts.each.entry(visitor);
        own.or_insert_with(|| Debt::new(now)).add(now, PAUSE);
    }

    fn answered(&self, visitor: IpAddr) {
        let mut counts = self.counts();
        counts.all.make_up();
        if let Some(debt) = counts.each.get_mut(&visitor) {
            debt.make_up();
        }
    }
}

/// A request without its end. If this is dropped, the visitor dropped the request. The default
/// is one that nobody counts.
#[derive(Debug, Default)]
pub struct Pending(Option<Box<(Arc<Drops>, IpAddr)>>);

impl Pending {
    /// The application answered all of it, which makes up for one that was dropped.
    pub fn answered(mut self) {
        if let Some(it) = self.0.take() {
            it.0.answered(it.1);
        }
    }

    /// It ended without an answer of the application, and that was not the visitor.
    pub fn let_go(mut self) {
        self.0 = None;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(it) = self.0.take() {
            it.0.dropped(it.1, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const ONE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    const OTHER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));

    fn drops() -> (Arc<Drops>, Instant) {
        let now = Instant::now();
        (Arc::new(Drops::new(now)), now)
    }

    /// Whether a request may begin, without any trace of it.
    fn may_ask(drops: &Arc<Drops>, visitor: IpAddr, now: Instant) -> bool {
        drops.begin(visitor, now).map(Pending::let_go).is_ok()
    }

    #[test]
    fn whoever_drops_too_many_waits_and_nobody_else_does() {
        let (drops, now) = drops();
        // One that is open says nothing yet.
        let open = drops.begin(ONE, now).unwrap();
        for _ in 0..MOST_CANCELLED {
            assert!(may_ask(&drops, ONE, now));
            drops.dropped(ONE, now);
        }
        assert_eq!(drops.begin(ONE, now).unwrap_err(), (PAUSE, Reason::Dropped));
        assert!(may_ask(&drops, OTHER, now));
        // Those that were open at the same time make the wait longer.
        (0..99).for_each(|_| drops.dropped(ONE, now));
        assert_eq!(drops.begin(ONE, now).unwrap_err().0, PAUSE * 100);
        assert!(!may_ask(&drops, ONE, now + PAUSE * 99));
        assert!(may_ask(&drops, ONE, now + PAUSE * 100));
        open.let_go();
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_a_request_decides_what_it_counts() {
        type End = fn(Pending);
        let ends: [(&str, End, u32); 3] = [
            ("dropped", drop, MOST_CANCELLED + 1),
            ("answered", Pending::answered, MOST_CANCELLED - 1),
            ("let go", Pending::let_go, MOST_CANCELLED),
        ];
        for (name, end, expected) in ends {
            let (drops, now) = drops();
            let pending = drops.begin(ONE, now).unwrap();
            (0..MOST_CANCELLED).for_each(|_| drops.dropped(ONE, now));
            end(pending);
            let counts = drops.counts();
            let found = (counts.each[&ONE].requests, counts.all.requests);
            assert_eq!(found, (expected, expected), "{name}");
        }
    }

    #[test]
    fn whoever_dropped_too_many_is_the_reason_also_when_all_did() {
        let (drops, now) = drops();
        for number in 0..MOST_CANCELLED * TOGETHER {
            let visitor = if number < MOST_CANCELLED { ONE } else { OTHER };
            drops.dropped(visitor, now);
        }
        for (visitor, reason) in [
            (ONE, Reason::Dropped),
            (OTHER, Reason::Dropped),
            (IpAddr::V4(Ipv4Addr::LOCALHOST), Reason::DroppedTogether),
        ] {
            assert_eq!(
                drops.begin(visitor, now).unwrap_err().1,
                reason,
                "{visitor}"
            );
        }
    }

    #[test]
    fn a_good_time_does_not_pay_for_a_bad_one() {
        let (drops, now) = drops();
        (0..1_000).for_each(|_| drops.answered(ONE));
        let hour = now + Duration::from_secs(3600);
        for time in [now, hour] {
            (0..MOST_CANCELLED).for_each(|_| drops.dropped(ONE, time));
            assert!(!may_ask(&drops, ONE, time));
        }
        // Time that seems to go back is worth nothing.
        assert!(!may_ask(&drops, ONE, now));
    }

    #[test]
    fn one_network_of_ipv6_is_one_visitor() {
        let (drops, now) = drops();
        let at = |address: &str| address.parse::<IpAddr>().unwrap();
        for number in 0..MOST_CANCELLED {
            let pending = drops.begin(at(&format!("2001:db8::{number:x}")), now);
            drop(pending.unwrap());
        }
        assert_eq!(drops.counts().each.len(), 1);
        assert!(may_ask(&drops, at("2001:db8:0:1::"), now));
    }

    /// The proxy states a new address each time.
    #[test]
    fn all_together_have_a_limit_and_a_bound_on_memory() {
        let (drops, now) = drops();
        let most = MOST_CANCELLED * TOGETHER;
        let address = |number: u32| IpAddr::V4(Ipv4Addr::from(0x0b00_0000 + number));
        for number in 0..most {
            assert!(may_ask(&drops, address(number), now), "{number}");
            drops.dropped(address(number), now);
        }
        // This one dropped nothing, and the log must not say so.
        let refused = (PAUSE / TOGETHER, Reason::DroppedTogether);
        assert_eq!(drops.begin(OTHER, now).unwrap_err(), refused);
        // As many as time allows after that, for ten minutes.
        let mut number = most;
        for step in 1..=600 {
            let time = now + Duration::from_secs(step);
            while may_ask(&drops, address(number), time) {
                drops.dropped(address(number), time);
                number += 1;
            }
        }
        assert_eq!(number, most + 600 * 10 * TOGETHER);
        let entries = drops.counts().each.len();
        assert!(u32::try_from(entries).unwrap() <= most, "{entries}");
    }

    /// A tenth of a second makes up for one, so this can go on.
    #[test]
    fn whoever_drops_one_now_and_then_never_waits() {
        let (drops, now) = drops();
        for number in 0..10_000 {
            let time = now + PAUSE * number;
            assert!(may_ask(&drops, ONE, time), "{number}");
            drops.dropped(ONE, time);
        }
    }
}
