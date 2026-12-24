//! Generated header blocks and frames, checked against shared invariants.
//!
//! The generator is seeded, so a failure repeats on every machine.

use pitu_http::fields::{huffman, integer, text};
use pitu_http::http2::frame::{flag, kind};

use crate::invariants::{check_frames, check_hpack, plain_huffman, write_any};

const ROUNDS: usize = 10_000;

/// Marsaglia's xorshift64. Good enough to pick test cases.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    pub fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }

    pub fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.below(most + 1)).map(|_| self.byte()).collect()
    }

    /// Insert, delete or replace a few bytes.
    pub fn damage(&mut self, input: &mut Vec<u8>) {
        for _ in 0..self.below(4) {
            let at = self.below(input.len() + 1);
            match self.below(3) {
                0 => input.insert(at, self.byte()),
                1 if at < input.len() => drop(input.remove(at)),
                _ if at < input.len() => input[at] = self.byte(),
                _ => {}
            }
        }
    }

    /// One header in any form, mostly a valid one.
    pub fn header(&mut self, block: &mut Vec<u8>) {
        const TEXTS: &[&[u8]] = &[
            b"",
            b"a",
            b"vary",
            b"x-name",
            b"no-cache",
            b"text/html",
            b"\0",
        ];
        let first = [0x80, 0x80, 0x80, 0x40, 0x40, 0x40, 0x10, 0][self.below(8)];
        let prefix = match first {
            0x80 => 7,
            0x40 => 6,
            _ => 4,
        };
        let is_new = first != 0x80 && self.below(2) == 0;
        let index = if is_new { 0 } else { 1 + self.below(70) };
        integer::write(block, first, prefix, index as u64);
        for _ in 0..usize::from(first != 0x80) + usize::from(is_new) {
            if self.below(8) == 0 {
                text::write(block, 0, 7, &self.bytes(60));
            } else {
                text::write(block, 0, 7, TEXTS[self.below(TEXTS.len())]);
            }
        }
    }

    pub fn header_block(&mut self) -> Vec<u8> {
        let mut block = Vec::new();
        for _ in 0..[0, 0, 0, 0, 1, 2, 3][self.below(7)] {
            let size = [0, 40, 100, 4096, 4097][self.below(5)];
            integer::write(&mut block, 0x20, 5, size);
        }
        for _ in 0..self.below(12) {
            self.header(&mut block);
        }
        block
    }
}

#[test]
fn generated_header_blocks() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..ROUNDS {
        let mut input = vec![random.byte()];
        for _ in 0..random.below(12) {
            let mut block = random.header_block();
            if random.below(16) == 0 {
                random.damage(&mut block);
            }
            block.truncate(255);
            input.push(u8::try_from(block.len()).unwrap());
            input.extend(block);
        }
        check_hpack(&input);
        random.damage(&mut input);
        check_hpack(&input);
    }
}

#[test]
fn generated_huffman_texts() {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for _ in 0..ROUNDS {
        let mut packed = Vec::new();
        huffman::write(&mut packed, &random.bytes(12));
        random.damage(&mut packed);
        let mut text = Vec::new();
        let read = huffman::read(&packed, &mut text).ok().map(|()| text);
        assert_eq!(read, plain_huffman(&packed), "{packed:x?}");
    }
}

#[test]
fn generated_frames() {
    const KINDS: &[u8] = &[0, 0, 1, 1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 9, 9, 16, 77];
    let mut random = Random(0xd1b5_4a32_d192_ed03);
    for _ in 0..4 * ROUNDS {
        let mut input = random.bytes(0);
        input.extend((0..4).map(|_| random.byte()));
        let mut open = None;
        for _ in 0..random.below(12) {
            let kind = KINDS[random.below(KINDS.len())];
            // Mostly what a client would do.
            let is_usual = random.below(16) > 0;
            let kind = match open {
                Some(_) if is_usual => kind::CONTINUATION,
                None if is_usual && matches!(kind, 5 | 9) => kind::DATA,
                _ => kind,
            };
            let stream = match kind {
                kind::CONTINUATION if is_usual => open.unwrap_or(1),
                0..=3 if is_usual => 1 + random.below(9),
                4 | 6 | 7 | 16 if is_usual => 0,
                _ => random.below(3),
            };
            let flags = [0, 0, flag::END_HEADERS, 0x5, 0x8, 0xc, 0x2d][random.below(7)];
            let length = match kind {
                2 if is_usual => 5,
                3 | 8 if is_usual => 4,
                4 if is_usual && flags & flag::ACK != 0 => 0,
                4 if is_usual => 6 * random.below(4),
                6 | 7 if is_usual => 8,
                _ => random.below(20),
            };
            let mut payload: Vec<u8> = (0..length).map(|_| random.byte()).collect();
            // A small padding, a small number of a setting.
            for byte in payload.iter_mut().take(3) {
                *byte %= if is_usual { 8 } else { 255 };
            }
            let stream = u32::try_from(stream).unwrap();
            write_any(&mut input, kind, flags, stream, &payload);
            let is_block = matches!(kind, kind::HEADERS | kind::CONTINUATION);
            if is_block {
                let goes_on = flags & flag::END_HEADERS == 0;
                open = goes_on.then_some(usize::try_from(stream).unwrap());
            }
        }
        check_frames(&input);
        random.damage(&mut input);
        check_frames(&input);
    }
}

/// Any steps of a visitor, most of them sensible.
#[test]
fn whole_connections() {
    for seed in 1..=if cfg!(debug_assertions) {
        4_000
    } else {
        40_000
    } {
        let mut random = Random(seed);
        let length = 1 + random.below(300);
        // Each input likes some steps more than others.
        let (most, together) = (1 + random.below(127), random.below(4));
        let steps: Vec<u8> = (0..length)
            .map(|_| {
                let is_any = random.below(3) == 0;
                let step = random.below(if is_any { 128 } else { most });
                let is_together = random.below(4) < together;
                u8::try_from(step).unwrap() | if is_together { 0x80 } else { 0 }
            })
            .collect();
        let checked = std::panic::catch_unwind(|| crate::whole::check(&steps));
        assert!(checked.is_ok(), "seed {seed}: {steps:?}");
    }
}
