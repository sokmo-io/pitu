//! Connection IDs that tell the receiving thread which core has the connection.
//!
//! An ID has five bytes that look random, the core, and a mark by which Pitu knows its
//! own IDs. The core and the mark are hidden with a keyed hash of the first five
//! bytes, so nobody else can tell which IDs belong together. RFC 9000, section 5.1,
//! asks for that.

use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use quinn::{ConnectionId, ConnectionIdGenerator};

/// The bytes of an ID.
pub(crate) const LENGTH: usize = 8;
const NONCE: usize = 5;

/// The keys of one process. They exist only in memory.
#[derive(Debug, Default)]
pub(crate) struct Keys {
    nonce: RandomState,
    mask: RandomState,
}

impl Keys {
    /// The core in an ID. `None` means that somebody else chose the ID, as a client
    /// does for its first packets.
    pub fn core(&self, id: &[u8]) -> Option<u8> {
        let id = <[u8; LENGTH]>::try_from(id).ok()?;
        let [core, mark @ ..] = self.hidden(id);
        (mark == [0; 2]).then_some(core)
    }

    fn id(&self, core: u8, number: u64) -> [u8; LENGTH] {
        let mut id = [0; LENGTH];
        let nonce = self.nonce.hash_one((core, number)).to_ne_bytes();
        id[..NONCE].copy_from_slice(&nonce[..NONCE]);
        id[NONCE] = core;
        let hidden = self.hidden(id);
        id[NONCE..].copy_from_slice(&hidden);
        id
    }

    /// The last bytes of an ID, hidden or shown.
    fn hidden(&self, id: [u8; LENGTH]) -> [u8; LENGTH - NONCE] {
        let mask = self.mask.hash_one(&id[..NONCE]).to_ne_bytes();
        std::array::from_fn(|at| id[NONCE + at] ^ mask[at])
    }
}

/// Makes the IDs for the connections of one core.
pub(crate) struct Ids {
    pub keys: Arc<Keys>,
    pub core: u8,
    pub made: u64,
}

impl ConnectionIdGenerator for Ids {
    fn generate_cid(&mut self) -> ConnectionId {
        self.made += 1;
        ConnectionId::new(&self.keys.id(self.core, self.made))
    }

    fn cid_len(&self) -> usize {
        LENGTH
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn an_id_leads_to_its_core() {
        let keys = Keys::default();
        let mut seen = HashSet::new();
        for core in [0, 1, 7, 255] {
            for number in 0..10_000 {
                let id = keys.id(core, number);
                assert_eq!(keys.core(&id), Some(core));
                assert!(seen.insert(id), "an ID came twice");
            }
        }
    }

    #[test]
    fn other_ids_have_no_core() {
        let (keys, others) = (Keys::default(), Keys::default());
        assert_eq!(keys.core(&[]), None);
        assert_eq!(keys.core(&[0; 20]), None);
        // About one of 65,536 looks like an own one. It goes to one core too.
        let own = |number: &u64| keys.core(&others.id(0, *number)).is_some();
        assert!((0..100_000).filter(own).count() < 20);
    }

    #[test]
    fn the_bytes_do_not_show_the_core() {
        // Each value of the byte with the core comes about 100 times for one core.
        let keys = Keys::default();
        let mut counts = [0; 256];
        for number in 0..25_600 {
            counts[usize::from(keys.id(3, number)[NONCE])] += 1;
        }
        assert!(
            counts.iter().all(|count| (40..200).contains(count)),
            "{counts:?}"
        );
    }
}
