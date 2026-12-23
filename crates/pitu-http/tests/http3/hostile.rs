//! Seeded inputs that are nearly right.

use pitu_http::http3::frame::{write_data, write_headers};
use pitu_http::http3::qpack::Section;
use pitu_http::http3::varint;

use crate::invariants::{check_fields, check_one_way, check_request};

const ROUNDS: usize = 40_000;

/// Marsaglia's xorshift64. Good enough to pick test cases.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    fn pick<T: Copy>(&mut self, options: &[T]) -> T {
        options[self.below(options.len())]
    }

    fn bytes(&mut self, most: usize) -> Vec<u8> {
        let length = self.below(most + 1);
        (0..length).map(|_| self.byte()).collect()
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }

    /// Insert, delete or replace a few bytes.
    fn damage(&mut self, input: &mut Vec<u8>) {
        for _ in 0..self.below(4) {
            let at = self.below(input.len() + 1);
            let byte = self.byte();
            match self.below(3) {
                0 => input.insert(at, byte),
                1 if at < input.len() => drop(input.remove(at)),
                _ if at < input.len() => input[at] = byte,
                _ => {}
            }
        }
    }
}

/// Every check has to accept and refuse a good part of the inputs. Otherwise the
/// generator no longer tests anything.
fn rounds(check: impl Fn(&[u8]) -> bool, mut generate: impl FnMut(&mut Random) -> Vec<u8>) {
    let mut random = Random(0x5eed);
    let mut accepted = 0;
    for round in 0..ROUNDS {
        let mut input = generate(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        accepted += usize::from(check(&input));
    }
    let good_part = ROUNDS / 20..ROUNDS - ROUNDS / 20;
    assert!(good_part.contains(&accepted), "{accepted} accepted");
}

fn frame(kind: u64, payload: &[u8], out: &mut Vec<u8>) {
    varint::write(kind, out);
    varint::write(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

/// Something that everybody has to ignore.
fn unknown(random: &mut Random, out: &mut Vec<u8>) {
    let kind = 0x21 + 0x1f * random.below(1_000) as u64;
    frame(kind, &random.bytes(12), out);
}

#[test]
fn no_request_stream_breaks_an_invariant() {
    rounds(check_request, |random| {
        let mut input = Vec::new();
        for part in 0..random.below(7) {
            match (part, random.below(8)) {
                (_, 0) => unknown(random, &mut input),
                (0, _) | (_, 1) => write_headers(&random.bytes(40), &mut input),
                (_, 2) => frame(random.below(16) as u64, &random.bytes(4), &mut input),
                _ => {
                    let data = random.bytes(80);
                    write_data(data.len(), &mut input);
                    input.extend_from_slice(&data);
                }
            }
        }
        input
    });
}

#[test]
fn no_one_way_stream_breaks_an_invariant() {
    rounds(check_one_way, |random| {
        let mut input = Vec::new();
        let kind = random.pick(&[0, 0, 0, 0, 0, 1, 2, 3, 0x21]);
        varint::write(kind, &mut input);
        match kind {
            0 => {
                let mut settings = Vec::new();
                for _ in 0..random.below(4) {
                    let number = random.pick(&[0x01, 0x04, 0x06, 0x07, 0x08, 0x21, 0x33]);
                    varint::write(number, &mut settings);
                    varint::write(random.below(100_000) as u64, &mut settings);
                }
                frame(0x04, &settings, &mut input);
                for _ in 0..random.below(4) {
                    let mut number = Vec::new();
                    varint::write(random.below(100) as u64, &mut number);
                    match random.below(8) {
                        0 => frame(0x07, &number, &mut input),
                        1 => frame(0x0d, &number, &mut input),
                        2 => frame(0x03, &number, &mut input),
                        _ => unknown(random, &mut input),
                    }
                }
            }
            2 => input.extend(std::iter::repeat_n(0x20, random.below(9))),
            3 => {
                for _ in 0..random.below(9) {
                    input.extend_from_slice(random.pick(&[&[0x41][..], &[0x7f, 0x80, 0x01]]));
                }
            }
            _ => input.extend(random.bytes(20)),
        }
        input
    });
}

#[test]
fn no_packed_headers_break_an_invariant() {
    rounds(check_fields, |random| {
        let mut input = Vec::new();
        let mut section = Section::new(&mut input);
        for _ in 0..random.below(8) {
            let own = random.bytes(12);
            let names = [
                &b":method"[..],
                b":path",
                b"accept",
                b"cookie",
                b"x-own",
                &own,
            ];
            let name = random.pick(&names);
            let own = random.bytes(12);
            let value = random.pick(&[&b"GET"[..], b"/", b"*/*", b"text/html", b"", &own]);
            section.field(name, value, random.below(4) == 0);
        }
        input
    });
}
