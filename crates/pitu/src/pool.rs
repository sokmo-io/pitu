//! Connections to applications that are kept for the next request.
//!
//! Each core has a pool, because a connection belongs to the runtime that opened
//! it. The pool does not know the engine. It holds any type of connection.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::time::Instant;

/// Unused connections, by what a request needs, such as its site and the port of the
/// application.
///
/// The pools of all cores are neighbours in memory. As with a gauge in
/// [`load`](crate::load), each keeps its own cache lines.
#[derive(Debug)]
#[repr(align(128))]
pub struct Pool<K, T> {
    /// The oldest connection of each kind comes first.
    kinds: Mutex<HashMap<K, VecDeque<(Instant, T)>>>,
}

impl<K, T> Default for Pool<K, T> {
    fn default() -> Self {
        Self {
            kinds: Mutex::default(),
        }
    }
}

impl<K: Clone + Eq + Hash + Ord, T> Pool<K, T> {
    fn kinds(&self) -> MutexGuard<'_, HashMap<K, VecDeque<(Instant, T)>>> {
        self.kinds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep a connection that finished its request at `now`.
    pub fn put(&self, kind: K, now: Instant, connection: T) {
        let mut kinds = self.kinds();
        kinds.entry(kind).or_default().push_back((now, connection));
    }

    /// The connection used last, because it is the least likely to be closed.
    pub fn take(&self, kind: &K) -> Option<T> {
        let mut kinds = self.kinds();
        let unused = kinds.get_mut(kind)?;
        let connection = unused.pop_back();
        if unused.is_empty() {
            kinds.remove(kind);
        }
        connection.map(|(_, connection)| connection)
    }

    /// Close every connection that was not used since `limit`.
    pub fn expire(&self, limit: Instant) {
        self.kinds().retain(|_, unused| {
            let old = unused.partition_point(|(since, _)| *since < limit);
            unused.drain(..old);
            !unused.is_empty()
        });
    }

    /// Since when its oldest connection is unused.
    fn oldest(&self) -> Option<Instant> {
        let kinds = self.kinds();
        let first = |unused: &VecDeque<(Instant, T)>| Some(unused.front()?.0);
        kinds.values().filter_map(first).min()
    }

    fn take_oldest(&self) -> Option<T> {
        let mut kinds = self.kinds();
        let first = kinds
            .iter()
            .filter_map(|(kind, unused)| Some((unused.front()?.0, kind)));
        let kind = first.min()?.1.clone();
        let unused = kinds.get_mut(&kind)?;
        let connection = unused.pop_front();
        if unused.is_empty() {
            kinds.remove(&kind);
        }
        connection.map(|(_, connection)| connection)
    }

    /// Take the connection out of `pools` that was not used for the longest time. If other
    /// cores are faster, it is the oldest one of the next pool. Each pool has one turn.
    pub fn evict(pools: &[Self]) -> Option<T> {
        let first = |pool| Some((Self::oldest(pool)?, pool));
        let mut pools: Vec<_> = pools.iter().filter_map(first).collect();
        pools.sort_by_key(|(oldest, _)| *oldest);
        pools.into_iter().find_map(|(_, pool)| pool.take_oldest())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::Relaxed;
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
        assert_eq!(pool.take(&1), Some(5));
        assert_eq!(pool.take(&3), None);
        // 0, and then the one in the other pool.
        assert_eq!(Pool::evict(&pools), Some(0));
        assert_eq!(Pool::evict(&pools), Some(1));
        assert_eq!(other.take(&1), None);
        pool.expire(at(3));
        // 2 expired, and 3 was still in time.
        assert_eq!(pool.take(&1), Some(3));
        assert_eq!(pool.take(&1), None);
        assert_eq!(pool.take(&2), Some(4));
        assert_eq!(pool.take(&2), None);
        assert!(pool.kinds().is_empty());
        assert_eq!(Pool::evict(&pools), None);
    }

    /// cloudflare/pingora 748. The name of an application that is gone must not stay.
    #[tokio::test]
    async fn no_way_out_leaves_an_empty_entry() {
        type Way = fn(&[Pool<u32, ()>; 1], Instant);
        let ways: [Way; 3] = [
            |[pool], _| (0..100).for_each(|kind| pool.take(&kind).unwrap()),
            |pools, _| (0..100).for_each(|_| Pool::evict(pools).unwrap()),
            |[pool], now| pool.expire(now + Duration::from_secs(1)),
        ];
        let now = Instant::now();
        for (index, way) in ways.into_iter().enumerate() {
            let pools = [Pool::default()];
            (0..100).for_each(|kind| pools[0].put(kind, now, ()));
            assert_eq!(pools[0].kinds().len(), 100);
            way(&pools, now);
            assert!(pools[0].kinds().is_empty(), "{index}");
        }
    }

    #[tokio::test]
    async fn every_core_gets_another_connection_until_none_is_left() {
        const CORES: u32 = 8;
        const EACH: u32 = 50;
        let pools: [_; 4] = std::array::from_fn(|_| Pool::default());
        let now = Instant::now();
        // One for each kind, so that all look for the same one.
        for number in 0..CORES * EACH {
            let pool = &pools[number as usize % pools.len()];
            pool.put(number, now + Duration::from_nanos(number.into()), number);
        }
        std::thread::scope(|scope| {
            for _ in 0..CORES {
                scope.spawn(|| (0..EACH).for_each(|_| assert!(Pool::evict(&pools).is_some())));
            }
        });
        assert_eq!(Pool::evict(&pools), None);
    }

    /// Two kinds are compared only while their pool is searched. These use that moment to
    /// be the other cores: one gives back the oldest connection, and one takes it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum Moment {
        Before(u8),
        Oldest,
        After(u8),
    }

    impl PartialOrd for Moment {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for Moment {
        fn cmp(&self, _: &Self) -> std::cmp::Ordering {
            let oldest = &POOLS[1];
            if let Self::Before(_) = self {
                assert!(
                    LOOKS.fetch_add(1, Relaxed) < 100,
                    "it looks again and again"
                );
                oldest.put(Self::Oldest, *START, 0);
            } else {
                oldest.take(&Self::Oldest);
            }
            std::cmp::Ordering::Equal
        }
    }

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static LOOKS: AtomicUsize = AtomicUsize::new(0);
    static POOLS: LazyLock<[Pool<Moment, u32>; 3]> = LazyLock::new(Default::default);

    #[test]
    fn a_connection_that_others_always_take_first_is_not_waited_for() {
        let later = *START + Duration::from_secs(1);
        for (pool, kind) in [(0, Moment::Before as fn(_) -> _), (2, Moment::After)] {
            for number in [1, 2] {
                POOLS[pool].put(kind(number), later, number.into());
            }
        }
        assert!(Pool::evict(&*POOLS).is_some());
    }
}
