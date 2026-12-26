//! What the server holds at this moment, counted so that it can be capped.
//!
//! Every count belongs to a guard that gives it back when it is dropped. That
//! covers each way a request can end, including a task that is cancelled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Counts for one server. They hold for all its cores together.
#[derive(Debug)]
pub struct Load {
    /// Client connections, including those without a request.
    pub connections: Arc<Gauge>,
    /// Requests that are open, until the last byte of their response.
    pub requests: Arc<Gauge>,
    /// Connections to applications, including those that are kept for later.
    pub upstreams: Arc<Gauge>,
    /// Files that are open for visitors.
    pub files: Arc<Gauge>,
    /// Requests that wait for an application to come back.
    pub waiting: Waiting,
    /// The client connections of each core.
    pub cores: Vec<Arc<Gauge>>,
}

impl Load {
    /// Nothing is open yet on any of `cores`.
    pub fn new(cores: usize) -> Self {
        Self {
            connections: Arc::default(),
            requests: Arc::default(),
            upstreams: Arc::default(),
            files: Arc::default(),
            waiting: Waiting::default(),
            cores: (0..cores).map(|_| Arc::default()).collect(),
        }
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
        let mut count = self.count();
        while count < limit {
            let next = count + 1;
            let (won, lost) = (Ordering::AcqRel, Ordering::Acquire);
            match self.0.compare_exchange_weak(count, next, won, lost) {
                Ok(_) => return Some(Taken(Arc::clone(self))),
                Err(changed) => count = changed,
            }
        }
        None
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
