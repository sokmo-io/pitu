//! Generated requests and configurations, checked against shared invariants.
//!
//! The generator is seeded, so a failure repeats on every machine.

mod invariants;
mod issue;

use invariants::file::check_file;
use invariants::{check_certificate, check_config, check_request, check_visitor};
use pitu::request::MOST_HEADERS;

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

    fn pick<'a>(&mut self, options: &[&'a str]) -> &'a str {
        options[self.below(options.len())]
    }

    /// Insert, delete or replace a few bytes.
    fn damage(&mut self, input: &mut Vec<u8>) {
        const BYTES: &[u8] = b"\0\t\r\n ,.:;=@/\\%*+-_\"'[]{}#?0a\x7f\x80\xc3\xff";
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

const HOSTS: &[&str] = &[
    "example.com",
    "example.com",
    "EXAMPLE.org",
    "shop.example.com",
    "www.example.com",
    "example.com.",
    "example.com:443",
    "example.com:0",
    "www.shop.example.com",
    "example.net",
    "example.com@shop.example.com",
    "example.com,shop.example.com",
    "[::1]:443",
    "",
];

const HEADERS: &[(&str, &[&str])] = &[
    ("Host", HOSTS),
    (
        "Content-Length",
        &[
            "0",
            "5",
            "5, 5",
            "+5",
            "",
            "67108864",
            "67108865",
            "18446744073709551615",
            "99999999999999999999",
        ],
    ),
    (
        "Transfer-Encoding",
        &[
            "chunked",
            "CHUNKED",
            "gzip, chunked",
            "identity",
            "chunked\t",
        ],
    ),
    (
        "Connection",
        &[
            "close",
            "Host",
            "x-forwarded-for, te",
            "cf-connecting-ip, x-forwarded-proto",
            "content-length",
            "cookie",
            ",,",
            "Upgrade",
            "close, upgrade",
        ],
    ),
    ("Upgrade", &["websocket", "h2c", "websocket, h2c"]),
    ("Expect", &["100-continue", "a"]),
    ("Cookie", &["a=1", "b=2"]),
    (
        "X-Forwarded-For",
        &[
            "203.0.113.9",
            "192.0.2.1, 203.0.113.9",
            "203.0.113.9, 10.0.0.2",
            "10.0.0.9, 10.0.0.2",
            "203.0.113.9:80,, [2001:db8:f::1]:443",
            "[2001:db8::9]:443",
            "::ffff:203.0.113.9",
            "unknown",
            "",
        ],
    ),
    (
        "CF-Connecting-IP",
        &["203.0.113.9", "2001:db8::9", "203.0.113.9, 192.0.2.1", ""],
    ),
    (
        "X-Forwarded-Proto",
        &["https", "http", "HTTPS", "https, http"],
    ),
    ("X_Forwarded_Proto", &["http"]),
    ("X-Forwarded-Prefix", &["/admin"]),
    ("Forwarded", &["for=203.0.113.9", "for=\"\\\""]),
    ("X-Real-Ip", &["203.0.113.9"]),
    ("CF_Connecting-IP", &["203.0.113.9"]),
    ("Accept", &["text/html"]),
];

fn request(random: &mut Random) -> Vec<u8> {
    let method = random.pick(&["GET", "GET", "POST", "OPTIONS", "CONNECT"]);
    let version = random.pick(&["HTTP/1.1", "HTTP/1.1", "HTTP/1.0", "HTTP/2"]);
    let host = random.pick(HOSTS);
    let path = random.pick(&["/", "/a?b=c", "//example.net", "?a", "*", ""]);
    let target = match random.below(4) {
        0 => format!("https://{host}{path}"),
        _ => path.to_owned(),
    };
    let mut lines = vec![format!("{method} {target} {version}")];
    if random.below(8) > 0 {
        lines.push(format!("Host:{host}"));
    }
    for _ in 0..random.below(5) {
        let (name, values) = HEADERS[random.below(HEADERS.len())];
        lines.push(format!("{name}:{}", random.pick(values)));
    }
    lines.join("\n").into_bytes()
}

#[test]
fn no_request_breaks_an_invariant() {
    let mut random = Random(0x5eed);
    let (mut accepted, mut refused) = (0, 0);
    for round in 0..ROUNDS {
        let mut input = request(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        match check_request(&input) {
            Some(true) => accepted += 1,
            Some(false) => refused += 1,
            None => {}
        }
    }
    // Otherwise the generator no longer tests anything.
    assert!(accepted > ROUNDS / 20, "{accepted} accepted");
    assert!(refused > ROUNDS / 20, "{refused} refused");
}

/// A path of a few parts that mean something, and conditions about the file.
fn request_for_a_file(random: &mut Random) -> Vec<u8> {
    let size = random.pick(&["0", "1", "1000", "18446744073709551615"]);
    let method = random.pick(&["GET", "GET", "GET", "HEAD", "POST"]);
    let mut path = String::new();
    for _ in 0..random.below(4) {
        path += random.pick(&[
            "a/",
            "a/",
            "storage/",
            "storage/",
            ".well-known/",
            "build/assets/",
            "%61%25/",
            "b.d/",
            "../",
            "/",
            ".git/",
            "%2e%2E/",
            "%2f",
            "%5C",
            "%00",
            "%",
        ]);
    }
    path += random.pick(&[
        "b.css",
        "b.css",
        "photo",
        "app-BkX3f9aZ.js",
        "%2Etxt",
        "a%2Etxt",
        "a.PhP",
        "a.phar",
        "",
    ]);
    // Exercise the exclusions often enough on a path that would otherwise qualify.
    let path = if random.below(4) == 0 {
        "build/assets/app-BkX3f9aZ.js"
    } else {
        &path
    };
    let status = random.pick(&["200", "200", "206", "304", "404", "101"]);
    let mut text = format!("{size} 784111777 {status}\n{method} /{path} HTTP/1.1");
    for _ in 0..random.below(3) {
        text += random.pick(&[
            "\nCache-Control:private",
            "\nCache-Control:",
            "\nSet-Cookie:a=1",
            "\nExpires:0",
            "\nPragma:",
            "\nContent-Type:Text/HTML ; charset=utf-8",
            "\nContent-Type:APPLICATION/XHTML+XML",
            "\nContent-Type:text/javascript",
        ]);
    }
    for _ in 0..random.below(4) {
        text += "\n";
        text += random.pick(&[
            "Range:",
            "Range:bytes=",
            "If-None-Match:",
            "If-Match:",
            "If-Range:",
        ]);
        text += random.pick(&[
            "0-",
            "5-9",
            "-5",
            "9-5",
            "-0",
            "0-18446744073709551615",
            "*",
            "\"a\"",
        ]);
    }
    text.into_bytes()
}

#[test]
fn a_hashed_file_in_the_fuzz_seeds_reaches_the_invariants() {
    let seed = include_bytes!("../../../fuzz/seeds/file/range");
    assert_eq!(check_file(seed), Some(true));
}

#[test]
fn no_request_for_a_file_breaks_an_invariant() {
    let mut random = Random(0x5eed);
    let (mut files, mut others) = (0, 0);
    for round in 0..ROUNDS {
        let mut input = request_for_a_file(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        match check_file(&input) {
            Some(true) => files += 1,
            Some(false) => others += 1,
            None => {}
        }
    }
    assert!(files > ROUNDS / 20, "{files} for a file");
    assert!(others > ROUNDS / 20, "{others} for the application");
}

#[test]
fn no_claim_about_a_visitor_breaks_an_invariant() {
    let mut random = Random(0x5eed);
    let (mut named, mut unnamed) = (0, 0);
    let claims: Vec<_> = HEADERS
        .iter()
        .filter(|(name, _)| ["X-Forwarded-For", "CF-Connecting-IP"].contains(name))
        .collect();
    for round in 0..ROUNDS {
        let mut input = request(&mut random);
        let (name, values) = claims[random.below(claims.len())];
        input.extend(format!("\n{name}:{}", random.pick(values)).bytes());
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        match check_visitor(&input) {
            Some(true) => named += 1,
            Some(false) => unnamed += 1,
            None => {}
        }
    }
    assert!(named > ROUNDS / 50, "{named} named");
    assert!(unnamed > ROUNDS / 50, "{unnamed} unnamed");
}

/// Found by fuzzing. Pitu adds headers of its own to a request that already has
/// as many as it takes.
#[test]
fn a_request_with_the_most_headers_keeps_the_invariants() {
    let with = |headers: usize| {
        let more = "\nX-A:1".repeat(headers - 1);
        check_request(format!("GET / HTTP/1.1\nHost:example.com{more}").as_bytes())
    };
    assert_eq!(with(MOST_HEADERS), Some(true));
    assert_eq!(with(MOST_HEADERS + 1), Some(false));
}

#[test]
fn no_certificate_breaks_an_invariant() {
    let (certificate, _, _) = issue::issue(&issue::KINDS[0], &["example.com"]);
    assert!(check_certificate(&certificate));
    let mut random = Random(0x5eed);
    let mut accepted = 0;
    for _ in 0..ROUNDS {
        let mut input = certificate.clone();
        random.damage(&mut input);
        accepted += usize::from(check_certificate(&input));
    }
    assert!((1..ROUNDS).contains(&accepted), "{accepted} accepted");
}

#[test]
fn no_configuration_breaks_an_invariant() {
    let example = include_str!("../../../examples/pitu.toml");
    let mut random = Random(0x5eed);
    let mut accepted = 0;
    for _ in 0..ROUNDS / 4 {
        let mut input = example.as_bytes().to_vec();
        random.damage(&mut input);
        if let Ok(input) = String::from_utf8(input) {
            accepted += usize::from(check_config(&input));
        }
    }
    assert!((1..ROUNDS / 4).contains(&accepted), "{accepted} accepted");
}

#[test]
fn no_path_spelling_breaks_a_rule() {
    let mut random = Random(0x17);
    for _ in 0..ROUNDS {
        let mut path = random
            .pick(&[
                "/a",
                "/%61",
                "/a/",
                "/",
                "//",
                "/a%5c",
                "/a/up",
                "/index.php/a/up",
                "//x/a/up",
            ])
            .as_bytes()
            .to_vec();
        for _ in 0..random.below(6) {
            path.extend(
                random
                    .pick(&["a", "/b", "%00", ".", "..", "%2E", "%2f", "\\", "%25", "//"])
                    .as_bytes(),
            );
        }
        random.damage(&mut path);
        invariants::paths::check_path(&path);
    }
}

#[test]
fn accept_encoding_never_overrides_a_refusal() {
    let mut random = Random(0xcafe_f00d);
    for _ in 0..ROUNDS {
        let mut input = random
            .pick(&[
                "gzip",
                "*,gzip;q=0",
                "ZSTD;Q=0, *",
                "zstd;q=0.999\ngzip;q=1",
                "gzip;q=0.1, zstd;q=0.100",
                "br\nx-gzip;Q=1.000",
                "gzip, *;Q=0",
                "identity;q=0, *",
                "",
            ])
            .as_bytes()
            .to_vec();
        random.damage(&mut input);
        invariants::encoding::check(&input);
    }
}

#[test]
fn sensitive_paths_keep_the_plain_refusal_under_random_spellings() {
    use http::Request;
    use pitu::proxy::decide;
    use pitu::request::Refusal;
    use std::fmt::Write as _;

    let mut random = Random(0x20b);
    let challenges = pitu::acme::Challenges::default();
    let https = pitu::proxy::Https {
        port: None,
        covers: &|_| false,
        challenges: &challenges,
    };
    let peer = pitu::forwarding::Peer {
        address: "192.0.2.1".parse().unwrap(),
        names: None,
        port: 80,
    };
    let config = pitu::config::Config::parse("[[sites]]\nhost='example.com'\nport=8001").unwrap();
    let router = pitu::routing::Router::owned(config).unwrap();
    let refused = |path: &str| {
        let mut request = Request::builder()
            .uri(path)
            .header("host", "example.com")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        matches!(
            decide(&router, https, &mut request, &peer).1,
            Err(Refusal::Blocked)
        )
    };
    for plain in [
        ".env",
        "a/.env.local",
        ".git/config",
        "a/.svn",
        ".hg",
        "a/.DS_Store",
        "storage/logs",
        "storage/logs/a.log",
        "composer.json",
        "composer.lock",
        "vendor/test.php",
    ] {
        let expected = refused(&format!("/{plain}"));
        assert!(expected, "{plain}");
        for _ in 0..256 {
            let mut path = random
                .pick(&[
                    "/",
                    "//host/",
                    r"/\host\",
                    "//host/x/../",
                    "/./",
                    "/%2fhost%5c",
                    "//host%2f",
                ])
                .to_owned();
            let program = random.pick(&["", "index.php/", "index.php"]);
            for byte in program.bytes().chain(plain.bytes()) {
                let byte = if random.below(2) == 0 {
                    byte.to_ascii_uppercase()
                } else {
                    byte
                };
                if byte == b'/' {
                    path.push_str(random.pick(&["/", "//", "\\", "%2f", "%5C", "/%2F"]));
                } else if random.below(2) == 0 {
                    write!(path, "%{byte:02x}").unwrap();
                } else {
                    path.push(char::from(byte));
                }
            }
            path.push_str(random.pick(&["", "/", "//", "%5c", "?a=1"]));
            assert_eq!(refused(&path), expected, "{path} for /{plain}");
        }
    }
}
