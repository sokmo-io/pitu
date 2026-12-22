//! Connections to applications that are kept for the next request.
//!
//! Each core has a pool, because a connection belongs to the runtime that opened
//! it. The pool does not know the engine. It holds any type of connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::time::Instant;

/// Unused connections, by the port of their application.
///
/// The pools of all cores are neighbours in memory. As with a gauge in
/// [`load`](crate::load), each keeps its own cache lines.
#[derive(Debug)]
#[repr(align(128))]
pub struct Pool<T> {
    /// The oldest connection of each port comes first.
    ports: Mutex<HashMap<u16, VecDeque<(Instant, T)>>>,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self {
            ports: Mutex::default(),
        }
    }
}

impl<T> Pool<T> {
    fn ports(&self) -> MutexGuard<'_, HashMap<u16, VecDeque<(Instant, T)>>> {
        self.ports.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep a connection that finished its request at `now`.
    pub fn put(&self, port: u16, now: Instant, connection: T) {
        let mut ports = self.ports();
        ports.entry(port).or_default().push_back((now, connection));
    }

    /// The connection used last, because it is the least likely to be closed.
    pub fn take(&self, port: u16) -> Option<T> {
        let mut ports = self.ports();
        let unused = ports.get_mut(&port)?;
        let connection = unused.pop_back();
        if unused.is_empty() {
            ports.remove(&port);
        }
        connection.map(|(_, connection)| connection)
    }

    /// Close every connection that was not used since `limit`.
    pub fn expire(&self, limit: Instant) {
        self.ports().retain(|_, unused| {
            let old = unused.partition_point(|(since, _)| *since < limit);
            unused.drain(..old);
            !unused.is_empty()
        });
    }

    /// The port of the connection that was not used for the longest time.
    fn oldest(&self) -> Option<(Instant, u16)> {
        let ports = self.ports();
        let first = |(port, unused): (&u16, &VecDeque<(Instant, T)>)| {
            let (since, _) = unused.front()?;
            Some((*since, *port))
        };
        ports.iter().filter_map(first).min()
    }

    /// Close the connection in `pools` that was not used for the longest time.
    pub fn evict(pools: &[Self]) {
        let oldest = pools
            .iter()
            .filter_map(|pool| Some((pool.oldest()?, pool)))
            .min_by_key(|(oldest, _)| *oldest);
        let Some(((_, port), pool)) = oldest else {
            return;
        };
        let mut ports = pool.ports();
        if let Some(unused) = ports.get_mut(&port) {
            unused.pop_front();
            if unused.is_empty() {
                ports.remove(&port);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn the_newest_connection_is_used_and_the_oldest_is_closed() {
        let pools = [Pool::default(), Pool::default()];
        let [pool, other] = &pools;
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        for (port, seconds) in [(1, 0), (2, 2), (1, 3), (2, 4), (1, 5)] {
            pool.put(port, at(seconds), seconds);
        }
        other.put(1, at(1), 1);
        assert_eq!(pool.take(1), Some(5));
        assert_eq!(pool.take(3), None);
        // 0, and then the one in the other pool.
        Pool::evict(&pools);
        Pool::evict(&pools);
        assert_eq!(other.take(1), None);
        pool.expire(at(3));
        // 2 expired, and 3 was still in time.
        assert_eq!(pool.take(1), Some(3));
        assert_eq!(pool.take(1), None);
        assert_eq!(pool.take(2), Some(4));
        assert_eq!(pool.take(2), None);
        assert!(pool.ports().is_empty());
        Pool::evict(&pools);
    }
}
