//! Allowances for clients that found no place in the table.
//!
//! One allowance for all of them would let a single network with many
//! addresses use up what everybody else needs. So each wider network falls
//! into one of a fixed number of allowances, and mostly meets itself there.

use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;

const PARTS: usize = 1 << u8::BITS;

#[derive(Debug, Default)]
pub(super) struct Shared {
    // Nobody can choose a network that falls together with another one.
    order: RandomState,
    // 4 KiB, made when the first client of this rule finds no place.
    parts: Option<Box<[u128; PARTS]>>,
}

impl Shared {
    fn part(&self, address: IpAddr) -> usize {
        let network = match address {
            IpAddr::V4(ip) => u64::from(ip.to_bits() >> 8),
            IpAddr::V6(ip) => 1 << 63 | (ip.to_bits() >> 80) as u64,
        };
        // Eight bits of the hash name one of 256 parts.
        usize::from(self.order.hash_one(network).to_be_bytes()[0])
    }

    pub(super) fn get(&self, address: IpAddr) -> u128 {
        let parts = self.parts.as_deref();
        parts.map_or(0, |parts| parts[self.part(address)])
    }

    pub(super) fn set(&mut self, address: IpAddr, finish: u128) {
        let part = self.part(address);
        self.parts.get_or_insert_with(|| Box::new([0; PARTS]))[part] = finish;
    }
}
