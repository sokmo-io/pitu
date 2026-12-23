//! Generated answers, checked against shared invariants.
//!
//! The generator is seeded, so a failure repeats on every machine.

use std::fmt::Write;

use crate::invariants::{check_chunked, check_connection, check_head};

const ROUNDS: usize = 40_000;

/// Marsaglia's xorshift64. Good enough to pick test cases.
pub struct Random(pub u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    fn pick<'a>(&mut self, options: &[&'a str]) -> &'a str {
        options[self.below(options.len())]
    }

    /// Insert, delete or replace a few bytes.
    pub fn damage(&mut self, input: &mut Vec<u8>) {
        const BYTES: &[u8] = b"\0\t\r\n ,:;/019afZ-\x7f\x80\xff";
        for _ in 0..self.below(4) {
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

const STATUS_LINES: &[&str] = &[
    "HTTP/1.1 200 OK",
    "HTTP/1.1 200 OK",
    "HTTP/1.1 200",
    "HTTP/1.1 204 No Content",
    "HTTP/1.1 304 Not Modified",
    "HTTP/1.0 200 OK",
    "HTTP/1.1 101 Switching Protocols",
    "HTTP/1.1 100 Continue",
    "HTTP/1.1 599 My\tOwn \u{e9}",
    "HTTP/2 200",
];

const HEADERS: &[&str] = &[
    "Content-Length: 5",
    "Content-Length: 5",
    "Content-Length: 0",
    "content-length:5, 5",
    "Content-Length: 6",
    "Content-Length: +5",
    "Content-Length: 18446744073709551616",
    "Transfer-Encoding: chunked",
    "Transfer-Encoding: chunked",
    "Transfer-Encoding: gzip, chunked",
    "Transfer-Encoding : chunked",
    "Connection: close",
    "Connection: keep-alive",
    "Connection: upgrade",
    "Upgrade: websocket",
    "Upgrade: h2c",
    " folded",
    "X-Empty:",
    "Set-Cookie: a=1",
    "Set-Cookie: b=2",
];

const BODIES: &[&str] = &[
    "",
    "hello",
    "hello",
    "5\r\nhello\r\n0\r\n\r\n",
    "5\r\nhello\r\n0\r\n\r\n",
    "3;a=b\r\nhel\r\n2  \r\nlo\r\n00\r\nX-T: 1\r\n\r\n",
    "5\r\nhello\r\n0\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
    "helloHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
    "ffffffffffffffff\r\nhello",
    "10000000000000005\r\nhello\r\n0\r\n\r\n",
];

/// Answers that end where they say.
const WHOLE: &[&str] = &[
    "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
    "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 5\r\n\r\nhello",
    "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n",
];

pub fn answer(random: &mut Random) -> Vec<u8> {
    let mut answer = String::new();
    if random.below(6) == 0 {
        answer.push_str("HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n");
    }
    answer.push_str(random.pick(STATUS_LINES));
    answer.push_str("\r\n");
    for _ in 0..random.below(4) {
        answer.push_str(random.pick(HEADERS));
        answer.push_str("\r\n");
    }
    answer.push_str("\r\n");
    answer.push_str(random.pick(BODIES));
    answer.into_bytes()
}

/// Run `check` on generated input. Both outcomes have to be common, or the
/// generator no longer tests anything.
fn rounds(check: impl Fn(&[u8]) -> Option<bool>, mut generate: impl FnMut(&mut Random) -> Vec<u8>) {
    let mut random = Random(0x5eed);
    let (mut accepted, mut refused) = (0, 0);
    for round in 0..ROUNDS {
        let mut input = generate(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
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
fn no_head_breaks_an_invariant() {
    rounds(check_head, answer);
}

#[test]
fn no_chunked_body_breaks_an_invariant() {
    rounds(check_chunked, |random| {
        let mut body = String::new();
        for _ in 0..random.below(4) {
            let size = random.below(20);
            let line = ["", ";a", " ", " \t ;b=\"c\""][random.below(4)];
            if size > 0 {
                let data = "z".repeat(size);
                write!(body, "{size:x}{line}\r\n{data}\r\n").unwrap();
            }
        }
        body.push_str(random.pick(&["0\r\n", "000;x\r\n", ""]));
        body.push_str(random.pick(&["\r\n", "A: b\r\nC:\r\n\r\n", "A b\r\n\r\n"]));
        body.push_str(random.pick(&["", "more"]));
        body.into_bytes()
    });
}

#[test]
fn no_connection_breaks_an_invariant() {
    rounds(check_connection, |random| {
        let mut input: Vec<u8> = (0..4)
            .map(|_| u8::try_from(random.below(256)).unwrap())
            .collect();
        let whole = random.below(3) > 0;
        input.extend(if whole {
            random.pick(WHOLE).into()
        } else {
            answer(random)
        });
        input
    });
}
