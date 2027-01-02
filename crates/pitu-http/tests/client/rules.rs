//! Every rule of RFC 0003 as a table. Each answer arrives whole, byte by byte, and
//! cut at every place, and the result has to be the same.

use bytes::Bytes;
use http::Request;
use http_body_util::Full;
use pitu_http::answer::Reason;
use pitu_http::chunked::{MOST_EXTENSIONS, MOST_SIZE, MOST_TRAILER_BYTES, MOST_TRAILERS};
use pitu_http::{Connection, Error, Refusal, Settings};
use tokio::io::AsyncReadExt;

use crate::against_hyper;
use crate::invariants::{Outcome, Step, Wire, exchange, request, run, script};

/// What has to come out of an answer.
#[derive(Debug, Clone, Copy)]
enum Expected {
    /// Status and body, and the connection can be used again.
    Again(u16, &'static str),
    /// The same, but the connection is of no use after it.
    Once(u16, &'static str),
    /// 101, and these bytes for the other protocol.
    Tunnel(&'static str),
    Refused(Refusal),
    /// The application closed too early.
    Cut,
    Closed,
    /// The end never comes.
    Waits,
}
use Expected::{Again, Closed, Cut, Once, Refused, Tunnel, Waits};

/// Whether another request could use the connection, a few moments later.
fn stays_quiet(connection: Option<Connection<Wire>>) -> bool {
    connection.is_some_and(|mut connection| (0..4).all(|_| connection.is_quiet()))
}

fn check(outcome: Outcome, ended: bool, expected: Expected, what: &str) {
    let status = outcome.head.as_ref().map(|head| head.status().as_u16());
    match (expected, outcome.error) {
        (Again(code, body) | Once(code, body), None) => {
            assert!(ended, "{what}: no end");
            assert_eq!(status, Some(code), "{what}");
            assert_eq!(outcome.body, body.as_bytes(), "{what}");
            let again = stays_quiet(outcome.connection);
            assert_eq!(again, matches!(expected, Again(..)), "{what}");
        }
        (Tunnel(bytes), None) => {
            assert_eq!(status, Some(101), "{what}");
            // The rest is still in the socket.
            let read = outcome
                .tunnel
                .unwrap_or_else(|| panic!("{what}: no tunnel"));
            assert!(bytes.as_bytes().starts_with(&read), "{what}");
        }
        (Refused(rule), Some(Error::Refused(broken))) => assert_eq!(broken, rule, "{what}"),
        (Cut, Some(Error::Cut)) | (Closed, Some(Error::Closed)) => {}
        (Waits, None) => assert!(!ended, "{what}: ended"),
        (_, error) => panic!("{what}: {status:?} {error:?}, and not {expected:?}"),
    }
}

/// Send a request and let the application say `answer`, however it is cut.
fn verify(
    (method, protocol): (&str, Option<&str>),
    answer: &[u8],
    close: bool,
    settings: Settings,
    expected: Expected,
) {
    if settings == Settings::default() {
        against_hyper::check((method, protocol), answer, close);
    }
    let every: Vec<_> = (1..answer.len()).collect();
    // Long answers are here for a limit, so the places near the end are enough.
    let from = answer.len().saturating_sub(400);
    let single = every[from.min(every.len())..].iter().map(|&cut| vec![cut]);
    for cuts in [vec![], every.clone()].into_iter().chain(single) {
        let wire = Wire::new(script(answer, &cuts, close), usize::MAX);
        let request = request(method, protocol, b"");
        let (outcome, ended) = exchange(Connection::new(wire), request, settings);
        let shown = answer[..answer.len().min(200)].escape_ascii();
        let cuts = &cuts[..cuts.len().min(3)];
        let what = format!("{method} \"{shown}\" cut at {cuts:?}");
        check(outcome, ended, expected, &what);
    }
}

const GET: (&str, Option<&str>) = ("GET", None);
const HEAD: (&str, Option<&str>) = ("HEAD", None);
const UPGRADE: (&str, Option<&str>) = ("GET", Some("websocket"));

fn table(asked: (&str, Option<&str>), rows: &[(&str, Expected)]) {
    for (answer, expected) in rows {
        verify(
            asked,
            answer.as_bytes(),
            false,
            Settings::default(),
            *expected,
        );
    }
}

/// The application closes the connection after what it says.
fn closing(rows: &[(&str, Expected)]) {
    for (answer, expected) in rows {
        verify(GET, answer.as_bytes(), true, Settings::default(), *expected);
    }
}

#[test]
fn a_head_with_a_broken_line_is_refused() {
    use Refusal::{HeaderLine, LineEnd, StatusLine};
    table(
        GET,
        &[
            // The first line.
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                Again(200, ""),
            ),
            ("HTTP/1.1 200 \r\nContent-Length: 0\r\n\r\n", Again(200, "")),
            ("HTTP/1.1 200\r\nContent-Length: 0\r\n\r\n", Again(200, "")),
            (
                "HTTP/1.1 999 A\tB\r\nContent-Length: 0\r\n\r\n",
                Again(999, ""),
            ),
            (
                "HTTP/1.1 200 \u{e9}\r\nContent-Length: 0\r\n\r\n",
                Again(200, ""),
            ),
            ("HTTP/1.1 099 No\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 20 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 2000 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1  200 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1\t200 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 200\tOK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 200 O\0K\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 200 O\rK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.1 +20 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.2 200 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/1.10 200 OK\r\n\r\n", Refused(StatusLine)),
            ("HTTP/2 200\r\n\r\n", Refused(StatusLine)),
            ("http/1.1 200 OK\r\n\r\n", Refused(StatusLine)),
            (" HTTP/1.1 200 OK\r\n\r\n", Refused(StatusLine)),
            ("\r\nHTTP/1.1 200 OK\r\n\r\n", Refused(StatusLine)),
            // Without waiting for the end of a line that may never come.
            ("SSH-2.0-x", Refused(StatusLine)),
            ("220 mail.example.com", Refused(StatusLine)),
            // The headers.
            (
                "HTTP/1.1 200 OK\r\nA:\r\nContent-Length:\t0 \r\n\r\n",
                Again(200, ""),
            ),
            (
                "HTTP/1.1 200 OK\r\nA: \u{e9}\r\nContent-Length: 0\r\n\r\n",
                Again(200, ""),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length : 0\r\n\r\n",
                Refused(HeaderLine),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length\t: 0\r\n\r\n",
                Refused(HeaderLine),
            ),
            ("HTTP/1.1 200 OK\r\nA: b\r\n c\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\n A: b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\n: b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA\0: b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA(: b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\n\u{e9}: b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA: b\0\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA: b\x0b\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA: \x7fb\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA: b\rC: d\r\n\r\n", Refused(HeaderLine)),
            ("HTTP/1.1 200 OK\r\nA: b\r\r\n\r\n", Refused(HeaderLine)),
            // The ends of lines.
            ("HTTP/1.1 200 OK\nContent-Length: 0\n\n", Refused(LineEnd)),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 0\n\r\n",
                Refused(LineEnd),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\n",
                Refused(LineEnd),
            ),
            // A missing end is not an end.
            ("", Waits),
            ("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n", Waits),
            ("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r", Waits),
        ],
    );
}

#[test]
fn the_limits_of_a_head_are_exact() {
    use Refusal::{HeadTooLarge, TooManyHeaders};
    let answer = |padding: usize, headers: usize| {
        let more = "A: b\r\n".repeat(headers - 2);
        let padding = "x".repeat(padding);
        format!("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nP: {padding}\r\n{more}\r\n")
    };
    let empty = answer(0, 5).len();
    let settings = Settings {
        head_bytes: 200,
        headers: 5,
        ..Settings::default()
    };
    for (padding, headers, expected) in [
        (200 - empty, 5, Again(200, "")),
        (201 - empty, 5, Refused(HeadTooLarge)),
        (1000, 5, Refused(HeadTooLarge)),
        (0, 6, Refused(TooManyHeaders)),
    ] {
        let answer = answer(padding, headers);
        verify(GET, answer.as_bytes(), false, settings, expected);
    }
    // Interim answers have the same room, and only once.
    let interim = "HTTP/1.1 103 Early Hints\r\n\r\n";
    let last = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    let fit = settings.head_bytes / interim.len();
    for (count, expected) in [(fit, Again(200, "")), (fit + 1, Refused(HeadTooLarge))] {
        let answer = interim.repeat(count) + last;
        verify(GET, answer.as_bytes(), false, settings, expected);
    }
    // Any limit works, however useless.
    for head_bytes in [0, 1, 15] {
        let settings = Settings {
            head_bytes,
            ..settings
        };
        verify(GET, last.as_bytes(), false, settings, Refused(HeadTooLarge));
    }
    let settings = Settings {
        headers: usize::MAX,
        part_bytes: 0,
        ..settings
    };
    verify(GET, last.as_bytes(), false, settings, Again(200, ""));
}

#[test]
fn a_body_ends_in_one_place_or_is_refused() {
    use Refusal::{Length, TransferCoding, TwoFramings};
    let rows = [
        ("Content-Length: 5", Again(200, "hello")),
        ("Content-Length: 005", Again(200, "hello")),
        ("Content-Length: 5, 5", Again(200, "hello")),
        (
            "Content-Length: 5\r\nContent-Length: 5",
            Again(200, "hello"),
        ),
        ("Content-Length: 5\r\nContent-Length: 6", Refused(Length)),
        ("Content-Length: 5, 6", Refused(Length)),
        ("Content-Length: 5,", Refused(Length)),
        ("Content-Length: ", Refused(Length)),
        ("Content-Length: +5", Refused(Length)),
        ("Content-Length: -5", Refused(Length)),
        ("Content-Length: 5 5", Refused(Length)),
        ("Content-Length: 0x5", Refused(Length)),
        ("Content-Length: 5.0", Refused(Length)),
        ("Content-Length: 18446744073709551615", Waits),
        ("Content-Length: 18446744073709551616", Refused(Length)),
        (
            "Content-Length: 5\r\nTransfer-Encoding: chunked",
            Refused(TwoFramings),
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 5",
            Refused(TwoFramings),
        ),
        (
            "Transfer-Encoding: identity\r\nContent-Length: 5",
            Refused(TwoFramings),
        ),
        ("Transfer-Encoding: gzip", Refused(TransferCoding)),
        ("Transfer-Encoding: gzip, chunked", Refused(TransferCoding)),
        (
            "Transfer-Encoding: chunked, chunked",
            Refused(TransferCoding),
        ),
        (
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            Refused(TransferCoding),
        ),
        ("Transfer-Encoding: identity", Refused(TransferCoding)),
        ("Transfer-Encoding: xchunked", Refused(TransferCoding)),
        ("Transfer-Encoding:", Refused(TransferCoding)),
        // Only the end of the connection ends this one.
        ("A: b", Waits),
    ];
    for (headers, expected) in rows {
        let answer = format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\nhello");
        verify(GET, answer.as_bytes(), false, Settings::default(), expected);
        // Whatever ends the body, an answer with two readings is refused.
        if let Refused(_) = expected {
            for (asked, line) in [
                (HEAD, "200 OK"),
                (GET, "204 No"),
                (GET, "304 No"),
                (GET, "103 No"),
            ] {
                let answer = format!("HTTP/1.1 {line}\r\n{headers}\r\n\r\n");
                verify(
                    asked,
                    answer.as_bytes(),
                    false,
                    Settings::default(),
                    expected,
                );
            }
        }
    }
    table(
        GET,
        &[
            (
                "HTTP/1.1 200 OK\r\ntransfer-encoding:CHUNKED\r\n\r\n0\r\n\r\n",
                Again(200, ""),
            ),
            (
                "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                Refused(TransferCoding),
            ),
        ],
    );
}

#[test]
fn an_answer_without_a_body_ends_with_its_head() {
    table(
        HEAD,
        &[
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                Again(200, ""),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 00, 0\r\n\r\n",
                Again(200, ""),
            ),
            // The body may come all the same, and later than the next request.
            ("HTTP/1.1 200 OK\r\n\r\n", Once(200, "")),
            ("HTTP/1.1 204 No Content\r\n\r\n", Once(204, "")),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
                Once(200, ""),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
                Once(200, ""),
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
                Once(200, ""),
            ),
        ],
    );
    for code in [204, 304] {
        for (rest, again) in [
            ("\r\n", true),
            ("Content-Length: 0\r\n\r\n", true),
            ("Content-Length: 5\r\n\r\n", false),
            ("\r\nhello", false),
        ] {
            let expected = if again {
                Again(code, "")
            } else {
                Once(code, "")
            };
            let answer = format!("HTTP/1.1 {code} X\r\n{rest}");
            verify(GET, answer.as_bytes(), false, Settings::default(), expected);
        }
    }
    let after = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    for (interim, expected) in [
        ("HTTP/1.1 100 Continue\r\n\r\n", Again(200, "ok")),
        (
            "HTTP/1.1 102 Processing\r\nContent-Length: 0\r\n\r\n",
            Again(200, "ok"),
        ),
        (
            "HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 100 X\r\n\r\n",
            Again(200, "ok"),
        ),
        (
            "HTTP/1.1 100 Continue\r\nContent-Length: 5\r\n\r\n",
            Refused(Refusal::InterimBody),
        ),
        (
            "HTTP/1.1 100 X\r\nTransfer-Encoding: chunked\r\n\r\n",
            Refused(Refusal::InterimBody),
        ),
    ] {
        let answer = format!("{interim}{after}");
        verify(GET, answer.as_bytes(), false, Settings::default(), expected);
    }
}

#[test]
fn a_chunked_body_is_read_strictly() {
    use Refusal::{ChunkEnd, ChunkSize, Trailer};
    let rows = [
        ("0\r\n\r\n", Again(200, "")),
        ("5\r\nhello\r\n0\r\n\r\n", Again(200, "hello")),
        ("2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n", Again(200, "hello")),
        (
            "A\r\nhellohello\r\na\r\nhellohello\r\n0\r\n\r\n",
            Again(200, "hellohellohellohello"),
        ),
        ("0005 \t\r\nhello\r\n000\r\n\r\n", Again(200, "hello")),
        ("5;a=\"b;\"\r\nhello\r\n0 ; c\r\n\r\n", Again(200, "hello")),
        (
            "0\r\nA: b\r\nContent-Length: 9\r\nC:\r\n\r\n",
            Again(200, ""),
        ),
        // What follows belongs to nobody.
        ("0\r\n\r\nHTTP/1.1 200 OK\r\n\r\n", Once(200, "")),
        ("0\r\n\r\n\r\n", Once(200, "")),
        // Sizes.
        ("\r\n", Refused(ChunkSize)),
        ("x\r\n", Refused(ChunkSize)),
        ("0x5\r\nhello\r\n", Refused(ChunkSize)),
        ("+5\r\nhello\r\n", Refused(ChunkSize)),
        ("-5\r\nhello\r\n", Refused(ChunkSize)),
        (" 5\r\nhello\r\n", Refused(ChunkSize)),
        ("5 5\r\nhello\r\n", Refused(ChunkSize)),
        ("5\nhello\r\n0\r\n\r\n", Refused(ChunkSize)),
        ("5\rhello\r\n", Refused(ChunkSize)),
        ("5;a\nhello\r\n", Refused(ChunkSize)),
        ("5;a\0\r\nhello\r\n", Refused(ChunkSize)),
        ("ffffffffffffffff\r\nhello", Waits),
        ("10000000000000000\r\nhello", Refused(ChunkSize)),
        (
            "10000000000000005\r\nhello\r\n0\r\n\r\n",
            Refused(ChunkSize),
        ),
        // Ends of chunks.
        ("4\r\nhello\r\n0\r\n\r\n", Refused(ChunkEnd)),
        ("6\r\nhello\r\n0\r\n\r\n", Refused(ChunkEnd)),
        ("5\r\nhello\n0\r\n\r\n", Refused(ChunkEnd)),
        ("5\r\nhello0\r\n\r\n", Refused(ChunkEnd)),
        ("5\r\nhello!\n0\r\n\r\n", Refused(ChunkEnd)),
        // Trailers.
        ("0\r\nHTTP/1.1 200 OK\r\n\r\n", Refused(Trailer)),
        ("0\r\nA : b\r\n\r\n", Refused(Trailer)),
        ("0\r\n A: b\r\n\r\n", Refused(Trailer)),
        ("0\r\n: b\r\n\r\n", Refused(Trailer)),
        ("0\r\nA: b\n\r\n", Refused(Trailer)),
        ("0\r\nA: \0\r\n\r\n", Refused(Trailer)),
        ("0\r\n\n", Refused(Trailer)),
        ("0\r\n\r\r\n", Refused(Trailer)),
        // Missing ends.
        ("5\r\nhello\r\n0\r\n", Waits),
        ("5\r\nhello\r\n0\r\n\r", Waits),
    ];
    for (body, expected) in rows {
        let answer = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{body}");
        verify(GET, answer.as_bytes(), false, Settings::default(), expected);
    }
}

#[test]
fn the_limits_beside_the_chunks_are_exact() {
    let answer = |body: &str| {
        let answer = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{body}");
        answer.into_bytes()
    };
    let check = |body: &str, expected| {
        verify(GET, &answer(body), false, Settings::default(), expected);
    };
    let too_long = Refused(Refusal::ChunkLine);
    let size = |digits: usize| format!("{}1\r\na\r\n", "0".repeat(digits - 1));
    let end = "0\r\n\r\n";
    // This limit is one for each size.
    check(&(size(MOST_SIZE).repeat(2) + end), Again(200, "aa"));
    check(&size(MOST_SIZE + 1), too_long);
    check(&format!("1{}", " ".repeat(MOST_SIZE)), too_long);
    // This one is for all extensions together, with the semicolons.
    let half = |more: usize| format!("1;{}\r\na\r\n", "x".repeat(MOST_EXTENSIONS / 2 - 1 + more));
    check(&(half(0).repeat(2) + end), Again(200, "aa"));
    check(&(half(0) + &half(1) + end), too_long);
    // And these are for all trailers.
    let trailers = |bytes: usize| {
        let more = "x".repeat(bytes - 12);
        format!("0\r\nA: b\r\nCD: {more}\r\n\r\n")
    };
    let too_large = Refused(Refusal::TrailersTooLarge);
    check(&trailers(MOST_TRAILER_BYTES), Again(200, ""));
    check(&trailers(MOST_TRAILER_BYTES + 1), too_large);
    let many = |lines: usize| format!("0\r\n{}\r\n", "A:\r\n".repeat(lines));
    check(&many(MOST_TRAILERS), Again(200, ""));
    check(&many(MOST_TRAILERS + 1), too_large);
}

#[test]
fn an_answer_that_stops_too_early_never_looks_complete() {
    closing(&[
        ("", Closed),
        ("HTTP", Cut),
        ("HTTP/1.1 200", Cut),
        ("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n", Cut),
        ("HTTP/1.1 100 Continue\r\n\r\n", Cut),
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", Cut),
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhell", Cut),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", Cut),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
            Cut,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n",
            Cut,
        ),
        // Here the end of the connection is the end of the body.
        ("HTTP/1.1 200 OK\r\n\r\n", Once(200, "")),
        ("HTTP/1.1 200 OK\r\n\r\nhello", Once(200, "hello")),
        ("HTTP/1.0 200 OK\r\n\r\nhello", Once(200, "hello")),
        (
            "HTTP/1.1 200 OK\r\nConnection: keep-alive\r\n\r\nhello",
            Once(200, "hello"),
        ),
        // And here it follows a complete answer.
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
            Once(200, "hello"),
        ),
    ]);
}

#[test]
fn a_connection_is_used_again_only_when_both_sides_want_it() {
    for (version, connection, again) in [
        ("1.1", "", true),
        ("1.1", "Connection: keep-alive\r\n", true),
        ("1.1", "Connection: close\r\n", false),
        ("1.1", "Connection: x, CLOSE\r\n", false),
        ("1.1", "Connection: x\r\nConnection: close\r\n", false),
        ("1.1", "Connection: keep-alive, close\r\n", false),
        ("1.1", "Connection: closed\r\n", true),
        ("1.0", "", false),
        ("1.0", "Connection: Keep-Alive\r\n", true),
        (
            "1.0",
            "Connection: keep-alive\r\nConnection: close\r\n",
            false,
        ),
    ] {
        let expected = if again {
            Again(200, "hi")
        } else {
            Once(200, "hi")
        };
        let answer = format!("HTTP/{version} 200 OK\r\n{connection}Content-Length: 2\r\n\r\nhi");
        verify(GET, answer.as_bytes(), false, Settings::default(), expected);
        // More than the answer, whoever sent it.
        let expected = Once(200, "hi");
        for more in ["\r\n", "x", "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"] {
            let answer = format!("{answer}{more}");
            verify(GET, answer.as_bytes(), false, Settings::default(), expected);
        }
    }
    // The request can end it too.
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    let wire = Wire::new(script(answer, &[], false), usize::MAX);
    let mut request = request("GET", None, b"");
    let close = "close".parse().unwrap();
    request.headers_mut().insert("connection", close);
    let (outcome, _) = exchange(Connection::new(wire), request, Settings::default());
    assert!(outcome.error.is_none() && outcome.connection.is_none());
}

#[test]
fn a_kept_connection_still_sends_http_1_1_after_an_http_1_0_answer() {
    let get = b"GET / HTTP/1.1\r\nhost: example.com\r\n\r\n";
    let old = b"HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 0\r\n\r\n";
    let steps = [
        Step::Hear(get.len()),
        Step::Say(old.to_vec()),
        Step::Hear(get.len() * 2),
        Step::Say(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()),
    ];
    let wire = Wire::new(steps, usize::MAX);
    let heard = wire.heard();
    let ask = |connection| exchange(connection, request("GET", None, b""), Settings::default());
    let (first, _) = ask(Connection::new(wire));
    let (next, ended) = ask(first.connection.unwrap());
    assert!(ended && next.error.is_none());
    assert_eq!(next.head.unwrap().status(), 204);
    assert_eq!(*heard.lock().unwrap(), get.repeat(2));
}

#[test]
fn bytes_pass_only_after_an_upgrade_that_was_asked_for() {
    let switch = |headers: &str| format!("HTTP/1.1 101 Switching Protocols\r\n{headers}\r\n");
    let good = switch("Connection: upgrade\r\nUpgrade: WebSocket\r\n") + "\x01\x02raw";
    let refused = Refused(Refusal::Upgrade);
    for (asked, answer, expected) in [
        (UPGRADE, good.clone(), Tunnel("\x01\x02raw")),
        (
            ("GET", Some("h2c, websocket")),
            good.clone(),
            Tunnel("\x01\x02raw"),
        ),
        (GET, good, refused),
        (UPGRADE, switch(""), refused),
        (UPGRADE, switch("Upgrade:\r\n"), refused),
        (UPGRADE, switch("Upgrade: h2c\r\n"), refused),
        (UPGRADE, switch("Upgrade: websocket, h2c\r\n"), refused),
        (
            UPGRADE,
            switch("Upgrade: websocket, websocket\r\n"),
            Tunnel(""),
        ),
        (
            UPGRADE,
            switch("Upgrade: websocket\r\nContent-Length: 5\r\n"),
            Refused(Refusal::InterimBody),
        ),
        (
            UPGRADE,
            "HTTP/1.0 101 X\r\nUpgrade: websocket\r\n\r\n".into(),
            refused,
        ),
        // The application says no. Nobody knows what it makes of the next bytes.
        (
            UPGRADE,
            "HTTP/1.1 426 No\r\nContent-Length: 2\r\n\r\nno".into(),
            Once(426, "no"),
        ),
        (
            UPGRADE,
            "HTTP/1.1 200 OK\r\nUpgrade: websocket\r\nContent-Length: 0\r\n\r\n".into(),
            Once(200, ""),
        ),
    ] {
        verify(
            asked,
            answer.as_bytes(),
            false,
            Settings::default(),
            expected,
        );
    }
}

/// nginx/nginx 1830. The head ends exactly where a read ends, and near that.
#[test]
fn an_upgrade_works_when_its_head_fills_a_read() {
    const READ: usize = 256;
    let settings = Settings {
        part_bytes: READ,
        ..Settings::default()
    };
    let start = "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nX-Pad: ";
    for length in [
        READ - 1,
        READ,
        READ + 1,
        2 * READ - 1,
        2 * READ,
        2 * READ + 1,
    ] {
        let pad = "a".repeat(length - start.len() - 4);
        let head = format!("{start}{pad}\r\n\r\n").into_bytes();
        // Alone, because the application can wait for the first message of the visitor, or
        // together with a message of its own.
        for more in ["", "late"] {
            let answer = [&head[..], more.as_bytes()].concat();
            let wire = Wire::new([Step::Hear(1), Step::Say(answer)], usize::MAX);
            let request = request("GET", Some("websocket"), b"");
            let mut exchange = Connection::new(wire).send(request, settings).unwrap();
            let status = run(async { exchange.head().await.unwrap().status() });
            assert_eq!(status.map(|status| status.as_u16()), Some(101), "{length}");
            let (mut wire, first) = exchange.into_tunnel().unwrap();
            let mut bytes = first.to_vec();
            let read = run(async {
                while bytes.len() < more.len() {
                    assert_ne!(wire.read_buf(&mut bytes).await.unwrap(), 0);
                }
            });
            assert!(read.is_some(), "{length}");
            assert_eq!(bytes, more.as_bytes(), "{length}");
        }
    }
}

#[test]
fn the_head_arrives_as_the_application_wrote_it() {
    let answer =
        b"HTTP/1.1 201 Made \xe9 \r\nSet-Cookie: a=1\r\nX-A: \t b c \r\nset-cookie: b=2\r\n\
        Content-Length: 1\r\nContent-Length: 1\r\n\r\nx";
    for separate_values in [false, true] {
        let settings = Settings {
            separate_values,
            ..Settings::default()
        };
        let wire = Wire::new(script(answer, &[], false), usize::MAX);
        let (outcome, _) = exchange(Connection::new(wire), request("GET", None, b""), settings);
        let head = outcome.head.unwrap();
        let reason = head.extensions().get::<Reason>().unwrap();
        assert_eq!(reason.as_bytes(), b"Made \xe9 ");
        let cookies: Vec<_> = head.headers().get_all("set-cookie").iter().collect();
        assert_eq!(cookies, ["a=1", "b=2"]);
        assert_eq!(head.headers()["x-a"], "b c");
        // One length for whoever reads it next.
        assert_eq!(head.headers().get_all("content-length").iter().count(), 1);
        assert_eq!(head.headers().len(), 4);
    }
    let usual = b"HTTP/1.0 404 Not Found\r\n\r\n";
    let wire = Wire::new(script(usual, &[], true), usize::MAX);
    let request = request("GET", None, b"");
    let (outcome, _) = exchange(Connection::new(wire), request, Settings::default());
    let head = outcome.head.unwrap();
    assert!(head.extensions().is_empty());
    assert_eq!(head.version(), http::Version::HTTP_10);
}

#[test]
fn a_request_is_written_in_one_way_only() {
    let answer = script(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", &[], false);
    let send = |request: Request<Full<Bytes>>| {
        let wire = Wire::new(answer.clone(), usize::MAX);
        let heard = wire.heard();
        let (outcome, _) = exchange(Connection::new(wire), request, Settings::default());
        let heard = String::from_utf8(heard.lock().unwrap().clone()).unwrap();
        (heard, outcome.error)
    };
    let build = |method: &str, target: &str, headers: &[(&str, &str)], body: &'static str| {
        let mut request = Request::builder().method(method).uri(target);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(Full::from(body)).unwrap()
    };
    let host = ("Host", "example.com");
    for (request, expected) in [
        (
            build("GET", "/a?b=c", &[host, ("X-A", "1"), ("x-a", "2")], ""),
            "GET /a?b=c HTTP/1.1\r\nhost: example.com\r\nx-a: 1\r\nx-a: 2\r\n\r\n",
        ),
        (
            // A query without a path, as `http://example.com?a` has it.
            {
                let mut request = build("GET", "/", &[host], "");
                let url: http::Uri = "http://example.com?a".parse().unwrap();
                *request.uri_mut() = url.path_and_query().unwrap().clone().into();
                request
            },
            "GET /?a HTTP/1.1\r\nhost: example.com\r\n\r\n",
        ),
        (
            build("OPTIONS", "*", &[host], ""),
            "OPTIONS * HTTP/1.1\r\nhost: example.com\r\n\r\n",
        ),
        (
            build("POST", "/", &[host], "abc"),
            "POST / HTTP/1.1\r\nhost: example.com\r\ncontent-length: 3\r\n\r\nabc",
        ),
        (
            build("POST", "/", &[host, ("Content-Length", "3")], "abc"),
            "POST / HTTP/1.1\r\nhost: example.com\r\ncontent-length: 3\r\n\r\nabc",
        ),
        (
            build("POST", "/", &[host, ("Content-Length", "0")], ""),
            "POST / HTTP/1.1\r\nhost: example.com\r\ncontent-length: 0\r\n\r\n",
        ),
        (
            build("PATCH", "/", &[host], ""),
            "PATCH / HTTP/1.1\r\nhost: example.com\r\ncontent-length: 0\r\n\r\n",
        ),
        (
            build("DELETE", "/", &[host], ""),
            "DELETE / HTTP/1.1\r\nhost: example.com\r\n\r\n",
        ),
        (
            build("DELETE", "/", &[host], "abc"),
            "DELETE / HTTP/1.1\r\nhost: example.com\r\ncontent-length: 3\r\n\r\nabc",
        ),
    ] {
        let (heard, error) = send(request);
        assert_eq!(heard, expected);
        assert!(error.is_none(), "{error:?}");
    }
    for request in [
        build("GET", "/", &[], ""),
        build("GET", "/", &[host, host], ""),
        build("GET", "http://example.com/", &[host], ""),
        build("CONNECT", "example.com:443", &[host], ""),
        build(
            "POST",
            "/",
            &[host, ("Transfer-Encoding", "chunked")],
            "abc",
        ),
        build("POST", "/", &[host, ("Content-Length", "+3")], "abc"),
        build("POST", "/", &[host, ("Content-Length", "3, 3")], "abc"),
        build(
            "POST",
            "/",
            &[host, ("Content-Length", "3"), ("Content-Length", "3")],
            "abc",
        ),
        build("POST", "/", &[host, ("Content-Length", "2")], "abc"),
        build("POST", "/", &[host, ("Content-Length", "4")], "abc"),
        build("POST", "/", &[host, ("Content-Length", "4")], ""),
    ] {
        let what = format!("{request:?}");
        let (heard, error) = send(request);
        assert_eq!(heard, "", "{what}");
        assert!(
            matches!(error, Some(Error::Invalid(_) | Error::UploadLength)),
            "{what}"
        );
    }
}

#[test]
fn a_connection_that_spoke_or_closed_gives_the_request_back() {
    for first in [Step::Say(b"HTTP/1.1 200 OK\r\n".to_vec()), Step::Close] {
        let wire = Wire::new([first], usize::MAX);
        let heard = wire.heard();
        let request = request("POST", None, b"abc");
        let mut exchange = Connection::new(wire)
            .send(request, Settings::default())
            .unwrap();
        let error = run(exchange.head()).unwrap().unwrap_err();
        assert!(matches!(error, Error::Unsent), "{error:?}");
        assert!(heard.lock().unwrap().is_empty());
        let request = exchange.into_request().unwrap();
        assert_eq!(request.headers()["host"], "example.com");
        // It is as good as new.
        let answer = script(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", &[], false);
        let wire = Wire::new(answer, usize::MAX);
        let heard = wire.heard();
        let (outcome, _) =
            super::invariants::exchange(Connection::new(wire), request, Settings::default());
        assert!(outcome.error.is_none());
        assert!(heard.lock().unwrap().ends_with(b"\r\n\r\nabc"));
    }
}

#[test]
fn the_application_gets_the_version_of_this_connection() {
    let wire = Wire::new(
        script(b"HTTP/1.1 204 No Content\r\n\r\n", &[], false),
        usize::MAX,
    );
    let heard = wire.heard();
    let mut request = request("GET", None, b"");
    *request.version_mut() = http::Version::HTTP_10;
    let (outcome, ended) = exchange(Connection::new(wire), request, Settings::default());
    assert!(ended && outcome.error.is_none());
    assert_eq!(
        &heard.lock().unwrap()[..],
        b"GET / HTTP/1.1\r\nhost: example.com\r\n\r\n"
    );
}

#[test]
fn a_padded_length_and_the_last_field_fit_the_answer_head() {
    use crate::invariants::read_head;
    use pitu_http::answer::{Asked, Framing};

    let settings = Settings::default();
    for (count, extra, expected) in [
        (100, 0, Ok(Framing::Length(1))),
        (101, 0, Err(Refusal::TooManyHeaders)),
        (100, 1, Err(Refusal::HeadTooLarge)),
    ] {
        let fields = "A: b\r\n".repeat(count - 1);
        let start = format!("HTTP/1.1 200 OK\r\n{fields}Content-Length: ");
        let end = b"1\r\n\r\n";
        let padding = "0".repeat(settings.head_bytes + extra - start.len() - end.len());
        let parts = [start.as_bytes(), padding.as_bytes(), end];
        let result = read_head(&parts, &Asked::default(), &settings);
        assert_eq!(result.map(|head| head.unwrap().0.framing), expected);
    }
}

#[test]
fn a_partial_head_cannot_be_repeated() {
    for end in [Step::Close, Step::Fail(std::io::ErrorKind::ConnectionReset)] {
        for bite in 1..b"GET / HTTP/1.1\r\nhost: example.com\r\n\r\n".len() {
            let wire = Wire::new([Step::Hear(1), end.clone()], bite);
            let mut exchange = Connection::new(wire)
                .send(request("GET", None, b""), Settings::default())
                .unwrap();
            exchange.keep_head();
            assert!(run(exchange.head()).unwrap().is_err());
            assert_eq!(exchange.sent_bytes(), bite as u64);
            assert!(exchange.into_repeat().is_none(), "{end:?} after {bite}");
        }
    }
}

#[test]
fn a_failed_flush_does_not_decide_whether_the_new_connection_can_be_kept() {
    for close in [false, true] {
        let mut ask = request("GET", None, b"");
        if close {
            ask.headers_mut()
                .insert("connection", "close".parse().unwrap());
        }
        let wire = Wire::new([Step::BreakFlush, Step::Close], usize::MAX);
        let mut exchange = Connection::new(wire)
            .send(ask, Settings::default())
            .unwrap();
        exchange.keep_head();
        assert!(matches!(run(exchange.head()), Some(Err(Error::Closed))));
        let steps = script(b"HTTP/1.1 204 No Content\r\n\r\n", &[], false);
        let send = exchange.into_repeat().unwrap();
        let mut second = send(Connection::new(Wire::new(steps, usize::MAX)));
        assert_eq!(run(second.head()).unwrap().unwrap().status(), 204);
        assert_eq!(second.into_connection().is_some(), !close);
    }
}

#[test]
fn a_reset_can_repeat_a_complete_head_but_never_an_answer_byte() {
    use std::io::ErrorKind::{ConnectionReset, Other, TimedOut};

    for (method, body, protocol, prefix, kind, allowed) in [
        ("GET", "", None, "", ConnectionReset, true),
        ("HEAD", "", None, "", ConnectionReset, true),
        ("GET", "", None, "H", ConnectionReset, false),
        (
            "GET",
            "",
            None,
            "HTTP/1.1 103 Early Hints\r\n\r\n",
            ConnectionReset,
            false,
        ),
        ("GET", "", None, "", TimedOut, false),
        ("GET", "", None, "", Other, false),
        ("GET", "body", None, "", ConnectionReset, false),
        ("HEAD", "body", None, "", ConnectionReset, false),
        ("GET", "", Some("websocket"), "", ConnectionReset, false),
        ("POST", "", None, "", ConnectionReset, false),
        ("PUT", "", None, "", ConnectionReset, false),
    ] {
        let ask = request(method, protocol, body.as_bytes());
        let steps = [
            Step::Hear(1),
            Step::Say(prefix.as_bytes().to_vec()),
            Step::Fail(kind),
        ];
        let mut exchange = Connection::new(Wire::new(steps, usize::MAX))
            .send(ask, Settings::default())
            .unwrap();
        exchange.keep_head();
        assert!(run(exchange.head()).unwrap().is_err());
        let send = exchange.into_repeat();
        assert_eq!(send.is_some(), allowed, "{method} {prefix:?} {kind:?}");
        if let Some(send) = send {
            let second = Wire::new([Step::Hear(1), Step::Close], usize::MAX);
            let heard = second.heard();
            let mut exchange = send(Connection::new(second));
            assert!(matches!(run(exchange.head()), Some(Err(Error::Closed))));
            let expected = format!("{method} / HTTP/1.1\r\nhost: example.com\r\n\r\n");
            assert_eq!(&*heard.lock().unwrap(), expected.as_bytes());
            assert!(exchange.into_repeat().is_none());
        }
    }
}
