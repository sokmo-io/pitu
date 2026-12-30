//! One admission decision across cores, sites and all readings of a path.

mod clients;
mod rules;
mod shared;
#[cfg(test)]
mod tests;

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::config::{Rate, counted};
use crate::metrics::Counter;

use clients::Clients;
pub(crate) use rules::Rules;
use shared::Shared;

const SECOND: u128 = 1_000_000_000;
const CAPACITY: usize = 65_536;

/// Time is in nanoseconds multiplied by requests. One request therefore
/// costs exactly one period, even when it does not divide into equal ticks.
fn advance(rate: Rate, finish: u128, now: u128) -> Result<u128, u64> {
    let speed = u128::from(rate.requests);
    let price = u128::from(rate.per_seconds) * SECOND;
    let now = now * speed;
    let next = finish.max(now) + price;
    let ceiling = now + (speed + u128::from(rate.burst)) * price;
    if next > ceiling {
        let wait = (next - ceiling).div_ceil(speed * SECOND);
        return Err(u64::try_from(wait).unwrap_or(u64::from(rate.per_seconds)));
    }
    Ok(next)
}

// Revisions share strong references. Only entries in the table hold weak
// ones, so the allocation already has a counter for exactly our purpose.
#[derive(Clone, Debug)]
pub(crate) struct Rule(Arc<Limit>);

#[derive(Debug)]
struct Limit {
    number: u64,
    rate: Rate,
    // For clients without a place of their own in the table.
    shared: Mutex<Shared>,
}

impl Rule {
    fn new(rate: Rate) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(Arc::new(Limit {
            number: NEXT.fetch_add(1, Ordering::Relaxed),
            rate,
            shared: Mutex::default(),
        }))
    }

    fn rate(&self) -> Rate {
        self.0.rate
    }

    fn places(&self) -> usize {
        Arc::weak_count(&self.0)
    }

    fn key(&self, address: IpAddr) -> u128 {
        // 63 bits of rule number, one address family bit and at most 64
        // address bits. An odd multiplier spreads neighbouring rule numbers
        // and addresses across the tree without merging two keys.
        let address = match address {
            IpAddr::V4(ip) => u128::from(ip.to_bits()),
            IpAddr::V6(ip) => 1 << 64 | ip.to_bits() >> 64,
        };
        let key = u128::from(self.0.number) << 65 | address;
        (key ^ (key >> 64)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.0.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The only address table of the server, including during a reload.
#[derive(Debug)]
pub(crate) struct Table {
    start: Instant,
    capacity: usize,
    state: Mutex<State>,
    active: Notify,
    times_full: Counter,
}

#[derive(Debug, Default)]
struct State {
    clients: Clients,
    warning: Warning,
}

#[derive(Debug, Default)]
enum Warning {
    #[default]
    Ready,
    /// When the table last had too little room, so an earlier gap does not count.
    Sent(u128),
    RoomSince(u128),
}

pub(crate) struct Full<'a> {
    pub(crate) rule: &'a Rule,
    pub(crate) used: usize,
    pub(crate) capacity: usize,
}

impl State {
    fn expire(&mut self, now: u128, half: usize) -> bool {
        for _ in 0..BATCH {
            let Some(at) = self.clients.expire_one(now) else {
                return false;
            };
            // The server may have been idle since this place became free.
            if self.clients.len() == half {
                if let Warning::Sent(sent) = self.warning {
                    self.warning = Warning::RoomSince(at.max(sent));
                }
            }
        }
        true
    }

    fn notice<'a>(
        &mut self,
        now: u128,
        capacity: usize,
        full: Option<&'a Rule>,
        times_full: &Counter,
    ) -> Option<Full<'a>> {
        let used = self.clients.len();
        if let Warning::RoomSince(at) = self.warning {
            if now >= at + SECOND {
                self.warning = Warning::Ready;
            } else if used > capacity / 2 {
                self.warning = Warning::Sent(now);
            }
        }
        let rule = full?;
        if !matches!(self.warning, Warning::Ready) {
            return None;
        }
        times_full.add(1);
        self.warning = Warning::Sent(now);
        Some(Full {
            rule,
            used,
            capacity,
        })
    }
}

impl Default for Table {
    fn default() -> Self {
        Self::new(CAPACITY)
    }
}

/// So many places whose time is over are freed in one go, while others wait for the lock.
const BATCH: usize = 64;

impl Table {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            start: Instant::now(),
            capacity,
            state: Mutex::default(),
            active: Notify::new(),
            times_full: Counter::default(),
        }
    }

    pub(crate) fn times_full(&self) -> u64 {
        self.times_full.get()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> u128 {
        self.start.elapsed().as_nanos()
    }

    // Return memory even if this was the last request on the server.
    pub(crate) async fn reclaim(self: Arc<Self>, interval: Duration) {
        loop {
            self.active.notified().await;
            while self.lock().clients.len() != 0 {
                let now = self.now();
                while self.expire(now) {
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(interval).await;
            }
        }
    }

    fn expire(&self, now: u128) -> bool {
        self.lock().expire(now, self.capacity / 2)
    }

    pub(crate) fn take(
        &self,
        rules: &[&Rule],
        address: IpAddr,
        clock: impl FnOnce() -> u128,
        warn: impl FnOnce(Full<'_>),
    ) -> Result<(), u64> {
        if rules.is_empty() {
            return Ok(());
        }
        let address = if address.to_canonical().is_unspecified() {
            IpAddr::from([0; 4])
        } else {
            counted(address)
        };
        let mut state = self.lock();
        let now = clock();
        // Places whose time is over would still count against a rule. One request
        // frees far more of them than it takes, so they are soon gone.
        state.expire(now, self.capacity / 2);
        let clients = &mut state.clients;
        let check = |rule: &Rule, clients: &Clients| {
            let key = rule.key(address);
            // A newly available slot must inherit any outstanding shared debt.
            let old = clients.get(rule, key);
            let finish = old.unwrap_or_else(|| rule.shared().get(address));
            advance(rule.rate(), finish, now).map(|next| (key, old.is_some(), next))
        };
        // Inspect all rules before changing any. The latest retry wins.
        // Keep one result on the stack. The common single match then
        // needs no second lookup, even when it shares an allowance.
        let mut first = None;
        let mut delay = None;
        for rule in rules {
            let result = check(rule, clients);
            first.get_or_insert(result);
            delay = delay.max(result.err());
        }
        let mut result =
            |rule: &Rule, clients: &Clients| first.take().unwrap_or_else(|| check(rule, clients));
        if let Some(delay) = delay {
            // The rules that refused keep their slots through the advertised
            // retry, which can be the one of another rule.
            let until = now + (u128::from(delay) + 1) * SECOND;
            for rule in rules {
                if result(rule, clients).is_err() {
                    clients.keep_until(rule, rule.key(address), until);
                }
            }
            return Err(delay);
        }
        let before = clients.len();
        let mut full = None;
        for rule in rules {
            let (key, known, finish) = result(rule, clients)?;
            let free = self.capacity - clients.len();
            if known || rule.places() < 3 * free {
                let expires = finish.div_ceil(u128::from(rule.rate().requests));
                clients.set(rule, key, finish, expires);
                if !known && free == 1 {
                    full.get_or_insert(*rule);
                }
            } else {
                rule.shared().set(address, finish);
                full.get_or_insert(*rule);
            }
        }
        let notice = state.notice(now, self.capacity, full, &self.times_full);
        drop(state);
        if before == 0 {
            self.active.notify_one();
        }
        if let Some(notice) = notice {
            warn(notice);
        }
        Ok(())
    }
}
