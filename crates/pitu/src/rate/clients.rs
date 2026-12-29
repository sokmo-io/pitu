//! A priority search tree. The root expires first. Left and right follow
//! successive bits of the key, so even a chosen set of addresses has a depth
//! bound. No second index, resize, or backlog of old deadlines.

use std::mem;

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
    finish: u128,
    expires: u128,
}

fn branch(key: u128, depth: u32) -> usize {
    usize::from(key.rotate_right(depth) & 1 != 0)
}

impl Clients {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn get(&self, key: u128) -> Option<u128> {
        self.find(key).map(|entry| entry.finish)
    }

    pub(super) fn keep_until(&mut self, key: u128, until: u128) {
        if let Some(entry) = self.find(key) {
            if entry.expires < until {
                self.set(key, entry.finish, until);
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

    pub(super) fn set(&mut self, key: u128, finish: u128, expires: u128) {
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
        let mut entry = Entry {
            key,
            finish,
            expires,
        };
        // Reinsert the changed key by its own bits. It need not belong
        // on the side from which its replacement was promoted.
        let reuse = remove(next);
        let mut next = &mut self.root;
        let mut depth = 0;
        while let Some(node) = next {
            if entry.expires < node.entry.expires {
                mem::swap(&mut entry, &mut node.entry);
            }
            next = &mut node.children[branch(entry.key, depth)];
            depth += 1;
        }
        *next = Some(if let Some(mut slot) = reuse {
            slot.entry = entry;
            slot
        } else {
            self.len += 1;
            Box::new(Node {
                entry,
                children: [None, None],
            })
        });
    }

    pub(super) fn expire_one(&mut self, now: u128) -> bool {
        if self
            .root
            .as_ref()
            .is_none_or(|node| node.entry.expires > now)
        {
            return false;
        }
        remove(&mut self.root);
        self.len -= 1;
        true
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
        assert_eq!(size_of::<Node>(), 64);
        assert_eq!(size_of::<Clients>(), 2 * size_of::<usize>());
    }

    #[test]
    fn changing_and_expiring_clients_matches_a_map_even_with_long_common_prefixes() {
        let mut seed = 73_u64;
        let mut clients = Clients::default();
        let mut model = BTreeMap::new();
        for time in 0..5000_u128 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let key = u128::from(seed >> 56) << 120;
            let expiry = time + u128::from(seed % 500);
            clients.set(key, time, expiry);
            model.insert(key, (time, expiry));
            model.retain(|_, (_, expiry)| *expiry > time);
            while clients.expire_one(time) {}
            assert_eq!(clients.len(), model.len());
            for (&key, &(finish, _)) in &model {
                assert_eq!(clients.get(key), Some(finish));
            }
        }
        while clients.expire_one(u128::MAX) {}
        assert!(clients.root.is_none());
    }
}
