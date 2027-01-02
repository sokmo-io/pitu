//! What the server holds at this moment, counted so that it can be capped.
//!
//! Every count belongs to a guard that gives it back when it is dropped. That
//! covers each way a request can end, including a task that is cancelled.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::config::counted;

/// Counts for one server. They hold for all its cores together.
#[derive(Debug)]
pub struct Load {
    pub(crate) repeats: crate::metrics::Counter,
    pub(crate) rates: Arc<crate::rate::Table>,
    /// Client connections, including those without a request.
    pub connections: Arc<Gauge>,
    /// Requests that are open, until the last byte of their response.
    pub requests: Arc<Gauge>,
    /// The connections and requests of each visitor.
    pub visitors: Visitors,
    /// Connections to applications, including those that are kept for later.
    pub upstreams: Arc<Gauge>,
    /// Those of them that stay only because a process of PHP is busy. No visitor waits for them.
    pub kept: Arc<Gauge>,
    /// Files that are open for visitors.
    pub files: Arc<Gauge>,
    /// The bytes that wait in memory so that no process of PHP has to wait.
    pub for_php: Arc<Gauge>,
    /// The same for parts of answers that nobody can refuse, so they must not take the room of the
    /// forms: what came with the head, what was asked for and what an engine still holds.
    pub passing: Arc<Gauge>,
    /// Requests that wait for an application to come back.
    pub waiting: Waiting,
    /// The client connections of each core.
    pub cores: Vec<Arc<Gauge>>,
}

impl Load {
    /// Nothing is open yet on any of `cores`.
    pub fn new(cores: usize) -> Self {
        Self {
            repeats: crate::metrics::Counter::default(),
            rates: Arc::default(),
            connections: Arc::default(),
            requests: Arc::default(),
            visitors: Visitors::default(),
            upstreams: Arc::default(),
            kept: Arc::default(),
            files: Arc::default(),
            for_php: Arc::default(),
            passing: Arc::default(),
            waiting: Waiting::default(),
            cores: (0..cores).map(|_| Arc::default()).collect(),
        }
    }

    /// Bodyless requests repeated on a new application connection after a write.
    pub fn application_repeats(&self) -> u64 {
        self.repeats.get()
    }

    /// Times the rate table filled or a rule first needed a shared allowance.
    /// Counted once until at least half the table has been free for a second.
    pub fn rate_table_full(&self) -> u64 {
        self.rates.times_full()
    }

    /// The connections to applications that share the room of `max_connections`. Those that are
    /// kept for PHP have room of their own, and must not push out the unused ones of others.
    pub fn applications(&self) -> usize {
        self.upstreams.count().saturating_sub(self.kept.count())
    }
}

/// A number of things that are open now.
///
/// Every core changes these all the time. Each has a cache line of its own, or a
/// pair on processors that fetch two, so that one does not slow down another.
#[derive(Debug, Default)]
#[repr(align(128))]
pub struct Gauge(AtomicUsize);

impl Gauge {
    /// The number at this moment.
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    /// Count one more, unless there are already `limit` or more.
    pub fn take(self: &Arc<Self>, limit: usize) -> Option<Taken> {
        raise(&self.0, limit).then(|| Taken(Arc::clone(self)))
    }

    /// Count this many more, unless that is more than `limit` together.
    pub fn try_hold(self: &Arc<Self>, number: usize, limit: usize) -> Option<Held> {
        add(&self.0, number, limit).then(|| Held {
            gauge: Arc::clone(self),
            number,
        })
    }

    /// Count this many more, whatever the number is.
    pub fn hold(self: &Arc<Self>, number: usize) -> Held {
        self.0.fetch_add(number, Ordering::AcqRel);
        Held {
            gauge: Arc::clone(self),
            number,
        }
    }
}

/// Add this many, unless that is more than `limit` together.
fn add(gauge: &AtomicUsize, number: usize, limit: usize) -> bool {
    let mut count = gauge.load(Ordering::Acquire);
    while let Some(next) = count.checked_add(number).filter(|&next| next <= limit) {
        let (won, lost) = (Ordering::AcqRel, Ordering::Acquire);
        match gauge.compare_exchange_weak(count, next, won, lost) {
            Ok(_) => return true,
            Err(changed) => count = changed,
        }
    }
    false
}

/// Add one, unless there are already `limit` or more.
fn raise(number: &AtomicUsize, limit: usize) -> bool {
    let mut count = number.load(Ordering::Acquire);
    while count < limit {
        let (won, lost) = (Ordering::AcqRel, Ordering::Acquire);
        match number.compare_exchange_weak(count, count + 1, won, lost) {
            Ok(_) => return true,
            Err(changed) => count = changed,
        }
    }
    false
}

/// Some of the things that a [`Gauge`] counts, together.
#[derive(Debug)]
pub struct Held {
    gauge: Arc<Gauge>,
    number: usize,
}

impl Held {
    /// Hand over part of the count without making room for another reader in between.
    pub(crate) fn split(&mut self, number: usize) -> Self {
        self.number -= number;
        Self {
            gauge: Arc::clone(&self.gauge),
            number,
        }
    }

    /// Count another number in its place, in one step, so that nobody sees both.
    pub fn set(&mut self, number: usize) {
        let more = number.saturating_sub(self.number);
        if more > 0 {
            self.gauge.0.fetch_add(more, Ordering::AcqRel);
        } else {
            self.gauge
                .0
                .fetch_sub(self.number - number, Ordering::AcqRel);
        }
        self.number = number;
    }

    /// Count this many more, unless the gauge would show more than `limit` then. Returns
    /// whether they count.
    pub fn try_grow(&mut self, number: usize, limit: usize) -> bool {
        let is_counted = add(&self.gauge.0, number, limit);
        if is_counted {
            self.number += number;
        }
        is_counted
    }

    /// Count at most this many from now on.
    pub fn shrink(&mut self, number: usize) {
        self.set(self.number.min(number));
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.gauge.0.fetch_sub(self.number, Ordering::AcqRel);
    }
}

/// Bytes read ahead for one request. Keep both references once for the whole queue.
#[derive(Debug, Default)]
pub(crate) struct Ahead {
    all: Arc<Gauge>,
    site: Arc<Gauge>,
    number: usize,
}

impl Ahead {
    pub(crate) fn new(all: &Arc<Gauge>, site: &Arc<Gauge>) -> Self {
        Self {
            all: Arc::clone(all),
            site: Arc::clone(site),
            number: 0,
        }
    }

    pub(crate) fn empty(&self) -> Self {
        Self::new(&self.all, &self.site)
    }

    /// What the whole site holds.
    #[cfg(test)]
    pub(crate) fn site(&self) -> usize {
        self.site.count()
    }

    /// Reserve a part only while the site holds less than three times the free room.
    pub(crate) fn reserve(&mut self, number: usize, limit: usize) -> bool {
        if !add(&self.all.0, number, limit) {
            return false;
        }
        // Charge both before checking, so two cores cannot both see the last part as free.
        // Leave just this reservation out of the comparison.
        let before = self.site.0.fetch_add(number, Ordering::AcqRel);
        let free = limit.saturating_sub(self.all.count() - number);
        self.number += number;
        if before / 3 >= free {
            self.give_back(number);
            return false;
        }
        true
    }

    pub(crate) fn give_back(&mut self, number: usize) {
        self.number -= number;
        self.site.0.fetch_sub(number, Ordering::AcqRel);
        self.all.0.fetch_sub(number, Ordering::AcqRel);
    }

    pub(crate) fn clear(&mut self) {
        if self.number > 0 {
            self.give_back(self.number);
        }
    }

    /// Move what PHP actually sent to the visitor's queue without counting it twice.
    pub(crate) fn queue(&mut self, waiting: &mut Self, number: usize) {
        debug_assert!(Arc::ptr_eq(&self.site, &waiting.site));
        debug_assert!(Arc::ptr_eq(&self.all, &waiting.all));
        waiting.number += number;
        self.number -= number;
        self.clear();
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Keep one reference per open request even though it counts in two places.
#[derive(Debug)]
pub(crate) struct Requests {
    all: Arc<Gauge>,
    here: AtomicUsize,
}

impl Requests {
    pub(crate) fn new(all: &Arc<Gauge>) -> Arc<Self> {
        Arc::new(Self {
            all: Arc::clone(all),
            here: AtomicUsize::new(0),
        })
    }

    pub(crate) fn count(&self) -> usize {
        self.here.load(Ordering::Relaxed)
    }

    pub(crate) fn take(self: &Arc<Self>, limit: usize) -> Option<Requested> {
        if !raise(&self.all.0, limit) {
            return None;
        }
        // Only the server-wide count enforces a limit.
        self.here.fetch_add(1, Ordering::Relaxed);
        Some(Requested(Arc::clone(self)))
    }
}

#[derive(Debug)]
pub(crate) struct Requested(Arc<Requests>);

impl Drop for Requested {
    fn drop(&mut self) {
        self.0.here.fetch_sub(1, Ordering::Relaxed);
        self.0.all.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One of the things that a [`Gauge`] counts.
#[derive(Debug)]
pub struct Taken(Arc<Gauge>);

impl Drop for Taken {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::AcqRel);
    }
}

type Known = Arc<Mutex<HashMap<IpAddr, Weak<Visitor>>>>;

/// Whoever has a connection or a request now, by [address](counted).
///
/// An entry goes when nobody holds its [`Visitor`] any more. So there are never more of them
/// than open connections and requests, whatever addresses a proxy states.
#[derive(Debug, Default, Clone)]
pub struct Visitors(Known);

impl Visitors {
    /// The visitor at an address.
    pub fn at(&self, address: IpAddr) -> Arc<Visitor> {
        let address = counted(address);
        let mut known = known(&self.0);
        if let Some(visitor) = known.get(&address).and_then(Weak::upgrade) {
            return visitor;
        }
        let visitor = Arc::new(Visitor {
            address,
            connections: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            saved: AtomicUsize::new(0),
            known: Arc::clone(&self.0),
        });
        known.insert(address, Arc::downgrade(&visitor));
        visitor
    }

    /// The number of visitors at this moment.
    pub fn count(&self) -> usize {
        known(&self.0).len()
    }
}

fn known(known: &Known) -> MutexGuard<'_, HashMap<IpAddr, Weak<Visitor>>> {
    known.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What one visitor has open.
#[derive(Debug)]
pub struct Visitor {
    address: IpAddr,
    connections: AtomicUsize,
    requests: AtomicUsize,
    /// Bytes on the disk.
    saved: AtomicUsize,
    known: Known,
}

impl Visitor {
    /// Whether this is the visitor at an address.
    pub fn is_at(&self, address: IpAddr) -> bool {
        self.address == counted(address)
    }

    /// The address that counts. With IPv6 it stands for a whole network.
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// Count one more connection, unless there are already `limit` or more.
    pub fn connect(self: &Arc<Self>, limit: usize) -> Option<Connected> {
        raise(&self.connections, limit).then(|| Connected(Arc::clone(self)))
    }

    /// The same for a request.
    pub fn ask(self: &Arc<Self>, limit: usize) -> Option<Asked> {
        raise(&self.requests, limit).then(|| Asked(Arc::clone(self)))
    }

    /// Begin to count what one body has on the disk.
    pub fn save(self: &Arc<Self>) -> Saved {
        Saved {
            visitor: Arc::clone(self),
            bytes: 0,
        }
    }
}

impl Drop for Visitor {
    fn drop(&mut self) {
        let mut known = known(&self.known);
        // Someone from the same address can have come in the meantime, with a new entry.
        let is_gone = |entry: &Weak<Self>| entry.strong_count() == 0;
        if known.get(&self.address).is_some_and(is_gone) {
            known.remove(&self.address);
        }
    }
}

/// An open connection of a [`Visitor`].
#[derive(Debug)]
pub struct Connected(Arc<Visitor>);

impl Connected {
    /// Whose connection it is.
    pub fn visitor(&self) -> &Arc<Visitor> {
        &self.0
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::AcqRel);
    }
}

/// An open request of a [`Visitor`].
#[derive(Debug)]
pub struct Asked(Arc<Visitor>);

impl Asked {
    /// Whose request it is.
    pub fn visitor(&self) -> &Arc<Visitor> {
        &self.0
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.requests.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The bytes of one body of a [`Visitor`] on the disk.
#[derive(Debug)]
pub struct Saved {
    visitor: Arc<Visitor>,
    bytes: usize,
}

impl Saved {
    /// Count this many more, unless the visitor would have more than `limit` then. Returns
    /// whether they count.
    pub fn try_grow(&mut self, bytes: usize, limit: usize) -> bool {
        let is_counted = add(&self.visitor.saved, bytes, limit);
        if is_counted {
            self.bytes += bytes;
        }
        is_counted
    }

    /// All that the visitor has on the disk.
    pub fn of_visitor(&self) -> usize {
        self.visitor.saved.load(Ordering::Acquire)
    }

    /// Whether the visitor has nothing else there.
    pub fn is_only(&self) -> bool {
        self.of_visitor() == self.bytes
    }

    /// Count this many less.
    pub fn give_back(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.visitor.saved.fetch_sub(bytes, Ordering::AcqRel);
        self.bytes -= bytes;
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        self.visitor.saved.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Requests that wait for their application, counted for each site.
///
/// It only knows the sites that have a waiting request, so it stays small
/// however often the configuration changes.
#[derive(Debug, Default, Clone)]
pub struct Waiting(Arc<Mutex<HashMap<String, usize>>>);

impl Waiting {
    fn sites(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of waiting requests of all sites.
    pub fn count(&self) -> usize {
        self.sites().values().sum()
    }

    /// Let one more request wait, unless `limit` requests of its site do.
    pub fn enter(&self, site: &str, limit: usize) -> Option<Place> {
        let mut sites = self.sites();
        let count = sites.get(site).copied().unwrap_or(0);
        if count >= limit {
            return None;
        }
        sites.insert(site.to_owned(), count + 1);
        Some(Place {
            number: count,
            waiting: self.clone(),
            site: site.to_owned(),
        })
    }
}

/// The place of one request in [`Waiting`].
#[derive(Debug)]
pub struct Place {
    number: usize,
    waiting: Waiting,
    site: String,
}

impl Place {
    /// How many requests of the site were waiting already.
    pub fn number(&self) -> usize {
        self.number
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut sites = self.waiting.sites();
        if let Some(count) = sites.get_mut(&self.site) {
            *count -= 1;
            if *count == 0 {
                sites.remove(&self.site);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn ahead_checks_the_free_room_before_each_part() {
        for (own, other, part, allowed) in [
            (8, 8, 4, true),
            (9, 8, 1, false),
            (10, 7, 1, false),
            (9, 7, 4, true),
            (15, 0, 1, false),
            (0, 19, 1, true),
            (0, 19, 2, false),
            (0, 20, 1, false),
            (0, 21, 1, false),
            (0, 0, usize::MAX, false),
        ] {
            let all = Arc::new(Gauge::default());
            let site = Arc::new(Gauge::default());
            let _others = all.hold(other);
            let mut queued = Ahead::new(&all, &site);
            assert!(queued.reserve(own, 20 + other));
            let mut reading = queued.empty();
            assert_eq!(reading.reserve(part, 20), allowed, "{own} {other} {part}");
            let held = if allowed { own + part } else { own };
            assert_eq!((site.count(), all.count()), (held, held + other));
            drop((reading, queued));
            assert_eq!((site.count(), all.count()), (0, other));
        }
    }

    #[test]
    fn ahead_on_many_cores_never_gives_one_site_the_last_quarter() {
        let all = Arc::new(Gauge::default());
        let site = Arc::new(Gauge::default());
        let mut readers = [(); 4].map(|()| Ahead::new(&all, &site));
        thread::scope(|scope| {
            for ahead in &mut readers {
                scope.spawn(move || {
                    for _ in 0..1000 {
                        ahead.reserve(1, 20);
                    }
                });
            }
        });
        assert!(site.count() <= 15);
        assert_eq!(all.count(), site.count());
        drop(readers);
        assert_eq!((all.count(), site.count()), (0, 0));
    }

    #[test]
    fn a_gauge_counts_what_is_held_together_back_to_zero() {
        let gauge = Arc::new(Gauge::default());
        let (one, mut two) = (gauge.hold(5), gauge.hold(7));
        assert_eq!(gauge.count(), 12);
        two.set(3);
        assert_eq!(gauge.count(), 8);
        two.set(9);
        drop(one);
        assert_eq!(gauge.count(), 9);
        drop(two);
        assert_eq!(gauge.count(), 0);
    }

    #[test]
    fn many_at_once_never_hold_more_than_the_limit() {
        const LIMIT: usize = 100;
        let gauge = Arc::new(Gauge::default());
        thread::scope(|scope| {
            for number in [7, 30, 41, 99] {
                let gauge = &gauge;
                scope.spawn(move || {
                    for _ in 0..5_000 {
                        let held = gauge.try_hold(number, LIMIT);
                        assert!(gauge.count() <= LIMIT);
                        if let Some(mut held) = held {
                            held.shrink(number / 2);
                            held.shrink(number);
                            assert!(gauge.count() <= LIMIT);
                        }
                    }
                });
            }
        });
        assert_eq!(gauge.count(), 0);
        let all = gauge.try_hold(LIMIT, LIMIT);
        assert!(all.is_some() && gauge.try_hold(1, LIMIT).is_none());
        assert!(gauge.try_hold(usize::MAX, usize::MAX).is_none());
    }

    #[test]
    fn a_gauge_never_exceeds_its_limit_and_counts_back_to_zero() {
        const LIMIT: usize = 3;
        let gauge = Arc::new(Gauge::default());
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..5_000 {
                        let taken = gauge.take(LIMIT);
                        assert!(gauge.count() <= LIMIT);
                        drop(taken);
                    }
                });
            }
        });
        assert_eq!(gauge.count(), 0);
        assert!(gauge.take(0).is_none());
    }

    #[test]
    fn a_visitor_has_one_entry_while_anything_is_open() {
        let visitors = Visitors::default();
        let at = |address: &str| visitors.at(address.parse().unwrap());
        let one = at("203.0.113.7");
        let connection = one.connect(1).unwrap();
        assert!(one.connect(1).is_none());
        assert!(
            at("::ffff:203.0.113.7").connect(1).is_none(),
            "the same visitor"
        );
        assert!(at("203.0.113.8").connect(1).is_some());
        // The numbers are apart.
        let request = one.ask(1).unwrap();
        assert!(one.ask(1).is_none());
        drop(connection);
        drop(one.connect(1).unwrap());
        // One network of IPv6 is one visitor.
        let network = at("2001:db8::1").ask(1).unwrap();
        assert!(at("2001:db8::2:3").ask(1).is_none());
        assert!(at("2001:db8:0:1::1").ask(1).is_some());
        assert_eq!(visitors.count(), 2);
        // A request can last longer than its connection, and still counts then.
        drop(one);
        assert!(at("203.0.113.7").ask(1).is_none());
        drop((request, network));
        assert_eq!(visitors.count(), 0);
    }

    #[test]
    fn visitors_come_and_go_on_all_cores_without_a_trace() {
        let visitors = Visitors::default();
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for round in 0..5_000_u32 {
                        let visitor = visitors.at(IpAddr::V4((round % 3).into()));
                        let held = visitor.ask(3);
                        drop(visitor);
                        if let Some(held) = held {
                            assert!(held.0.requests.load(Ordering::Acquire) <= 3);
                        }
                    }
                });
            }
        });
        assert_eq!(visitors.count(), 0);
    }

    #[test]
    fn sites_wait_apart_and_leave_nothing_behind() {
        let waiting = Waiting::default();
        let shop: Vec<_> = (0..2).map_while(|_| waiting.enter("shop", 2)).collect();
        assert_eq!(shop.len(), 2);
        assert!(waiting.enter("shop", 2).is_none());
        let blog = waiting.enter("blog", 2).unwrap();
        assert_eq!(waiting.count(), 3);
        drop(shop);
        assert!(waiting.enter("shop", 2).is_some());
        drop(blog);
        assert_eq!(waiting.count(), 0);
        assert!(waiting.sites().is_empty());
    }
}
