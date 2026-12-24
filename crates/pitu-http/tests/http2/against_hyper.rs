//! The same frames for this connection and for the server of hyper.
//!
//! hyper is not the judge, the standard is. But each place where the two differ has to
//! be a decision, so all of them are in a list.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::rc::Rc;
use std::time::Duration;

use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::http2::frame::{PREFACE, flag, kind, write};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::task::LocalSet;

use crate::hostile::Random;
use crate::server::{Got, Server, data, raw, whole};

/// What became of one stream.
#[derive(Debug, Clone, PartialEq, Eq)]
enum How {
    Answer(u16, usize),
    Reset(u32),
}

/// What the visitor got, and what the application did: the method, path and headers of
/// each request, and its body if it had an end.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    streams: BTreeMap<u32, How>,
    goaway: Option<u32>,
    requests: Vec<String>,
}

type Log = Rc<RefCell<Vec<String>>>;

fn describe(request: &http::request::Parts, body: &[u8]) -> String {
    let mut map = request.headers.clone();
    // Pitu joins the parts of a cookie, as the standard wants it for HTTP/1.1.
    let cookies = map.get_all("cookie").iter();
    let cookies: Vec<_> = cookies.map(|part| part.to_str().unwrap()).collect();
    if !cookies.is_empty() {
        let cookie = cookies.join("; ").parse().unwrap();
        map.insert("cookie", cookie);
    }
    let mut headers: Vec<_> = map.iter().map(|line| format!("{line:?}")).collect();
    headers.sort();
    let (method, uri) = (&request.method, &request.uri);
    format!("{method} {uri} {headers:?} {}", body.len())
}

fn outcome(got: Vec<Got>, log: &Log) -> Outcome {
    let mut outcome = Outcome::default();
    for got in got {
        match got {
            Got::Head { stream, status, .. } => {
                outcome.streams.insert(stream, How::Answer(status, 0));
            }
            Got::Data(stream, text, _) => {
                let Some(How::Answer(_, size)) = outcome.streams.get_mut(&stream) else {
                    panic!("DATA without a head");
                };
                *size += text.len();
            }
            // After an answer it only says that the rest of the request is not wanted.
            Got::Reset(stream, code) => {
                outcome.streams.entry(stream).or_insert(How::Reset(code));
            }
            Got::Goaway(_, code) => outcome.goaway = Some(code),
            _ => {}
        }
    }
    outcome.requests.clone_from(&log.borrow());
    outcome.requests.sort();
    outcome
}

fn ours(bytes: &[u8]) -> Outcome {
    let log = Log::default();
    let taken = Rc::clone(&log);
    let mut server = Server::silent(pitu_http::http2::Limits::default(), move |request| {
        let log = Rc::clone(&taken);
        async move {
            let (head, body) = request.into_parts();
            let Ok(body) = body.collect().await else {
                return std::future::pending().await;
            };
            let body = body.to_bytes();
            log.borrow_mut().push(describe(&head, &body));
            whole(body)
        }
    });
    server.send(bytes);
    outcome(server.got(), &log)
}

async fn theirs(bytes: &[u8]) -> Outcome {
    let log = Log::default();
    let (mut visitor, io) = duplex(1 << 24);
    let service = service_fn(|request: Request<hyper::body::Incoming>| {
        let log = Rc::clone(&log);
        async move {
            let (head, body) = request.into_parts();
            let Ok(body) = body.collect().await else {
                return std::future::pending().await;
            };
            let body = body.to_bytes();
            log.borrow_mut().push(describe(&head, &body));
            Ok::<_, Infallible>(Response::new(Full::new(body)))
        }
    });
    let mut builder = http2::Builder::new(Local);
    builder.auto_date_header(false).max_concurrent_streams(100);
    let serving = builder.serve_connection(TokioIo::new(io), service);
    let mut answer = Vec::new();
    let visiting = async {
        visitor.write_all(bytes).await.unwrap();
        // With the paused clock this ends when nobody has anything to do.
        let reading = visitor.read_to_end(&mut answer);
        let _ = tokio::time::timeout(Duration::from_millis(50), reading).await;
    };
    LocalSet::new()
        .run_until(async {
            tokio::select! {
                biased;
                () = visiting => {}
                () = async { let _ = serving.await; std::future::pending().await } => {}
            }
        })
        .await;
    let mut reader = Server::silent(pitu_http::http2::Limits::default(), crate::server::usual);
    outcome(reader.read(&answer), &log)
}

#[derive(Clone)]
struct Local;

impl<F: Future + 'static> hyper::rt::Executor<F> for Local {
    fn execute(&self, future: F) {
        tokio::task::spawn_local(async move {
            future.await;
        });
    }
}

fn start() -> (Server, Vec<u8>) {
    let mut bytes = PREFACE.to_vec();
    write::settings(&mut bytes, &[]);
    write::settings_ack(&mut bytes);
    // Only its encoder is used.
    (Server::new(crate::server::usual), bytes)
}

#[tokio::test(start_paused = true)]
async fn usual_requests_are_read_the_same() {
    for seed in 1..=150 {
        let mut random = Random(seed);
        let (mut writer, mut bytes) = start();
        let mut open = Vec::new();
        for number in 0..20 {
            let stream = 2 * number + 1;
            let cookies = [("cookie", "a=1"), ("cookie", "b=2"), ("accept", "*/*")];
            let headers = &cookies[..random.below(4)];
            if random.below(2) == 0 {
                bytes.extend(writer.head(stream, "GET", "/a?b=c", headers, true));
            } else {
                bytes.extend(writer.head(stream, "POST", "/", headers, false));
                open.push(stream);
            }
            while !open.is_empty() && random.below(3) > 0 {
                let place = random.below(open.len());
                let size = random.below(3_000);
                let is_end = random.below(3) == 0;
                bytes.extend(data(open[place], &vec![0; size], is_end));
                if is_end {
                    open.swap_remove(place);
                }
            }
            if random.below(4) == 0 {
                bytes.extend(raw(kind::PING, 0, 0, &[0; 8]));
            }
        }
        for stream in open {
            bytes.extend(writer.fields(stream, &[("x-trailer", "1")], true));
        }
        let ours = ours(&bytes);
        assert_eq!(ours.streams.len(), 20);
        assert_eq!(ours, theirs(&bytes).await, "{seed}");
    }
}

/// One thing that is odd, between a request that waits for its end and a usual one.
type Odd = Box<dyn Fn(&mut Server) -> Vec<u8>>;

#[expect(clippy::too_many_lines, reason = "one list of cases")]
fn odd() -> Vec<(&'static str, Odd)> {
    fn frame(bytes: Vec<u8>) -> Odd {
        Box::new(move |_| bytes.clone())
    }
    /// A request with these headers instead of the usual ones.
    fn fields(fields: &'static [(&'static str, &'static str)]) -> Odd {
        Box::new(|server| server.fields(5, fields, true))
    }
    /// A request with these headers and the usual ones.
    fn more(more: &'static [(&'static str, &'static str)]) -> Odd {
        Box::new(|server| server.head(5, "GET", "/", more, true))
    }
    let window = |stream, by: u32| frame(raw(kind::WINDOW_UPDATE, 0, stream, &by.to_be_bytes()));
    let end = flag::END_HEADERS | flag::END_STREAM;
    let setting = |id: u16, value: u32| {
        frame(raw(
            kind::SETTINGS,
            0,
            0,
            &[&id.to_be_bytes()[..], &value.to_be_bytes()].concat(),
        ))
    };
    vec![
        ("nothing", frame(vec![])),
        ("DATA after the end", frame(data(1, b"x", false))),
        ("DATA on an idle stream", frame(data(5, b"x", false))),
        ("DATA on stream 0", frame(data(0, b"x", false))),
        (
            "too much padding",
            frame(raw(kind::DATA, flag::PADDED, 3, &[5, 0])),
        ),
        (
            "more than the length",
            Box::new(|server| {
                let head = server.head(5, "POST", "/", &[("content-length", "2")], false);
                [head, data(5, b"abc", true)].concat()
            }),
        ),
        (
            "less than the length",
            Box::new(|server| {
                let head = server.head(5, "POST", "/", &[("content-length", "2")], false);
                [head, data(5, b"a", true)].concat()
            }),
        ),
        ("a length and no body", more(&[("content-length", "2")])),
        (
            "two lengths",
            more(&[("content-length", "0"), ("content-length", "1")]),
        ),
        (
            "a length that is no number",
            more(&[("content-length", "x")]),
        ),
        (
            "trailers without an end",
            Box::new(|server| server.fields(3, &[("a", "b")], false)),
        ),
        (
            "trailers with a path",
            Box::new(|server| server.fields(3, &[(":path", "/")], true)),
        ),
        (
            "HEADERS for a stream that is over",
            Box::new(|server| server.head(1, "GET", "/", &[], true)),
        ),
        (
            "an even stream",
            Box::new(|server| server.head(6, "GET", "/", &[], true)),
        ),
        (
            "no path",
            fields(&[
                (":method", "GET"),
                (":scheme", "https"),
                (":authority", "a"),
            ]),
        ),
        (
            "no method",
            fields(&[(":path", "/"), (":scheme", "https"), (":authority", "a")]),
        ),
        (
            "no scheme",
            fields(&[(":method", "GET"), (":path", "/"), (":authority", "a")]),
        ),
        (
            "an empty path",
            fields(&[(":method", "GET"), (":scheme", "https"), (":path", "")]),
        ),
        (
            "no authority",
            fields(&[(":method", "GET"), (":scheme", "https"), (":path", "/")]),
        ),
        ("two paths", more(&[(":path", "/")])),
        (
            "a pseudo-header that nobody knows",
            more(&[(":other", "/")]),
        ),
        (
            "a path behind a header",
            fields(&[
                (":method", "GET"),
                (":scheme", "https"),
                ("a", "b"),
                (":path", "/"),
            ]),
        ),
        ("a large letter in a name", more(&[("Accept", "a")])),
        ("a space in a name", more(&[("a b", "a")])),
        ("a line break in a value", more(&[("a", "b\r\nc: d")])),
        ("a space around a value", more(&[("a", " b ")])),
        ("connection", more(&[("connection", "close")])),
        (
            "transfer-encoding",
            more(&[("transfer-encoding", "chunked")]),
        ),
        ("te: trailers", more(&[("te", "trailers")])),
        ("te: gzip", more(&[("te", "gzip")])),
        (
            "host that is not the authority",
            more(&[("host", "other.example")]),
        ),
        (
            "CONNECT",
            fields(&[(":method", "CONNECT"), (":authority", "example.com:443")]),
        ),
        (
            "an index that does not exist",
            frame(raw(kind::HEADERS, end, 5, &[0xff, 0x7f])),
        ),
        (
            "CONTINUATION without a start",
            frame(raw(kind::CONTINUATION, 4, 3, &[])),
        ),
        (
            "PING inside of a block",
            frame(
                [
                    raw(kind::HEADERS, 0, 5, &[]),
                    raw(kind::PING, 0, 0, &[0; 8]),
                ]
                .concat(),
            ),
        ),
        ("a window that opens by 0", window(3, 0)),
        ("a window of the connection that opens by 0", window(0, 0)),
        ("a window that is too large", window(3, (1 << 31) - 1)),
        (
            "a window of the connection that is too large",
            window(0, (1 << 31) - 1),
        ),
        ("a window of an idle stream", window(5, 1)),
        ("a window of a stream that is over", window(1, 1)),
        ("a reset", frame(raw(kind::RST_STREAM, 0, 3, &[0; 4]))),
        (
            "a reset of an idle stream",
            frame(raw(kind::RST_STREAM, 0, 5, &[0; 4])),
        ),
        (
            "a reset that is too short",
            frame(raw(kind::RST_STREAM, 0, 3, &[0; 3])),
        ),
        (
            "PRIORITY that is too short",
            frame(raw(kind::PRIORITY, 0, 3, &[0; 4])),
        ),
        (
            "PRIORITY for itself",
            frame(raw(kind::PRIORITY, 0, 3, &[0, 0, 0, 3, 0])),
        ),
        (
            "PING that is too short",
            frame(raw(kind::PING, 0, 0, &[0; 7])),
        ),
        ("PING on a stream", frame(raw(kind::PING, 0, 3, &[0; 8]))),
        (
            "SETTINGS on a stream",
            frame(raw(kind::SETTINGS, 0, 3, &[])),
        ),
        (
            "half of a setting",
            frame(raw(kind::SETTINGS, 0, 0, &[0; 3])),
        ),
        ("a setting that nobody knows", setting(0x99, 1)),
        ("push: 2", setting(2, 2)),
        ("a first window that is too large", setting(4, 1 << 31)),
        ("a frame size that is too small", setting(5, 100)),
        ("a push from a visitor", frame(raw(5, 4, 3, &[0; 4]))),
        (
            "a frame that nobody knows",
            frame(raw(0x77, 0xff, 3, &[1, 2, 3])),
        ),
        (
            "a frame that is too large",
            frame(raw(kind::DATA, 0, 3, &[0; 16_385])),
        ),
    ]
}

/// Prints every difference when there is one that the list does not have.
#[tokio::test(start_paused = true)]
async fn every_difference_is_known() {
    let mut differences = Vec::new();
    for (name, odd) in odd() {
        let (mut writer, mut bytes) = start();
        bytes.extend(writer.head(1, "GET", "/", &[], true));
        bytes.extend(writer.head(3, "POST", "/", &[], false));
        bytes.extend(odd(&mut writer));
        bytes.extend(writer.head(101, "GET", "/last", &[], true));
        bytes.extend(data(3, b"x", true));
        let (ours, theirs) = (ours(&bytes), theirs(&bytes).await);
        // After GOAWAY nobody waits for the answers before it.
        let both_end = ours.goaway.is_some() && ours.goaway == theirs.goaway;
        if ours != theirs && !both_end {
            println!("{name}\n  ours   {ours:?}\n  theirs {theirs:?}");
            differences.push(name);
        }
    }
    assert_eq!(differences, KNOWN);
}

/// Where the two differ, and why.
const KNOWN: &[&str] = &[
    // Pitu ends only the stream, and hyper the connection with all other requests. The
    // standard has them as errors of a stream, in sections 5.1 and 8.1.1.
    "DATA after the end",
    "trailers with a path",
    "HEADERS for a stream that is over",
    "a pseudo-header that nobody knows",
    "a large letter in a name",
    "a space in a name",
    "a line break in a value",
    // hyper takes it. Section 8.2.1 forbids it, and two programs could read it in two
    // ways.
    "a space around a value",
    // Section 4.3 wants COMPRESSION_ERROR.
    "an index that does not exist",
    // An error of the stream in section 6.9.
    "a window that opens by 0",
    // After it comes DATA that was on its way. hyper resets the stream for that, and
    // Pitu drops it, as section 5.1 wants it for a short time.
    "a reset",
    // The code is FRAME_SIZE_ERROR in sections 6.4, 6.3, 6.7 and 6.5. For PRIORITY it
    // is only about the stream.
    "a reset that is too short",
    "PRIORITY that is too short",
    // Priorities of RFC 7540 have no meaning any more, so nobody reads them.
    "PRIORITY for itself",
    "PING that is too short",
    "half of a setting",
    // FLOW_CONTROL_ERROR in section 6.5.2.
    "a first window that is too large",
];
