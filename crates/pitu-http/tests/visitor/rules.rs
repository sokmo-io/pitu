//! Every row of the table in RFC 0007. Each request arrives whole, byte by byte, and
//! cut at every place, and the result has to be the same.

use http::StatusCode;
use pitu_http::Refusal;
use pitu_http::chunked::{MOST_EXTENSIONS, MOST_SIZE, MOST_TRAILER_BYTES, MOST_TRAILERS};
use pitu_http::request::{Limits, MOST_METHOD, MOST_TARGET, status};

use crate::against_hyper;
use crate::invariants::{End, read};

/// What has to come out of a request.
#[derive(Debug, Clone, Copy)]
enum Expected {
    /// It has this body, and the connection goes on with the next request.
    Next(&'static str),
    /// It has this body, and the connection ends.
    Last(&'static str),
    Refused(Refusal),
    /// The end never comes.
    Waits,
}
use Expected::{Last, Next, Refused, Waits};

/// A request that nobody may see when the one before it is refused or the last one.
const NEXT: &[u8] = b"GET /next HTTP/1.1\r\nHost: example.com\r\n\r\n";

fn verify(request: &[u8], limits: Limits, expected: Expected) {
    let mut bytes = request.to_vec();
    if !matches!(expected, Waits) {
        bytes.extend_from_slice(NEXT);
    }
    if limits == Limits::default() {
        against_hyper::check(&bytes);
    }
    let every: Vec<_> = bytes.chunks(1).collect();
    let mut ways = vec![vec![&bytes[..]], every];
    // Long requests are here for a limit, so the places near the end are enough.
    let from = bytes.len().saturating_sub(400);
    ways.extend((from..bytes.len()).map(|cut| vec![&bytes[..cut], &bytes[cut..]]));
    for parts in ways {
        let shown = bytes[..bytes.len().min(200)].escape_ascii();
        let what = format!("\"{shown}\" in {} parts", parts.len());
        let (seen, end) = read(&parts, &limits);
        let first = seen.first();
        match expected {
            Next(body) => {
                assert_eq!(end, End::Waits, "{what}");
                assert_eq!(first.unwrap().body, body.as_bytes(), "{what}");
                let next = seen[1].head.request.uri();
                assert_eq!((seen.len(), next.path()), (2, "/next"), "{what}");
            }
            Last(body) => {
                assert_eq!((seen.len(), end), (1, End::Closes), "{what}");
                assert_eq!(first.unwrap().body, body.as_bytes(), "{what}");
            }
            Refused(refusal) => {
                assert_eq!(end, End::Refused(refusal), "{what}");
                // At most the one whose body is broken.
                assert!(seen.iter().all(|one| one.end.is_none()), "{what}");
            }
            Waits => {
                assert_eq!(end, End::Waits, "{what}");
                assert!(seen.iter().all(|one| one.end.is_none()), "{what}");
            }
        }
    }
}

fn table(rows: &[(&str, Expected)]) {
    for (request, expected) in rows {
        verify(request.as_bytes(), Limits::default(), *expected);
    }
}

/// Rows with only the headers after a good first line and Host.
fn with_headers(rows: &[(&str, Expected)]) {
    for (rest, expected) in rows {
        let request = format!("POST / HTTP/1.1\r\nHost: example.com\r\n{rest}");
        verify(request.as_bytes(), Limits::default(), *expected);
    }
}

#[test]
fn the_request_line() {
    use Refusal::{Method, Preface, RequestLine, Version};
    let longest = "M".repeat(MOST_METHOD);
    let host = "Host: example.com\r\n\r\n";
    for (line, expected) in [
        ("GET / HTTP/1.1", Next("")),
        ("purge / HTTP/1.1", Next("")),
        (&format!("{longest} / HTTP/1.1"), Next("")),
        (&format!("{longest}M / HTTP/1.1"), Refused(Method)),
        ("GET  / HTTP/1.1", Refused(Refusal::Target)),
        ("GET /  HTTP/1.1", Refused(Refusal::Target)),
        ("GET / HTTP/1.1 ", Refused(RequestLine)),
        (" GET / HTTP/1.1", Refused(RequestLine)),
        ("GET\t/ HTTP/1.1", Refused(RequestLine)),
        ("GET /", Refused(RequestLine)),
        ("GET", Refused(RequestLine)),
        ("G\0T / HTTP/1.1", Refused(RequestLine)),
        ("G:T / HTTP/1.1", Refused(RequestLine)),
        // The start of a TLS handshake.
        ("\x16\x03\x01\x02", Refused(RequestLine)),
        ("GET / http/1.1", Refused(RequestLine)),
        ("GET / HTTP/1.10", Refused(RequestLine)),
        ("GET / HTTP/1", Refused(RequestLine)),
        ("GET / HTTP/0.9", Refused(Version)),
        ("GET / HTTP/1.2", Refused(Version)),
        ("GET / HTTP/2.0", Refused(Version)),
        ("PRI * HTTP/2.0", Refused(Version)),
    ] {
        let request = format!("{line}\r\n{host}");
        verify(request.as_bytes(), Limits::default(), expected);
    }
    table(&[("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", Refused(Preface))]);
}

#[test]
fn an_empty_line_before_the_request() {
    let request = "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";
    table(&[
        (&format!("\r\n{request}"), Next("")),
        (&format!("\r\n\r\n{request}"), Refused(Refusal::RequestLine)),
        (&format!("\n{request}"), Refused(Refusal::LineEnd)),
        (&format!("\r{request}"), Refused(Refusal::RequestLine)),
        ("\r", Waits),
        ("\r\n", Waits),
    ]);
}

#[test]
fn the_ends_of_lines() {
    use Refusal::{HeaderLine, LineEnd, Target};
    table(&[
        ("GET / HTTP/1.1\nHost: example.com\n\n", Refused(LineEnd)),
        (
            "GET / HTTP/1.1\r\nHost: example.com\n\r\n",
            Refused(LineEnd),
        ),
        (
            "GET / HTTP/1.1\r\nHost: example.com\r\n\n",
            Refused(LineEnd),
        ),
        // A carriage return alone is a character like any other that is not allowed.
        (
            "GET /\r HTTP/1.1\r\nHost: example.com\r\n\r\n",
            Refused(Target),
        ),
        (
            "GET / HTTP/1.1\r\nHost: example.com\rA: b\r\n\r\n",
            Refused(HeaderLine),
        ),
        (
            "GET / HTTP/1.1\r\nHost: example.com\r\r\n\r\n",
            Refused(HeaderLine),
        ),
        ("GET / HTTP/1.1\r\nHost: example.com\r\n", Waits),
        ("GET / HTT", Waits),
        ("GE", Waits),
    ]);
}

#[test]
fn the_target() {
    for (line, expected) in [
        ("GET /a%20b?c=d HTTP/1.1", Next("")),
        ("GET //example.net/ HTTP/1.1", Next("")),
        // Browsers encode these, and scripts often do not.
        ("GET /\u{e9}?\u{e9} HTTP/1.1", Next("")),
        ("GET http://example.com HTTP/1.1", Next("")),
        ("GET http://example.com?x HTTP/1.1", Next("")),
        ("GET HTTPS://example.com/ HTTP/1.1", Next("")),
        ("OPTIONS * HTTP/1.1", Next("")),
        ("OPTIONS http://example.com HTTP/1.1", Next("")),
        // What follows is for the tunnel, also when there will be none.
        ("CONNECT example.com:443 HTTP/1.1", Last("")),
        ("GET * HTTP/1.1", Refused(Refusal::Target)),
        ("GET example.com HTTP/1.1", Refused(Refusal::Target)),
        ("GET example.com:443 HTTP/1.1", Refused(Refusal::Target)),
        ("GET ?x HTTP/1.1", Refused(Refusal::Target)),
        ("GET http:///a HTTP/1.1", Refused(Refusal::Target)),
        ("GET /a#b HTTP/1.1", Refused(Refusal::Target)),
        (
            "GET http://example.com/#b HTTP/1.1",
            Refused(Refusal::Target),
        ),
        ("GET /a b HTTP/1.1", Refused(Refusal::Target)),
        ("GET /a\tb HTTP/1.1", Refused(Refusal::Target)),
        ("GET /a\x7f HTTP/1.1", Refused(Refusal::Target)),
        ("CONNECT / HTTP/1.1", Refused(Refusal::Target)),
        ("CONNECT example.com HTTP/1.1", Refused(Refusal::Target)),
        (
            "CONNECT http://example.com:80 HTTP/1.1",
            Refused(Refusal::Target),
        ),
    ] {
        let request = format!("{line}\r\nHost: example.com\r\n\r\n");
        verify(request.as_bytes(), Limits::default(), expected);
    }
}

#[test]
fn the_host() {
    table(&[
        ("GET / HTTP/1.1\r\n\r\n", Refused(Refusal::Host)),
        (
            "GET http://example.com/ HTTP/1.1\r\n\r\n",
            Refused(Refusal::Host),
        ),
        (
            "GET / HTTP/1.1\r\nHost: example.com\r\nHost: example.com\r\n\r\n",
            Refused(Refusal::Host),
        ),
        (
            "GET / HTTP/1.0\r\nHost: a\r\nhost: b\r\n\r\n",
            Refused(Refusal::Host),
        ),
        // An empty value or a wrong one is for the checks that all versions share.
        ("GET / HTTP/1.1\r\nHost:\r\n\r\n", Next("")),
        ("GET / HTTP/1.0\r\n\r\n", Last("")),
    ]);
}

#[test]
fn the_header_lines() {
    use Refusal::HeaderLine;
    with_headers(&[
        ("A:b\r\nC: \t d \t\r\nE:\r\n\r\n", Next("")),
        ("A: \u{e9}\tb\r\n\r\n", Next("")),
        ("A : b\r\n\r\n", Refused(HeaderLine)),
        ("A\t: b\r\n\r\n", Refused(HeaderLine)),
        (" A: b\r\n\r\n", Refused(HeaderLine)),
        ("A: b\r\n c\r\n\r\n", Refused(HeaderLine)),
        ("A: b\r\n\tc\r\n\r\n", Refused(HeaderLine)),
        ("A\r\n\r\n", Refused(HeaderLine)),
        (": b\r\n\r\n", Refused(HeaderLine)),
        ("A(: b\r\n\r\n", Refused(HeaderLine)),
        ("\u{e9}: b\r\n\r\n", Refused(HeaderLine)),
        ("A: b\0c\r\n\r\n", Refused(HeaderLine)),
        ("A: b\x01\r\n\r\n", Refused(HeaderLine)),
        ("A: b\x7f\r\n\r\n", Refused(HeaderLine)),
    ]);
}

#[test]
fn a_length() {
    use Refusal::Length;
    with_headers(&[
        ("\r\n", Next("")),
        ("Content-Length: 0\r\n\r\n", Next("")),
        ("Content-Length: 5\r\n\r\nhello", Next("hello")),
        ("Content-Length: 005\r\n\r\nhello", Next("hello")),
        ("Content-Length: 5\r\n\r\nhell", Waits),
        (
            "Content-Length: 5\r\nContent-Length: 5\r\n\r\nhello",
            Next("hello"),
        ),
        (
            "Content-Length: 5\r\nContent-Length: 6\r\n\r\nhello",
            Refused(Length),
        ),
        ("Content-Length: 5, 5\r\n\r\nhello", Refused(Length)),
        ("Content-Length: 5,\r\n\r\nhello", Refused(Length)),
        ("Content-Length: +5\r\n\r\nhello", Refused(Length)),
        ("Content-Length: -5\r\n\r\nhello", Refused(Length)),
        ("Content-Length: 0x5\r\n\r\nhello", Refused(Length)),
        ("Content-Length: 5 5\r\n\r\nhello", Refused(Length)),
        ("Content-Length:\r\n\r\n", Refused(Length)),
        ("Content-Length: 9223372036854775807\r\n\r\n", Waits),
        (
            "Content-Length: 9223372036854775808\r\n\r\n",
            Refused(Length),
        ),
    ]);
}

#[test]
fn a_transfer_coding() {
    use Refusal::{OpenCoding, TransferCoding, TwoFramings};
    let codings = [
        ("Transfer-Encoding: chunked", Next("")),
        ("transfer-encoding:CHUNKED", Next("")),
        ("Transfer-Encoding: gzip, chunked", Refused(TransferCoding)),
        (
            "Transfer-Encoding: gzip\r\nTransfer-Encoding: chunked",
            Refused(TransferCoding),
        ),
        ("Transfer-Encoding: chunked, gzip", Refused(OpenCoding)),
        ("Transfer-Encoding: chunked, chunked", Refused(OpenCoding)),
        (
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            Refused(OpenCoding),
        ),
        ("Transfer-Encoding: chunked,", Refused(OpenCoding)),
        ("Transfer-Encoding: chunked;a=b", Refused(OpenCoding)),
        ("Transfer-Encoding: xchunked", Refused(OpenCoding)),
        ("Transfer-Encoding: gzip", Refused(OpenCoding)),
        ("Transfer-Encoding: identity", Refused(OpenCoding)),
        ("Transfer-Encoding:", Refused(OpenCoding)),
        (
            "Transfer-Encoding: \x0bchunked",
            Refused(Refusal::HeaderLine),
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 5",
            Refused(TwoFramings),
        ),
        (
            "Content-Length: 5\r\nTransfer-Encoding: chunked",
            Refused(TwoFramings),
        ),
        (
            "Content-Length: 5\r\nTransfer-Encoding: identity",
            Refused(TwoFramings),
        ),
    ];
    for (coding, expected) in codings {
        with_headers(&[(&format!("{coding}\r\n\r\n0\r\n\r\n"), expected)]);
    }
    let old = "POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    table(&[(old, Refused(OpenCoding))]);
}

#[test]
fn the_chunks() {
    use Refusal::{ChunkEnd, ChunkLine, ChunkSize, Trailer, TrailersTooLarge};
    let size = "0".repeat(MOST_SIZE - 1);
    let extension = "x".repeat(MOST_EXTENSIONS - 1);
    let trailer = "x".repeat(MOST_TRAILER_BYTES);
    let trailers = "A:\r\n".repeat(MOST_TRAILERS + 1);
    for (chunks, expected) in [
        ("5\r\nhello\r\n0\r\n\r\n", Next("hello")),
        ("3\r\nhel\r\n2\r\nlo\r\n000\r\n\r\n", Next("hello")),
        ("5  \r\nhello\r\n0\r\n\r\n", Next("hello")),
        ("5;a=\"b\"\r\nhello\r\n0;c\r\n\r\n", Next("hello")),
        ("5\r\nhello\r\n0\r\nA: b\r\n\r\n", Next("hello")),
        (&format!("{size}5\r\nhello\r\n0\r\n\r\n"), Next("hello")),
        (
            &format!("0{size}5\r\nhello\r\n0\r\n\r\n"),
            Refused(ChunkLine),
        ),
        (
            &format!("5;{extension}\r\nhello\r\n0\r\n\r\n"),
            Next("hello"),
        ),
        (
            &format!("5;{extension}x\r\nhello\r\n0\r\n\r\n"),
            Refused(ChunkLine),
        ),
        ("5\r\nhell", Waits),
        ("5\r\nhello\r\n", Waits),
        ("5\r\nhello\r\n0\r\n", Waits),
        ("5\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("5\r\nhello\n0\r\n\r\n", Refused(ChunkEnd)),
        ("5\r\nhelloo\r\n0\r\n\r\n", Refused(ChunkEnd)),
        (" 5\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("+5\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("0x5\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("5;a\rb\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("5;a\nb\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("5;a\0\r\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("ffffffffffffffff\r\nhello", Waits),
        (
            "10000000000000005\r\nhello\r\n0\r\n\r\n",
            Refused(ChunkSize),
        ),
        ("0\r\nA b\r\n\r\n", Refused(Trailer)),
        ("0\r\n A: b\r\n\r\n", Refused(Trailer)),
        ("0\r\nA: b\n\r\n", Refused(Trailer)),
        (
            &format!("0\r\nA:{trailer}\r\n\r\n"),
            Refused(TrailersTooLarge),
        ),
        (&format!("0\r\n{trailers}\r\n"), Refused(TrailersTooLarge)),
    ] {
        with_headers(&[(
            &format!("Transfer-Encoding: chunked\r\n\r\n{chunks}"),
            expected,
        )]);
    }
}

#[test]
fn whether_another_request_follows() {
    for (version, headers, stays) in [
        ("1.1", "", true),
        ("1.1", "Connection: close\r\n", false),
        ("1.1", "Connection: Keep-Alive, Close\r\n", false),
        ("1.1", "Connection: a\r\nConnection: b, CLOSE\r\n", false),
        ("1.1", "Connection: closed\r\n", true),
        ("1.0", "", false),
        ("1.0", "Connection: Keep-Alive\r\n", true),
        ("1.0", "Connection: keep-alive, close\r\n", false),
    ] {
        let request = format!("GET / HTTP/{version}\r\nHost: example.com\r\n{headers}\r\n");
        let expected = if stays { Next("") } else { Last("") };
        verify(request.as_bytes(), Limits::default(), expected);
    }
}

#[test]
fn continue_and_upgrades() {
    let body = "Content-Length: 5\r\n";
    let switch = "Connection: keep-alive, Upgrade\r\nUpgrade: websocket\r\n";
    for (version, headers, waits, switches) in [
        (
            "1.1",
            format!("{body}Expect: 100-Continue\r\n"),
            true,
            false,
        ),
        (
            "1.1",
            format!("{body}Expect: a, 100-continue\r\n"),
            true,
            false,
        ),
        (
            "1.1",
            format!("{body}Expect: 100-continued\r\n"),
            false,
            false,
        ),
        ("1.1", "Expect: 100-continue\r\n".to_owned(), false, false),
        (
            "1.0",
            format!("{body}Expect: 100-continue\r\n"),
            false,
            false,
        ),
        ("1.1", switch.to_owned(), false, true),
        ("1.0", switch.to_owned(), false, false),
        ("1.1", "Upgrade: websocket\r\n".to_owned(), false, false),
        ("1.1", "Connection: upgrade\r\n".to_owned(), false, false),
    ] {
        let request = format!("GET / HTTP/{version}\r\nHost: example.com\r\n{headers}\r\n");
        let (seen, _) = read(&[request.as_bytes()], &Limits::default());
        let head = &seen[0].head;
        assert_eq!(head.expects_continue, waits, "{request}");
        assert_eq!(head.upgrade, switches, "{request}");
    }
}

#[test]
fn a_repeated_length_is_passed_on_once() {
    let request = b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 05\r\nContent-Length: 5\r\n\r\n";
    let (seen, _) = read(&[request], &Limits::default());
    let lengths = seen[0].head.request.headers().get_all("content-length");
    assert_eq!(lengths.iter().collect::<Vec<_>>(), ["5"]);
}

#[test]
fn the_limits_of_a_head() {
    let limits = Limits {
        head_bytes: 100,
        headers: 3,
    };
    let of_length = |length: usize| {
        let start = "GET / HTTP/1.1\r\nHost: example.com\r\nA: ";
        let fill = "x".repeat(length - start.len() - 4);
        format!("{start}{fill}\r\n\r\n")
    };
    let line = |length: usize| "x".repeat(length - "GET / HTTP/1.1\r\n".len());
    for (request, expected) in [
        (of_length(100), Next("")),
        // The empty line before a request does not count.
        (format!("\r\n{}", of_length(100)), Next("")),
        (of_length(101), Refused(Refusal::HeadTooLarge)),
        // The end of the first line has to be in the limit too.
        (
            format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", line(100)),
            Refused(Refusal::HeadTooLarge),
        ),
        (
            format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", line(101)),
            Refused(Refusal::TargetTooLong),
        ),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nA:\r\nB:\r\n\r\n".to_owned(),
            Next(""),
        ),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nA:\r\nB:\r\nC:\r\n\r\n".to_owned(),
            Refused(Refusal::TooManyHeaders),
        ),
    ] {
        verify(request.as_bytes(), limits, expected);
    }
    let wide = Limits {
        head_bytes: 256 * 1024,
        ..Limits::default()
    };
    for (length, expected) in [
        (MOST_TARGET, Next("")),
        (MOST_TARGET + 1, Refused(Refusal::TargetTooLong)),
    ] {
        let target = "x".repeat(length - 1);
        let request = format!("GET /{target} HTTP/1.1\r\nHost: a\r\n\r\n");
        verify(request.as_bytes(), wide, expected);
    }
}

#[test]
fn the_status_of_a_refusal() {
    for (refusal, expected) in [
        (Refusal::RequestLine, Some(400)),
        (Refusal::Target, Some(400)),
        (Refusal::Host, Some(400)),
        (Refusal::LineEnd, Some(400)),
        (Refusal::HeaderLine, Some(400)),
        (Refusal::Length, Some(400)),
        (Refusal::TwoFramings, Some(400)),
        (Refusal::OpenCoding, Some(400)),
        (Refusal::ChunkSize, Some(400)),
        (Refusal::TargetTooLong, Some(414)),
        (Refusal::HeadTooLarge, Some(431)),
        (Refusal::TooManyHeaders, Some(431)),
        (Refusal::Method, Some(501)),
        (Refusal::TransferCoding, Some(501)),
        (Refusal::Version, Some(505)),
        (Refusal::Preface, None),
    ] {
        assert_eq!(
            status(refusal).map(|status: StatusCode| status.as_u16()),
            expected
        );
    }
}
