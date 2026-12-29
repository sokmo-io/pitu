//! The connections of one core that wait for a request.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::hash::Hash;

use tokio::io::AsyncRead;
use tokio::time::Instant;

use crate::Connection;

/// An application that restarts closes all its connections at once. One request does not clear
/// them all, because the other sites on this core would wait. `tidy` takes the rest.
const CHECKS_PER_TAKE: usize = 4;

/// Connections without a request, by what a request needs, such as its site and the
/// port of the application.
///
/// It has no lock, because a connection belongs to the core that opened it. Keep
/// one for each core, for example in a `thread_local`.
#[derive(Debug)]
pub struct Idle<K, S> {
    /// The oldest connection of each kind comes first.
    kinds: HashMap<K, VecDeque<(Instant, Connection<S>)>>,
    count: usize,
    most: usize,
}

impl<K: Clone + Eq + Hash, S: AsyncRead + Unpin> Idle<K, S> {
    /// Keep up to `most` connections.
    pub fn new(most: usize) -> Self {
        Self {
            kinds: HashMap::new(),
            count: 0,
            most,
        }
    }

    /// Keep up to `most` connections from now on, and close the oldest above that.
    pub fn limit(&mut self, most: usize) {
        self.most = most;
        self.evict_while(|count| count > most);
    }

    /// Keep a connection that finished its request at `now`. If there are too many,
    /// the one that waited longest is closed.
    pub fn put(&mut self, kind: K, now: Instant, connection: Connection<S>) {
        self.kinds
            .entry(kind)
            .or_default()
            .push_back((now, connection));
        self.count += 1;
        if self.count > self.most {
            self.evict();
        }
    }

    /// The connection used last, because it is the least likely to be closed. Those
    /// that the application closed, or spoke on, are closed on the way, a few at a time.
    pub fn take(&mut self, kind: &K) -> Option<Connection<S>> {
        let unused = self.kinds.get_mut(kind)?;
        let mut found = None;
        for _ in 0..CHECKS_PER_TAKE {
            let Some((_, mut connection)) = unused.pop_back() else {
                break;
            };
            self.count -= 1;
            if connection.is_quiet() {
                found = Some(connection);
                break;
            }
        }
        if unused.is_empty() {
            self.kinds.remove(kind);
        }
        found
    }

    /// Close every connection that was not used since `limit`, that the application
    /// closed or spoke on, or whose kind is not `wanted` any more.
    pub fn tidy(&mut self, limit: Instant, wanted: impl Fn(&K) -> bool) {
        let count = &mut self.count;
        *count = 0;
        self.kinds.retain(|kind, unused| {
            if wanted(kind) {
                unused.retain_mut(|(since, connection)| *since >= limit && connection.is_quiet());
            } else {
                unused.clear();
            }
            *count += unused.len();
            !unused.is_empty()
        });
    }

    /// Close the oldest connections while `needed` says so, given the number left.
    pub fn evict_while(&mut self, mut needed: impl FnMut(usize) -> bool) {
        if self.count == 0 || !needed(self.count) {
            return;
        }
        // Only the front of each queue can be next. Keep its position so that
        // closing one connection never has to search all the other queues again.
        let mut queues: Vec<_> = self.kinds.values_mut().collect();
        let first: Vec<_> = queues
            .iter()
            .enumerate()
            .filter_map(|(index, queue)| Some(Reverse((queue.front()?.0, index))))
            .collect();
        let mut oldest = BinaryHeap::from(first);
        while let Some(Reverse((_, index))) = oldest.pop() {
            let queue = &mut *queues[index];
            queue.pop_front();
            self.count -= 1;
            if !needed(self.count) {
                break;
            }
            if let Some((since, _)) = queue.front() {
                oldest.push(Reverse((*since, index)));
            }
        }
        self.kinds.retain(|_, queue| !queue.is_empty());
    }

    /// Close the connection that was not used for the longest time. Returns whether
    /// there was one.
    pub fn evict(&mut self) -> bool {
        let first = self
            .kinds
            .iter()
            .filter_map(|(kind, unused)| Some((unused.front()?.0, kind)));
        let oldest = first.min_by_key(|(since, _)| *since);
        let Some(kind) = oldest.map(|(_, kind)| kind.clone()) else {
            return false;
        };
        if let Some(unused) = self.kinds.get_mut(&kind) {
            unused.pop_front();
            self.count -= 1;
            if unused.is_empty() {
                self.kinds.remove(&kind);
            }
        }
        true
    }

    /// How many connections wait.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether no connection waits.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{DuplexStream, duplex};

    use super::*;

    /// cloudflare/pingora 748. The name of an application that is gone must not stay.
    #[tokio::test]
    async fn no_way_out_leaves_an_empty_entry() {
        type Way = fn(&mut Idle<u32, DuplexStream>, Instant);
        let ways: [Way; 5] = [
            |idle, _| (0..100).for_each(|kind| drop(idle.take(&kind).unwrap())),
            |idle, _| (0..100).for_each(|_| assert!(idle.evict())),
            |idle, _| idle.limit(0),
            |idle, now| idle.tidy(now + Duration::from_secs(1), |_| true),
            |idle, now| idle.tidy(now, |_| false),
        ];
        let now = Instant::now();
        for (index, way) in ways.into_iter().enumerate() {
            let mut idle = Idle::new(1000);
            let others: Vec<_> = (0..100)
                .map(|kind| {
                    let (own, other) = duplex(1);
                    idle.put(kind, now, Connection::new(own));
                    other
                })
                .collect();
            assert_eq!(idle.kinds.len(), 100);
            way(&mut idle, now);
            assert!(idle.kinds.is_empty(), "{index}");
            assert!(idle.is_empty(), "{index}");
            drop(others);
        }
        // The application closed these, and nobody finds one.
        for way in [
            (|idle, _| assert!((0..100).all(|kind| idle.take(&kind).is_none()))) as Way,
            |idle, now| idle.tidy(now, |_| true),
        ] {
            // In one turn of a task, tokio tells only so many times what happened.
            tokio::task::yield_now().await;
            let mut idle = Idle::new(1000);
            for kind in 0..100 {
                idle.put(kind, now, Connection::new(duplex(1).0));
            }
            way(&mut idle, now);
            assert!(idle.kinds.is_empty());
        }
    }
}
