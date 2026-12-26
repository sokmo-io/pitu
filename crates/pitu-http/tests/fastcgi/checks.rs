//! What must hold for any bytes from PHP-FPM, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz target `fastcgi` share these checks. Each
//! function panics when an invariant is broken.

#[allow(
    dead_code,
    reason = "the checks of the other client are not needed here"
)]
#[path = "../client/invariants.rs"]
pub mod wire;

use bytes::Bytes;
use http::Response;
use http_body_util::Full;
use pitu_http::fastcgi::{Exchange, Params, Piece, Records};
use pitu_http::{Error, Refusal, Settings};

use wire::{Step, Wire, run, script};

/// The start of a record.
pub fn record(kind: u8, content: &[u8]) -> Vec<u8> {
    let length = u16::try_from(content.len()).unwrap();
    let mut record = vec![1, kind, 0, 1, 0, 0, 0, 0];
    record[4..6].copy_from_slice(&length.to_be_bytes());
    record.extend_from_slice(content);
    record
}

/// The good end of a request.
pub fn end() -> Vec<u8> {
    record(3, &[0; 8])
}

/// What records say when somebody reads them who is simple on purpose.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Told {
    pub out: Vec<u8>,
    pub errors: Vec<u8>,
    pub ended: bool,
}

/// Read as many whole records as there are. An error comes after everything before it.
fn simple(mut bytes: &[u8]) -> (Told, bool) {
    let mut told = Told::default();
    while bytes.len() >= 8 {
        let length = usize::from(bytes[4]) * 256 + usize::from(bytes[5]);
        let is_known = bytes[1] == 6 || bytes[1] == 7 || (bytes[1] == 3 && length == 8);
        if bytes[0] != 1 || bytes[2..4] != [0, 1] || !is_known {
            return (told, true);
        }
        let content = &bytes[8..bytes.len().min(8 + length)];
        match bytes[1] {
            6 => told.out.extend_from_slice(content),
            7 => told.errors.extend_from_slice(content),
            _ if content.len() < 8 => return (told, false),
            _ if content[4] != 0 => return (told, true),
            _ => {
                told.ended = true;
                return (told, false);
            }
        }
        let whole = 8 + length + usize::from(bytes[6]);
        bytes = bytes.get(whole..).unwrap_or_default();
    }
    (told, false)
}

fn read(parts: &[&[u8]]) -> (Told, bool) {
    let (mut records, mut told) = (Records::default(), Told::default());
    for part in parts {
        let mut rest = *part;
        loop {
            match records.next(&mut rest) {
                Ok(Some(Piece::Out(piece))) => {
                    assert_ne!(piece, b"");
                    told.out.extend_from_slice(piece);
                }
                Ok(Some(Piece::Error(piece))) => told.errors.extend_from_slice(piece),
                Ok(Some(Piece::End)) => {
                    assert!(!told.ended, "two ends");
                    told.ended = true;
                }
                Ok(None) => break,
                Err(refusal) => {
                    assert_eq!(refusal, Refusal::Record);
                    return (told, true);
                }
            }
        }
        assert!(rest.is_empty() || told.ended);
        assert_eq!(records.is_end(), told.ended);
    }
    (told, false)
}

/// Check the records at the start of `input`. Returns whether they came to a good end, or
/// `None` if they have none.
pub fn check_records(input: &[u8]) -> Option<bool> {
    let expected = simple(input);
    for size in [1, 3, 8, 13, usize::MAX] {
        let parts: Vec<_> = input.chunks(size.min(input.len().max(1))).collect();
        assert_eq!(read(&parts), expected, "in parts of {size}");
    }
    let (told, is_refused) = expected;
    match (told.ended, is_refused) {
        (true, _) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    }
}

/// How an exchange ended.
#[derive(Debug, Default)]
pub struct Outcome {
    pub head: Option<Response<()>>,
    pub body: Vec<u8>,
    pub error: Option<Error>,
    pub said: Vec<u8>,
    /// PHP-FPM fell silent.
    pub waits: bool,
}

/// A request that has `ready` at once and `rest` from its body.
pub fn exchange(
    wire: Wire,
    is_head: bool,
    (ready, rest): (&[u8], Option<&[u8]>),
    settings: Settings,
) -> Exchange<Wire, Full<Bytes>> {
    let mut params = Params::new();
    params.add(b"REQUEST_METHOD", b"POST").unwrap();
    let length = ready.len() + rest.map_or(0, <[u8]>::len);
    let body = rest.map(|rest| Full::new(Bytes::copy_from_slice(rest)));
    let ready = Bytes::copy_from_slice(ready);
    let length = u64::try_from(length).unwrap();
    Exchange::new(wire, params, is_head, ready, body, length, settings).unwrap()
}

/// Do all of an exchange.
pub fn whole(exchange: &mut Exchange<Wire, Full<Bytes>>, part_bytes: usize) -> Outcome {
    let mut outcome = Outcome::default();
    let ended = run(async {
        outcome.head = Some(exchange.head().await?);
        while let Some(part) = exchange.data().await {
            let part = part?;
            assert!(!part.is_empty() && part.len() <= part_bytes);
            assert!(!exchange.is_end_stream() || exchange.data().await.is_none());
            outcome.body.extend_from_slice(&part);
        }
        assert!(exchange.is_end_stream());
        std::future::poll_fn(|cx| exchange.poll_end(cx)).await
    });
    match ended {
        None => outcome.waits = true,
        Some(Ok(())) => assert!(exchange.is_over()),
        Some(Err(error)) => outcome.error = Some(error),
    }
    outcome.said = exchange.take_said(true);
    outcome
}

/// Check everything that one connection does with the bytes of PHP-FPM. The first bytes of
/// `input` say how to ask and where to cut the rest.
///
/// Returns whether the answer was accepted, or `None` if it has no end.
pub fn check_exchange(input: &[u8]) -> Option<bool> {
    let (&[kind, bite, first, second], answer) = input.split_first_chunk()?;
    let is_head = kind & 1 != 0;
    let close = kind & 2 != 0;
    let settings = Settings {
        head_bytes: 1024,
        headers: 20,
        part_bytes: 64 * 1024,
        separate_values: kind & 4 != 0,
    };
    let once = |cuts: &[usize], part_bytes: usize, bite| {
        let wire = Wire::new(script(answer, cuts, close), bite);
        let heard = wire.heard();
        let settings = Settings {
            part_bytes,
            ..settings
        };
        let mut exchange = exchange(wire, is_head, (b"abc", Some(b"defgh")), settings);
        let outcome = whole(&mut exchange, part_bytes);
        let heard = heard.lock().unwrap().clone();
        (outcome, heard)
    };
    let (plain, sent) = once(&[], 64 * 1024, usize::MAX);
    let first = usize::from(first);
    let cuts = [first, first + 1 + usize::from(second)];
    let slow = 1 + usize::from(bite);
    for (part_bytes, bite) in [(64 * 1024, usize::MAX), (5, usize::MAX), (5, slow)] {
        let (cut, heard) = once(&cuts, part_bytes, bite);
        // Whoever takes little gets less of the request before the end of an answer.
        assert!(sent.starts_with(&heard) || heard.starts_with(&sent));
        // Which of two mistakes is found first depends on what arrives together.
        let error = |outcome: &Outcome| (outcome.error.is_some(), outcome.waits);
        assert_eq!(error(&cut), error(&plain));
        if plain.error.is_none() {
            assert_eq!(format!("{:?}", cut.head), format!("{:?}", plain.head));
            assert_eq!((&cut.body, &cut.said), (&plain.body, &plain.said));
        }
    }

    let (told, is_refused) = simple(answer);
    assert!(told.errors.starts_with(&plain.said) && plain.said.len() <= 8 * 1024);
    if plain.waits {
        assert!(!told.ended && !close);
        return None;
    }
    if plain.error.is_some() {
        return Some(false);
    }
    // Only the last record is a good end.
    assert!(told.ended && !is_refused);
    let head = plain.head.unwrap();
    let out = [b"\r\n", &told.out[..]].concat();
    let start = out.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
    let mut body = &out[start..];
    assert!(head.status().as_u16() >= 200);
    assert!(!head.headers().contains_key("status"));
    assert!(!head.headers().contains_key("transfer-encoding"));
    let lengths: Vec<_> = head.headers().get_all("content-length").iter().collect();
    assert!(lengths.len() <= 1);
    if is_head || [204, 304].contains(&head.status().as_u16()) {
        body = b"";
    } else if let Some(length) = lengths.first() {
        let length: usize = length.to_str().unwrap().parse().unwrap();
        // An answer that is too short is an error, and what is too much never leaves.
        body = &body[..length];
    }
    assert_eq!(plain.body, body);
    Some(true)
}

/// A script of PHP-FPM that answers once the whole request arrived.
pub fn answers(request: usize, answer: &[u8]) -> [Step; 2] {
    [Step::Hear(request), Step::Say(answer.to_vec())]
}
