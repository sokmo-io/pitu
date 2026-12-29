//! One admission decision across cores, sites and all readings of a path.

mod clients;
mod rules;
mod shared;
#[cfg(test)]
mod tests;

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::config::{Rate, counted};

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
    clients: Mutex<Clients>,
    active: Notify,
    // Said once, until there is plenty of room again.
    warned: AtomicBool,
}

impl Default for Table {
    fn default() -> Self {
        Self::new(CAPACITY)
    }
}

/// So many places whose time is over are freed in one go, while others wait for the lock.
const BATCH: usize = 64;

impl Table {
    fn new(capacity: usize) -> Self {
        Self {
            start: Instant::now(),
            capacity,
            clients: Mutex::default(),
            active: Notify::new(),
            warned: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Clients> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn now(&self) -> u128 {
        self.start.elapsed().as_nanos()
    }

    // Return memory even if this was the last request on the server.
    pub(crate) async fn reclaim(self: Arc<Self>, interval: Duration) {
        loop {
            self.active.notified().await;
            while self.lock().len() != 0 {
                let now = self.now();
                while self.expire(now) {
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(interval).await;
            }
        }
    }

    fn expire(&self, now: u128) -> bool {
        let mut clients = self.lock();
        (0..BATCH).all(|_| clients.expire_one(now))
    }

    pub(crate) fn take(
        &self,
        rules: &[&Rule],
        address: IpAddr,
        clock: impl FnOnce() -> u128,
        warn: impl FnOnce(),
    ) -> Result<(), u64> {
        if rules.is_empty() {
            return Ok(());
        }
        let address = if address.to_canonical().is_unspecified() {
            IpAddr::from([0; 4])
        } else {
            counted(address)
        };
        let mut clients = self.lock();
        let now = clock();
        // Places whose time is over would still count against a rule. One request
        // frees far more of them than it takes, so they are soon gone.
        let _ = (0..BATCH).all(|_| clients.expire_one(now));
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
            let result = check(rule, &clients);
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
                if result(rule, &clients).is_err() {
                    clients.keep_until(rule, rule.key(address), until);
                }
            }
            return Err(delay);
        }
        let before = clients.len();
        if before <= self.capacity / 2 {
            self.warned.store(false, Ordering::Relaxed);
        }
        let mut shared = false;
        for rule in rules {
            let (key, known, finish) = result(rule, &clients)?;
            let free = self.capacity - clients.len();
            if known || rule.places() < 3 * free {
                let expires = finish.div_ceil(u128::from(rule.rate().requests));
                clients.set(rule, key, finish, expires);
            } else {
                rule.shared().set(address, finish);
                shared = true;
            }
        }
        let notify = (shared || clients.len() == self.capacity)
            && !self.warned.swap(true, Ordering::Relaxed);
        drop(clients);
        if before == 0 {
            self.active.notify_one();
        }
        if notify {
            warn();
        }
        Ok(())
    }
}
