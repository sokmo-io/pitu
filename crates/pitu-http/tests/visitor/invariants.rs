//! What must hold for any bytes from a visitor, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz target `visitor` share these
//! checks. Each function panics when an invariant is broken.

use std::fmt::Write;

use bytes::BytesMut;
use http::Version;
use pitu_http::Refusal;
use pitu_http::request::{Body, Framing, Head, Limits, MOST_LENGTH, Reader};

/// Small enough that generated input reaches them.
pub const SMALL: Limits = Limits {
    head_bytes: 1024,
    headers: 20,
};

/// One request on a connection.
#[derive(Debug)]
pub struct Seen {
    pub head: Head,
    /// Where the request before it ended and where its own head ends, counted from the
    /// first byte.
    pub start: usize,
    pub head_end: usize,
    pub body: Vec<u8>,
    /// Where its body ended, if all of it arrived.
    pub end: Option<usize>,
}

/// Why nothing more was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// More bytes could come.
    Waits,
    /// The last request was the last one of the connection.
    Closes,
    Refused(Refusal),
}

/// Read every request in `parts`, as a server does that answers each of them.
pub fn read(parts: &[&[u8]], limits: &Limits) -> (Vec<Seen>, End) {
    let mut seen: Vec<Seen> = Vec::new();
    let (mut reader, mut bytes, mut arrived) = (Reader::default(), BytesMut::new(), 0);
    let mut body: Option<Body> = None;
    for part in parts {
        bytes.extend_from_slice(part);
        arrived += part.len();
        loop {
            if let (Some(open), Some(last)) = (&mut body, seen.last_mut()) {
                let mut rest = &bytes[..];
                loop {
                    match open.next(&mut rest) {
                        Ok(Some(piece)) => {
                            assert_ne!(piece, b"");
                            last.body.extend_from_slice(piece);
                        }
                        Ok(None) => break,
                        Err(refusal) => return (seen, End::Refused(refusal)),
                    }
                }
                let left = rest.len();
                bytes = bytes.split_off(bytes.len() - left);
                if !open.is_end() {
                    assert_eq!(left, 0);
                    break;
                }
                last.end = Some(arrived - left);
                body = None;
                if !last.head.keep {
                    return (seen, End::Closes);
                }
            }
            match reader.read(&mut bytes, limits) {
                Ok(None) => break,
                Ok(Some(head)) => {
                    body = Some(Body::new(head.framing));
                    seen.push(Seen {
                        head,
                        start: seen.last().and_then(|last| last.end).unwrap_or(0),
                        head_end: arrived - bytes.len(),
                        body: Vec::new(),
                        end: None,
                    });
                }
                Err(refusal) => return (seen, End::Refused(refusal)),
            }
        }
    }
    (seen, End::Waits)
}

/// As text, so that two of them can be compared. Without the part of a broken body
/// that came through before the mistake, which depends on how it was cut.
fn describe((seen, end): &(Vec<Seen>, End)) -> String {
    let mut text = format!("{end:?}");
    for one in seen {
        let whole = one.end.map(|end| (end, &one.body));
        let place = (one.start, one.head_end);
        write!(text, "\n{:?} {place:?} {whole:?}", one.head).unwrap();
    }
    text
}

/// Check everything that is read from one connection. The first two bytes of
/// `input` say where to cut the rest.
///
/// Returns whether the last request was accepted, or `None` if nothing is complete.
pub fn check(input: &[u8]) -> Option<bool> {
    let (&[first, second], input) = input.split_first_chunk()?;
    let whole = read(&[input], &SMALL);
    let first = usize::from(first).min(input.len());
    let second = (first + usize::from(second)).min(input.len());
    let cut = [&input[..first], &input[first..second], &input[second..]];
    let single: Vec<_> = input.chunks(1).collect();
    let few: Vec<_> = input.chunks(7).collect();
    for parts in [&cut[..], &single, &few] {
        assert_eq!(describe(&read(parts, &SMALL)), describe(&whole));
    }
    let (seen, end) = &whole;
    let mut next = 0;
    for (at, one) in seen.iter().enumerate() {
        // Every byte belongs to exactly one request.
        assert_eq!(one.start, next);
        check_head(one, &input[one.start..one.head_end]);
        let Some(end) = one.end else {
            assert_eq!(at + 1, seen.len());
            break;
        };
        check_body(one, &input[one.head_end..end]);
        next = end;
        assert!(one.head.keep || at + 1 == seen.len());
    }
    match end {
        End::Refused(_) => Some(false),
        _ if seen.is_empty() => {
            assert!(input.len() < SMALL.head_bytes + 2);
            None
        }
        _ => Some(true),
    }
}

/// Compare a head with a reading of its bytes that is simple on purpose.
fn check_head(one: &Seen, bytes: &[u8]) {
    let Head {
        request,
        framing,
        keep,
        expects_continue,
        upgrade,
    } = &one.head;
    let bytes = bytes.strip_prefix(b"\r\n").unwrap_or(bytes);
    assert!(bytes.len() <= SMALL.head_bytes);
    let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
    let text = text.strip_suffix("\r\n\r\n").unwrap();
    let is_plain = |c: char| c == '\t' || !c.is_ascii_control();
    assert!(text.split("\r\n").all(|line| line.chars().all(is_plain)));
    let mut lines = text.split("\r\n");

    let first: Vec<_> = lines.next().unwrap().split(' ').collect();
    let [method, target, version] = first[..] else {
        panic!("{first:?}");
    };
    assert_eq!(request.method().as_str(), method);
    let is_new = version == "HTTP/1.1";
    assert!(is_new || version == "HTTP/1.0");
    assert_eq!(request.version() == Version::HTTP_11, is_new);
    assert!(!target.is_empty() && !target.contains(['#', '\t']));
    let is_path = target.starts_with('/') || (target == "*" && method == "OPTIONS");
    if is_path {
        let read = request.uri().path_and_query().unwrap().as_str();
        let read: String = read.bytes().map(char::from).collect();
        assert_eq!(read, target);
        assert!(request.uri().authority().is_none());
    } else {
        assert!(request.uri().authority().is_some());
        assert_eq!(method == "CONNECT", !target.contains("://"));
    }

    let lines: Vec<_> = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            assert!(!name.is_empty() && !name.contains([' ', '\t']), "{line:?}");
            let value = value.trim_matches([' ', '\t']);
            (name.to_lowercase(), value.to_lowercase())
        })
        .collect();
    assert!(lines.len() <= SMALL.headers);
    let lines_of = |wanted: &str| -> Vec<&str> {
        let lines = lines.iter().filter(|(name, _)| name == wanted);
        lines.map(|(_, value)| value.as_str()).collect()
    };
    let has = |name: &str, wanted: &str| {
        let mut members = lines_of(name).into_iter().flat_map(|line| line.split(','));
        members.any(|member| member.trim_matches([' ', '\t']) == wanted)
    };
    let hosts = lines_of("host").len();
    assert!(hosts == 1 || (hosts == 0 && !is_new));

    let (codings, lengths) = (lines_of("transfer-encoding"), lines_of("content-length"));
    let mut numbers: Vec<u64> = lengths.iter().map(|text| text.parse().unwrap()).collect();
    numbers.dedup();
    assert!(numbers.len() <= 1);
    assert_eq!(
        request.headers().get_all("content-length").iter().count(),
        numbers.len()
    );
    let expected = match (&codings[..], numbers.first()) {
        ([], None | Some(0)) => Framing::Empty,
        ([], Some(&length)) if length <= MOST_LENGTH => Framing::Length(length),
        (["chunked"], None) if is_new => Framing::Chunked,
        _ => panic!("{codings:?} {lengths:?} was accepted"),
    };
    assert_eq!(*framing, expected);
    let stays = is_new || has("connection", "keep-alive");
    let stays = stays && method != "CONNECT";
    assert_eq!(*keep, stays && !has("connection", "close"));
    let waits = is_new && expected != Framing::Empty && has("expect", "100-continue");
    assert_eq!(*expects_continue, waits);
    let offers = is_new && has("connection", "upgrade") && !lines_of("upgrade").is_empty();
    assert_eq!(*upgrade, offers);
}

/// Compare a complete body with a simple reading of the same bytes.
fn check_body(one: &Seen, bytes: &[u8]) {
    if one.head.framing != Framing::Chunked {
        assert_eq!(one.body, bytes);
        return;
    }
    let (mut rest, mut simple) = (bytes, Vec::new());
    loop {
        let end = rest.windows(2).position(|two| two == b"\r\n").unwrap();
        let line: String = rest[..end].iter().map(|&byte| char::from(byte)).collect();
        let size = line.split([';', ' ', '\t']).next().unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        rest = &rest[end + 2..];
        if size == 0 {
            break;
        }
        simple.extend_from_slice(&rest[..size]);
        assert_eq!(&rest[size..size + 2], b"\r\n");
        rest = &rest[size + 2..];
    }
    assert_eq!(simple, one.body);
    // The first empty line ends the trailers, and nothing after it was taken.
    let trailers = [b"\r\n", rest].concat();
    let end = trailers.windows(4).position(|four| four == b"\r\n\r\n");
    assert_eq!(end, Some(trailers.len() - 4));
}
