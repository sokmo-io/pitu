//! Connections to applications that are kept for the next request.
//!
//! The pool does not know the engine. It holds any type of connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::time::Instant;

/// Unused connections, by the port of their application.
#[derive(Debug)]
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

    /// Close the connection that was not used for the longest time.
    pub fn evict(&self) {
        let mut ports = self.ports();
        let oldest = ports
            .iter()
            .filter_map(|(port, unused)| Some((unused.front()?.0, *port)))
            .min();
        let Some((_, port)) = oldest else { return };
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
        let pool = Pool::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        for (port, seconds) in [(1, 0), (2, 1), (1, 2), (2, 3), (1, 4)] {
            pool.put(port, at(seconds), seconds);
        }
        assert_eq!(pool.take(1), Some(4));
        assert_eq!(pool.take(3), None);
        pool.evict();
        pool.expire(at(2));
        // 0 was evicted, 1 expired, and 2 was still in time.
        assert_eq!(pool.take(1), Some(2));
        assert_eq!(pool.take(1), None);
        assert_eq!(pool.take(2), Some(3));
        assert_eq!(pool.take(2), None);
        assert!(pool.ports().is_empty());
        pool.evict();
    }
}
