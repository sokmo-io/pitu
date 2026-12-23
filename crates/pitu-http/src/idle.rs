//! The connections of one core that wait for a request.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use tokio::io::AsyncRead;
use tokio::time::Instant;

use crate::Connection;

/// Connections without a request, by what a request needs, such as the port of
/// its application.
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

    /// The connection used last, because it is the least likely to be closed.
    /// Those that the application closed, or spoke on, are closed on the way.
    pub fn take(&mut self, kind: &K) -> Option<Connection<S>> {
        let unused = self.kinds.get_mut(kind)?;
        let mut found = None;
        while let Some((_, mut connection)) = unused.pop_back() {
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

    /// Close every connection that was not used since `limit`.
    pub fn expire(&mut self, limit: Instant) {
        let count = &mut self.count;
        self.kinds.retain(|_, unused| {
            let old = unused.partition_point(|(since, _)| *since < limit);
            unused.drain(..old);
            *count -= old;
            !unused.is_empty()
        });
    }

    /// Close the connection that was not used for the longest time. Returns whether
    /// there was one.
    pub fn evict(&mut self) -> bool {
        let first = |(kind, unused): (&K, &VecDeque<(Instant, _)>)| {
            let (since, _) = unused.front()?;
            Some((*since, kind.clone()))
        };
        let oldest = self.kinds.iter().filter_map(first);
        let Some((_, kind)) = oldest.min_by_key(|(since, _)| *since) else {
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

    /// Close every connection of one kind, such as those to an old release.
    pub fn remove(&mut self, kind: &K) {
        if let Some(unused) = self.kinds.remove(kind) {
            self.count -= unused.len();
        }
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
