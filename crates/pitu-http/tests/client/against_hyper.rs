//! The same bytes for this client and for the one of hyper.

use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::pin;

use http::Response;
use http_body_util::BodyExt;
use hyper::client::conn::http1::handshake;
use hyper::ext::ReasonPhrase;
use hyper_util::rt::TokioIo;
use pitu_http::answer::Reason;
use pitu_http::{Connection, Settings};

use crate::hostile::{Random, answer};
use crate::invariants::{self, Wire, request, run, script};

/// What a client makes of an answer.
#[derive(Debug, PartialEq, Eq)]
enum Reading {
    Answer(Read),
    /// 101 was accepted.
    Tunnel,
    Refused(String),
    /// It waits for more bytes.
    Waits,
}
use Reading::{Answer, Refused, Tunnel, Waits};

#[derive(Debug, PartialEq, Eq)]
struct Read {
    reason: Vec<u8>,
    /// All of them as they came.
    lengths: Vec<String>,
    /// Version, status and the other headers.
    rest: String,
    body: Vec<u8>,
    /// Whether another request may follow.
    again: bool,
}

impl Read {
    fn new(head: &Response<impl Sized>, reason: Option<&[u8]>, body: Vec<u8>, again: bool) -> Self {
        let (status, mut headers) = (head.status(), head.headers().clone());
        let usual = status.canonical_reason().unwrap_or("").as_bytes();
        let lengths = headers.get_all("content-length").iter();
        let lengths = lengths.map(|length| String::from_utf8_lossy(length.as_bytes()).into_owned());
        let lengths = lengths.collect();
        headers.remove("content-length");
        Self {
            reason: reason.unwrap_or(usual).to_vec(),
            lengths,
            rest: format!("{:?} {status:?} {headers:?}", head.version()),
            body,
            again,
        }
    }

    /// Every length, as a number.
    fn numbers(&self) -> Vec<u64> {
        let members = self.lengths.iter().flat_map(|length| length.split(','));
        let numbers = members.map(|member| member.trim().parse().unwrap());
        numbers.collect()
    }
}

type Asked<'a> = (&'a str, Option<&'a str>);

fn wire(answer: &[u8], close: bool) -> Wire {
    Wire::new(script(answer, &[], close), usize::MAX)
}

fn ours((method, protocol): Asked<'_>, answer: &[u8], close: bool) -> Reading {
    let connection = Connection::new(wire(answer, close));
    let request = request(method, protocol, b"");
    let (outcome, ended) = invariants::exchange(connection, request, Settings::default());
    if let Some(error) = outcome.error {
        return Refused(format!("{error:?}"));
    }
    match outcome.head {
        Some(head) if ended => {
            if head.status() == 101 {
                return Tunnel;
            }
            let reason = head.extensions().get().map(Reason::as_bytes);
            let mut connection = outcome.connection;
            let again = connection
                .as_mut()
                .is_some_and(|connection| (0..4).all(|_| connection.is_quiet()));
            Answer(Read::new(&head, reason, outcome.body, again))
        }
        _ => Waits,
    }
}

fn hypers((method, protocol): Asked<'_>, answer: &[u8], close: bool) -> Reading {
    let request = request(method, protocol, b"");
    let reading = run(async {
        let io = TokioIo::new(wire(answer, close));
        let (mut sender, connection) = handshake(io).await.unwrap();
        // Without `with_upgrades` it cannot hand the socket over, but it still says
        // that the application switched.
        let mut connection = pin!(connection);
        let mut open = true;
        let asking = async {
            let mut response = match sender.send_request(request).await {
                Ok(response) => response,
                Err(error) => return Refused(format!("{error:?}")),
            };
            if response.status() == 101 {
                return Tunnel;
            }
            let mut body = Vec::new();
            while let Some(frame) = response.body_mut().frame().await {
                match frame {
                    Ok(frame) => body.extend(frame.into_data().unwrap_or_default()),
                    Err(error) => return Refused(format!("{error:?}")),
                }
            }
            let reason = response.extensions().get().map(ReasonPhrase::as_bytes);
            let reason = reason.map(<[u8]>::to_vec);
            // Let it find what follows the answer.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            let again = sender.ready().await.is_ok();
            Answer(Read::new(&response, reason.as_deref(), body, again))
        };
        let mut asking = pin!(asking);
        poll_fn(|cx| {
            if open && connection.as_mut().poll(cx).is_ready() {
                open = false;
                cx.waker().wake_by_ref();
            }
            asking.as_mut().poll(cx)
        })
        .await
    });
    reading.unwrap_or(Waits)
}

/// Every way in which the two may disagree. In none of them does only this client
/// accept an answer, or end a body at another byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Difference {
    /// hyper takes a line feed alone for the end of a line.
    LineFeed,
    /// hyper skips empty lines before an answer.
    EmptyLine,
    /// hyper does not look at the lengths of an answer without a body, so nobody
    /// notices that they contradict each other.
    UnseenLength,
    /// hyper drops the length when there is a transfer coding too.
    TwoFramings,
    /// hyper removes only `chunked` from a list of codings, or reads until the end
    /// of the connection. The visitor would get a body in a coding without a name.
    Coding,
    /// hyper reads the body of an interim answer as the next answer.
    InterimBody,
    /// hyper leaves it to its caller whether somebody asked for a 101.
    Upgrade,
    /// The limits beside the chunks are lower here.
    ChunkLimits,
    /// hyper allows control characters in an extension.
    ExtensionText,
    /// hyper looks at the trailers once their end arrived.
    Sooner,
    /// hyper finds the mistake in a line before the line ends. Here the head has to
    /// be complete, so a limit on time may come first.
    Later,
    /// hyper drops a reason that has other characters than ASCII.
    Reason,
    /// hyper hands out a repeated length as often as it came.
    RepeatedLength,
    /// hyper uses the connection again although the headers announced a body that
    /// the answer cannot have, or left its length open after HEAD, the request asked for an upgrade, or an interim answer
    /// wanted to end the connection.
    Again,
}

/// Compare both. `None` means that they agree. A difference without an explanation
/// is a panic.
fn difference(asked: Asked<'_>, answer: &[u8], close: bool) -> Option<Difference> {
    let (ours, hypers) = (ours(asked, answer, close), hypers(asked, answer, close));
    let unexplained = || -> ! {
        let answer = answer.escape_ascii();
        panic!("{asked:?} \"{answer}\"\nours:  {ours:?}\nhyper: {hypers:?}")
    };
    let text: String = answer.iter().map(|&byte| char::from(byte)).collect();
    let found = match (&ours, &hypers) {
        (Refused(_), Refused(_)) => return None,
        _ if ours == hypers => return None,
        (Refused(error), _) => match &**error {
            "Refused(LineEnd)" => Difference::LineFeed,
            "Refused(StatusLine)" if text.starts_with(['\r', '\n']) => Difference::EmptyLine,
            "Refused(StatusLine)" if text.contains("\n\r\n\r") => Difference::EmptyLine,
            "Refused(StatusLine)" if text.contains("\n\r\n\n") => Difference::EmptyLine,
            "Refused(Length)" => {
                let bodiless = ["1 1", "0 1", "1 204", "0 204", "1 304", "0 304"];
                let bodiless = bodiless
                    .iter()
                    .any(|code| text.contains(&format!("HTTP/1.{code}")));
                if asked.0 != "HEAD" && !bodiless {
                    unexplained();
                }
                Difference::UnseenLength
            }
            "Refused(TwoFramings)" => Difference::TwoFramings,
            "Refused(TransferCoding)" => Difference::Coding,
            "Refused(InterimBody)" => Difference::InterimBody,
            "Refused(Upgrade)" => Difference::Upgrade,
            "Refused(Trailer)" if hypers == Waits => Difference::Sooner,
            "Refused(ChunkLine)" | "Refused(TrailersTooLarge)" => Difference::ChunkLimits,
            "Refused(ChunkSize)" if text.contains(';') => Difference::ExtensionText,
            _ => unexplained(),
        },
        (Waits, Refused(_)) if !close => Difference::Later,
        (Answer(mine), Answer(other)) => {
            let same = Read {
                reason: other.reason.clone(),
                lengths: other.lengths.clone(),
                again: other.again,
                rest: mine.rest.clone(),
                body: mine.body.clone(),
            };
            if same != *other {
                unexplained();
            }
            if mine.again != other.again {
                let announced = *mine.lengths != ["0"] && !mine.lengths.is_empty();
                let announced = announced || mine.rest.contains("\"transfer-encoding\"");
                let announced = announced || asked.0 == "HEAD" && mine.lengths.is_empty();
                let interim = ["HTTP/1.0 1", "HTTP/1.1 1"];
                let interim = interim.iter().any(|start| text.starts_with(start));
                let explained = interim || asked.1.is_some() || (announced && mine.body.is_empty());
                // Only ever in this direction.
                if mine.again || !explained {
                    unexplained();
                }
                Difference::Again
            } else if mine.reason != other.reason {
                if mine.reason.is_ascii() {
                    unexplained();
                }
                Difference::Reason
            } else {
                let mut numbers = other.numbers();
                numbers.dedup();
                if numbers != mine.numbers() {
                    unexplained();
                }
                Difference::RepeatedLength
            }
        }
        _ => unexplained(),
    };
    Some(found)
}

/// Compare a row of another test, whatever comes out.
pub fn check(asked: Asked<'_>, answer: &[u8], close: bool) {
    let _ = difference(asked, answer, close);
}

#[test]
fn every_disagreement_is_known() {
    use Difference::*;
    const GET: Asked<'_> = ("GET", None);
    const UPGRADE: Asked<'_> = ("GET", Some("websocket"));
    let coding = "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    let extension = "x".repeat(9000);
    for (asked, answer, expected) in [
        (GET, "HTTP/1.1 200 OK\nContent-Length: 0\n\n", LineFeed),
        (
            GET,
            "\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            EmptyLine,
        ),
        (
            GET,
            "HTTP/1.1 304 X\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
            UnseenLength,
        ),
        (
            GET,
            "HTTP/1.1 204 X\r\nContent-Length: +5\r\n\r\n",
            UnseenLength,
        ),
        (
            GET,
            &format!("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n{coding}"),
            TwoFramings,
        ),
        (
            GET,
            &format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n{coding}"),
            Coding,
        ),
        (
            GET,
            &format!("HTTP/1.1 100 X\r\nContent-Length: 5\r\n\r\nHTTP/1.1 200 OK\r\n{coding}"),
            InterimBody,
        ),
        (GET, "HTTP/1.1 101 X\r\nUpgrade: websocket\r\n\r\n", Upgrade),
        (UPGRADE, "HTTP/1.1 101 X\r\nUpgrade: h2c\r\n\r\n", Upgrade),
        (UPGRADE, "HTTP/1.1 101 X\r\n\r\n", Upgrade),
        (
            GET,
            &format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;{extension}\r\na\r\n0\r\n\r\n"
            ),
            ChunkLimits,
        ),
        (
            GET,
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;\0\r\na\r\n0\r\n\r\n",
            ExtensionText,
        ),
        (
            GET,
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nA\r\n",
            Sooner,
        ),
        (GET, "HTTP/1.1 200 OK\r\nA b", Later),
        (
            GET,
            "HTTP/1.1 200 \u{e9}\r\nContent-Length: 0\r\n\r\n",
            Reason,
        ),
        (
            GET,
            "HTTP/1.1 200 OK\r\nContent-Length: 1, 1\r\nContent-Length: 1\r\n\r\na",
            RepeatedLength,
        ),
        (
            ("HEAD", None),
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n",
            Again,
        ),
        (("HEAD", None), "HTTP/1.1 200 OK\r\n\r\n", Again),
        (GET, "HTTP/1.1 304 X\r\nContent-Length: 5\r\n\r\n", Again),
        (
            GET,
            "HTTP/1.0 100 X\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            Again,
        ),
        (
            UPGRADE,
            "HTTP/1.1 426 X\r\nContent-Length: 0\r\n\r\n",
            Again,
        ),
    ] {
        let found = difference(asked, answer.as_bytes(), false);
        assert_eq!(found, Some(expected), "{answer:?}");
    }
}

#[test]
fn generated_answers_differ_only_where_that_is_known() {
    const ROUNDS: usize = 40_000;
    let mut random = Random(0x5eed);
    let mut kinds = BTreeMap::new();
    for round in 0..ROUNDS {
        let mut input = answer(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        let asked = [("GET", None), ("HEAD", None), ("GET", Some("websocket"))][round % 3];
        let found = difference(asked, &input, round % 5 == 0);
        *kinds.entry(found).or_insert(0) += 1;
    }
    // Most of the time they agree, or this test shows nothing.
    assert!(kinds[&None] > ROUNDS / 2, "{kinds:?}");
    assert!(kinds.len() > 10, "{kinds:?}");
}
