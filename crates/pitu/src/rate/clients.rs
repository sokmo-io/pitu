//! A priority search tree. The root expires first. Left and right follow
//! successive bits of the key, so even a chosen set of addresses has a depth
//! bound. No second index, resize, or backlog of old deadlines.

use std::mem;
use std::sync::{Arc, Weak};

use super::{Limit, Rule};

#[derive(Debug, Default)]
pub(super) struct Clients {
    root: Link,
    len: usize,
}

type Link = Option<Box<Node>>;

#[derive(Debug)]
struct Node {
    entry: Entry,
    children: [Link; 2],
}

#[derive(Debug)]
struct Entry {
    key: u128,
    expires: u128,
    slack: u64,
    _place: Weak<Limit>,
}

impl Entry {
    fn finish(&self, rule: &Rule) -> u128 {
        self.expires * u128::from(rule.rate().requests) - u128::from(self.slack)
    }
}

fn branch(key: u128, depth: u32) -> usize {
    usize::from(key.rotate_right(depth) & 1 != 0)
}

impl Clients {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn get(&self, rule: &Rule, key: u128) -> Option<u128> {
        self.find(key).map(|entry| entry.finish(rule))
    }

    pub(super) fn keep_until(&mut self, rule: &Rule, key: u128, until: u128) {
        if let Some(entry) = self.find(key) {
            if entry.expires < until {
                self.set(rule, key, entry.finish(rule), until);
            }
        }
    }

    fn find(&self, key: u128) -> Option<&Entry> {
        let mut next = &self.root;
        for depth in 0..=128 {
            let node = next.as_ref()?;
            if node.entry.key == key {
                return Some(&node.entry);
            }
            next = &node.children[branch(key, depth)];
        }
        None
    }

    pub(super) fn set(&mut self, rule: &Rule, key: u128, finish: u128, expires: u128) {
        let mut next = &mut self.root;
        let mut depth = 0;
        while let Some(node) = next.as_ref() {
            if node.entry.key == key {
                break;
            }
            let Some(node) = next else { break };
            next = &mut node.children[branch(key, depth)];
            depth += 1;
        }
        // Expiry exceeds the exact deadline only by rounding or a retry
        // hold. Even 3,601 seconds at 1,000,000 requests fit in 64 bits
        // after scaling. This leaves one word for the rule in a 64-byte node.
        let difference = expires * u128::from(rule.rate().requests) - finish;
        let slack = u64::try_from(difference).unwrap_or(u64::MAX);
        // Reinsert the changed key by its own bits. It need not belong
        // on the side from which its replacement was promoted.
        let mut slot = if let Some(mut slot) = remove(next) {
            slot.entry.expires = expires;
            slot.entry.slack = slack;
            slot
        } else {
            self.len += 1;
            Box::new(Node {
                entry: Entry {
                    key,
                    expires,
                    slack,
                    _place: Arc::downgrade(&rule.0),
                },
                children: [None, None],
            })
        };
        let mut next = &mut self.root;
        let mut depth = 0;
        while let Some(node) = next {
            if slot.entry.expires < node.entry.expires {
                mem::swap(&mut slot.entry, &mut node.entry);
            }
            next = &mut node.children[branch(slot.entry.key, depth)];
            depth += 1;
        }
        *next = Some(slot);
    }

    // Most requests only check the root. Keep that check in the caller.
    #[inline]
    pub(super) fn expire_one(&mut self, now: u128) -> Option<u128> {
        let expires = self.root.as_ref()?.entry.expires;
        if expires > now {
            return None;
        }
        remove(&mut self.root);
        self.len -= 1;
        Some(expires)
    }
}

// Fill the hole with the earlier child until the hole is a leaf.
fn remove(mut next: &mut Link) -> Link {
    loop {
        let index = match &next.as_ref()?.children {
            [None, None] => return next.take(),
            [Some(_), None] => 0,
            [None, Some(_)] => 1,
            [Some(a), Some(b)] => usize::from(a.entry.expires > b.entry.expires),
        };
        let node = next.as_mut()?;
        let child = node.children[index].as_mut()?;
        mem::swap(&mut node.entry, &mut child.entry);
        next = &mut node.children[index];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn bytes_per_client_including_both_links() {
        assert_eq!(size_of::<Rule>(), size_of::<usize>());
        assert_eq!(size_of::<Node>(), 64);
        assert_eq!(size_of::<Clients>(), 2 * size_of::<usize>());
    }

    #[test]
    fn changing_and_expiring_clients_matches_a_map_even_with_long_common_prefixes() {
        let rule = Rule::new(crate::config::Rate {
            requests: 1,
            per_seconds: 1,
            burst: 0,
        });
        let mut seed = 73_u64;
        let mut clients = Clients::default();
        let mut model = BTreeMap::new();
        for time in 0..5000_u128 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let key = u128::from(seed >> 56) << 120;
            let expiry = time + u128::from(seed % 500);
            clients.set(&rule, key, time, expiry);
            model.insert(key, (time, expiry));
            model.retain(|_, (_, expiry)| *expiry > time);
            while clients.expire_one(time).is_some() {}
            assert_eq!(clients.len(), model.len());
            for (&key, &(finish, _)) in &model {
                assert_eq!(clients.get(&rule, key), Some(finish));
            }
        }
        while clients.expire_one(u128::MAX).is_some() {}
        assert!(clients.root.is_none());
    }
}
