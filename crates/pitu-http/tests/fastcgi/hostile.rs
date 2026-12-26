//! Generated records, checked against shared invariants.
//!
//! The generator is seeded, so a failure repeats on every machine.

use crate::checks::{check_exchange, check_records, end, record};

const ROUNDS: usize = 30_000;

/// Marsaglia's xorshift64. Good enough to pick test cases.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }

    /// Insert, delete or replace a few bytes.
    fn damage(&mut self, input: &mut Vec<u8>) {
        const BYTES: &[u8] = b"\0\x01\x03\x06\x07\x08\t\r\n :05\xff";
        for _ in 0..self.below(3) {
            let at = self.below(input.len() + 1);
            let byte = BYTES[self.below(BYTES.len())];
            match self.below(3) {
                0 => input.insert(at, byte),
                1 if at < input.len() => drop(input.remove(at)),
                _ if at < input.len() => input[at] = byte,
                _ => {}
            }
        }
    }
}

const LINES: &[&str] = &[
    "Status: 404 Not Found",
    "Status: 200",
    "Status: 204 No Content",
    "Status: 304",
    "Status: 100 Continue",
    "status:599 My Own",
    "Content-Length: 5",
    "Content-Length: 0",
    "Content-Length: 7",
    "Content-Length: 5, 5",
    "Content-Length: x",
    "Transfer-Encoding: chunked",
    "X-Powered-By: PHP",
    "Set-Cookie: a=1",
    "Set-Cookie: b=2",
    "X-Empty:",
    " folded",
];

/// Text of a script in records of any size, with messages and padding between them.
fn answer(random: &mut Random) -> Vec<u8> {
    let mut text = String::new();
    for _ in 0..random.below(4) {
        text.push_str(LINES[random.below(LINES.len())]);
        text.push_str("\r\n");
    }
    text.push_str(["\r\n", "\r\n", "\r\n", "\n", ""][random.below(5)]);
    text.push_str(["", "hello", "hello", "hello, world"][random.below(4)]);
    let mut rest = text.as_bytes();
    let mut answer = Vec::new();
    while !rest.is_empty() {
        let (part, after) = rest.split_at(1 + random.below(rest.len()));
        rest = after;
        let mut next = record(6, part);
        next[6] = [0, 0, 3, 7][random.below(4)];
        next.resize(next.len() + usize::from(next[6]), 0);
        answer.extend(next);
        match random.below(8) {
            0 => answer.extend(record(7, b"PHP message: a mistake\n")),
            1 => answer.extend(record(6, b"")),
            _ => {}
        }
    }
    match random.below(12) {
        0 => {}
        1 => answer.extend(record(3, &[0, 0, 0, 0, 2, 0, 0, 0])),
        2 => answer.extend(record(3, &[0; 7])),
        _ => answer.extend(end()),
    }
    answer
}

/// Run `check` on generated input. Both outcomes have to be common, or the generator no
/// longer tests anything.
fn rounds(check: impl Fn(&[u8]) -> Option<bool>, start: usize) {
    let mut random = Random(0x5eed);
    let (mut accepted, mut refused) = (0, 0);
    for round in 0..ROUNDS {
        let mut input: Vec<u8> = (0..start).map(|_| random.byte()).collect();
        let mut answer = answer(&mut random);
        if round % 2 == 0 {
            random.damage(&mut answer);
        }
        input.extend(answer);
        match check(&input) {
            Some(true) => accepted += 1,
            Some(false) => refused += 1,
            None => {}
        }
    }
    assert!(accepted > ROUNDS / 20, "{accepted} accepted");
    assert!(refused > ROUNDS / 20, "{refused} refused");
}

#[test]
fn no_record_breaks_an_invariant() {
    rounds(check_records, 0);
}

#[test]
fn no_answer_breaks_an_invariant() {
    rounds(check_exchange, 4);
}
