//! Generated requests, checked against shared invariants.
//!
//! The generator is seeded, so a failure repeats on every machine.

use crate::invariants::check;

const ROUNDS: usize = 60_000;

/// Marsaglia's xorshift64. Good enough to pick test cases.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: usize) -> usize {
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
        const BYTES: &[u8] = b"\0\t\r\n ,:;/#*019afZ-\x7f\x80\xff";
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

const METHODS: &[&str] = &["GET", "GET", "POST", "POST", "OPTIONS", "CONNECT", "purge"];

const TARGETS: &[&str] = &[
    "/",
    "/",
    "/a%20b?c=d",
    "/\u{e9}?\u{e9}",
    "//example.net/",
    "/a#b",
    "*",
    "http://example.com",
    "https://example.com?x",
    "example.com:443",
    "example.com",
    "",
];

const VERSIONS: &[&str] = &[
    "HTTP/1.1", "HTTP/1.1", "HTTP/1.1", "HTTP/1.0", "HTTP/1.2", "HTTP/2.0", "http/1.1",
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
    "Transfer-Encoding: chunked, identity",
    "Transfer-Encoding : chunked",
    "Connection: close",
    "Connection: keep-alive",
    "Connection: Upgrade",
    "Upgrade: websocket",
    "Expect: 100-continue",
    "Host: example.com",
    " folded",
    "X-Empty:",
];

const BODIES: &[&str] = &[
    "",
    "hello",
    "5\r\nhello\r\n0\r\n\r\n",
    "3;a=b\r\nhel\r\n2  \r\nlo\r\n00\r\nX-T: 1\r\n\r\n",
    "ffffffffffffffff\r\nhello",
    "10000000000000005\r\nhello\r\n0\r\n\r\n",
];

/// Requests that end where they say.
const WHOLE: &[&str] = &[
    "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n",
    "\r\nGET /a HTTP/1.1\r\nHost: example.com\r\n\r\n",
    "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhello",
    "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n\
     5\r\nhello\r\n0\r\n\r\n",
    "GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n",
];

/// One to three requests, one behind the other.
pub fn requests(random: &mut Random) -> Vec<u8> {
    let mut bytes = Vec::new();
    for _ in 0..random.below(3) {
        bytes.extend_from_slice(random.pick(WHOLE).as_bytes());
    }
    if random.below(5) == 0 {
        bytes.extend_from_slice(random.pick(WHOLE).as_bytes());
        return bytes;
    }
    let method = random.pick(METHODS);
    let usual = random.below(3) > 0;
    let target = if usual { "/" } else { random.pick(TARGETS) };
    let version = if usual {
        "HTTP/1.1"
    } else {
        random.pick(VERSIONS)
    };
    let mut request = format!("{method} {target} {version}\r\n");
    if random.below(8) > 0 {
        request.push_str("Host: example.com\r\n");
    }
    for _ in 0..random.below(3) {
        request.push_str(random.pick(HEADERS));
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(random.pick(BODIES));
    bytes.extend_from_slice(request.as_bytes());
    bytes
}

/// Both outcomes have to be common, or the generator no longer tests anything.
#[test]
fn no_request_breaks_an_invariant() {
    let mut random = Random(0x5eed);
    let (mut accepted, mut refused) = (0, 0);
    for round in 0..ROUNDS {
        let mut input = requests(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        for _ in 0..2 {
            input.insert(0, u8::try_from(random.below(256)).unwrap());
        }
        match check(&input) {
            Some(true) => accepted += 1,
            Some(false) => refused += 1,
            None => {}
        }
    }
    assert!(accepted > ROUNDS / 5, "{accepted} accepted");
    assert!(refused > ROUNDS / 5, "{refused} refused");
}
