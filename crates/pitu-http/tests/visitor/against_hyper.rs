//! The same bytes for this reader and for the server of hyper.

mod answers;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake};

use bytes::Bytes;
use http::{HeaderMap, Request, Response, Version};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::request::{Limits, status};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::hostile::{Random, requests};
use crate::invariants::{End, read};

/// What a server makes of the bytes on a connection.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reading {
    requests: Vec<One>,
    end: How,
}

#[derive(Debug, PartialEq, Eq)]
struct One {
    /// Method, target, version and headers. A repeated length is there once.
    head: String,
    /// `None` when its end did not arrive or it is broken.
    body: Option<Vec<u8>>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum How {
    #[default]
    Waits,
    Closes,
    /// With this status, or without an answer.
    Refused(Option<u16>),
}

fn describe(request: &Request<impl Sized>) -> String {
    let mut headers: HeaderMap = request.headers().clone();
    if let Some(length) = headers.remove("content-length") {
        headers.insert("content-length", length);
    }
    let (method, version) = (request.method(), request.version());
    // The order of the names is not part of a message.
    let mut lines: Vec<_> = headers.iter().map(|line| format!("{line:?}")).collect();
    lines.sort();
    format!("{method} {} {version:?} {lines:?}", request.uri())
}

/// Also returns the rule that was broken, and where the last complete request ended.
fn ours(bytes: &[u8]) -> (Reading, Option<pitu_http::Refusal>, usize) {
    let (seen, end) = read(&[bytes], &Limits::default());
    let ended = seen.iter().filter_map(|one| one.end).next_back();
    let requests = seen.into_iter().map(|one| One {
        head: describe(&one.head.request),
        body: one.end.map(|_| one.body),
    });
    let requests = requests.collect();
    let (end, refusal) = match end {
        End::Waits => (How::Waits, None),
        End::Closes => (How::Closes, None),
        End::Refused(refusal) => {
            let code = status(refusal).map(|status| status.as_u16());
            (How::Refused(code), Some(refusal))
        }
    };
    (Reading { requests, end }, refusal, ended.unwrap_or(0))
}

/// A visitor who sends everything at once and then waits.
struct Visitor {
    says: io::Cursor<Vec<u8>>,
    hears: Rc<RefCell<Vec<u8>>>,
}

impl AsyncRead for Visitor {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.says.position() == self.says.get_ref().len() as u64 {
            return Poll::Pending;
        }
        Pin::new(&mut self.says).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Visitor {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.hears.borrow_mut().extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn drive<F: Future>(mut connection: Pin<&mut F>) -> Option<F::Output> {
    let woken = Arc::new(Woken::default());
    let waker = Arc::clone(&woken).into();
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(result) = connection.as_mut().poll(&mut cx) {
            break Some(result);
        }
        if !woken.0.swap(false, Ordering::Relaxed) {
            break None;
        }
    }
}

fn hypers(bytes: &[u8]) -> Reading {
    let requests = Rc::new(RefCell::new(Vec::new()));
    let hears = Rc::default();
    let visitor = Visitor {
        says: io::Cursor::new(bytes.to_vec()),
        hears: Rc::clone(&hears),
    };
    let service = service_fn(|request: Request<Incoming>| {
        let requests = Rc::clone(&requests);
        async move {
            let head = describe(&request);
            let at = requests.borrow().len();
            requests.borrow_mut().push(One { head, body: None });
            let mut body = Vec::new();
            let mut incoming = request.into_body();
            loop {
                match incoming.frame().await {
                    None => break,
                    Some(Ok(frame)) => body.extend(frame.into_data().unwrap_or_default()),
                    Some(Err(_)) => {
                        let refused = Response::builder().status(400);
                        return Ok(refused.body(Empty::<Bytes>::new()).unwrap());
                    }
                }
            }
            requests.borrow_mut()[at].body = Some(body);
            Ok::<_, Infallible>(Response::new(Empty::<Bytes>::new()))
        }
    });
    let mut server = http1::Builder::new();
    server.header_read_timeout(None);
    server.max_header_size(Limits::default().head_bytes);
    let mut connection = pin!(server.serve_connection(TokioIo::new(visitor), service));
    let ended = drive(connection.as_mut());
    let hears = String::from_utf8(hears.take()).unwrap();
    let requests = requests.take();
    // The answers have no body, so the last one starts at the last status line.
    let last = hears
        .rsplit("HTTP/1.")
        .next()
        .and_then(|last| last.get(2..5));
    let last = last.and_then(|code| code.parse().ok());
    let broken = last.filter(|&code| code >= 400);
    let answered = hears.matches("HTTP/1.").count();
    let end = match ended {
        None if broken.is_none() => How::Waits,
        Some(Ok(())) if broken.is_none() && answered > 0 => How::Closes,
        _ => How::Refused(broken),
    };
    Reading { requests, end }
}

/// Every way in which the two may disagree. In none of them does only this reader
/// accept a request, or end a body at another byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Difference {
    /// hyper takes a line feed alone for the end of a line.
    LineFeed,
    /// hyper skips any number of empty lines before a request. Here it is one.
    EmptyLines,
    /// hyper drops the length when there is a transfer coding too, reads the chunks
    /// and closes the connection after the answer.
    TwoFramings,
    /// hyper looks only at the last transfer coding. The rest is for its caller.
    Coding,
    /// hyper drops a fragment from the target.
    Fragment,
    /// hyper leaves it to its caller whether the form of the target fits the method.
    TargetForm,
    /// hyper leaves it to its caller how many Host headers there are.
    Host,
    /// hyper has no limit for the length of a method.
    Method,
    /// hyper counts up to 2^64 - 3. Many programs behind Pitu count with a sign.
    HugeLength,
    /// The limits beside the chunks are lower here.
    ChunkLimits,
    /// hyper allows control characters in an extension.
    ExtensionText,
    /// hyper looks at the trailers once their end arrived.
    Sooner,
    /// hyper finds a mistake in a line before the line ends. Here the head has to be
    /// complete, so the limit on time may come first.
    Later,
    /// Both refuse, with another status. hyper has no 501 and no 505, and 414 only
    /// for a target of 64 KiB.
    Status,
}

/// Compare both. `None` means that they agree. A difference without an explanation
/// is a panic.
fn difference(bytes: &[u8]) -> Option<Difference> {
    use pitu_http::Refusal;
    let ((ours, refusal, ended), hypers) = (ours(bytes), hypers(bytes));
    if ours == hypers {
        return None;
    }
    let unexplained = || -> ! {
        let bytes = bytes[..bytes.len().min(2000)].escape_ascii();
        panic!("\"{bytes}\"\nours:  {refusal:?} {ours:?}\nhyper: {hypers:?}")
    };
    // Up to the first difference both have to read the same requests.
    let same = ours.requests.iter().zip(&hypers.requests);
    let same = same.take_while(|(ours, hypers)| ours == hypers).count();
    let ours_left = &ours.requests[same..];
    let hypers_left = &hypers.requests[same..];
    let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
    let Some(refusal) = refusal else {
        if !ours_left.is_empty() {
            unexplained();
        }
        return Some(match (&ours.end, &hypers.end) {
            (How::Waits, How::Refused(_)) if hypers_left.is_empty() => Difference::Later,
            _ => unexplained(),
        });
    };
    // Until here both read the same requests. Of the one with a broken body, only the
    // head has to be the same.
    let is_body = ours.requests.last().is_some_and(|one| one.body.is_none());
    let same_head = |one: &One| {
        hypers_left
            .first()
            .is_some_and(|other| other.head == one.head)
    };
    if !is_body && !ours_left.is_empty() || !ours_left.iter().all(same_head) {
        unexplained();
    }
    if let (How::Refused(status), How::Refused(Some(400 | 431))) = (&ours.end, &hypers.end) {
        if hypers_left.is_empty() && matches!(status, Some(414 | 501 | 505)) {
            return Some(Difference::Status);
        }
    }
    Some(match refusal {
        Refusal::ChunkLine | Refusal::TrailersTooLarge if is_body => Difference::ChunkLimits,
        Refusal::ChunkSize if is_body && text.contains(';') => Difference::ExtensionText,
        Refusal::Trailer if is_body && hypers.end == How::Waits => Difference::Sooner,
        _ if is_body => unexplained(),
        Refusal::LineEnd => Difference::LineFeed,
        Refusal::RequestLine if bytes[ended..].starts_with(b"\r\n\r") => Difference::EmptyLines,
        Refusal::TwoFramings => Difference::TwoFramings,
        Refusal::TransferCoding | Refusal::OpenCoding => Difference::Coding,
        Refusal::Target if text.contains('#') => Difference::Fragment,
        Refusal::Target => Difference::TargetForm,
        Refusal::Host => Difference::Host,
        Refusal::Method => Difference::Method,
        Refusal::Length => Difference::HugeLength,
        _ => unexplained(),
    })
}

/// Compare a row of another test, whatever comes out.
pub fn check(bytes: &[u8]) {
    let _ = difference(bytes);
}

#[test]
fn every_disagreement_is_known() {
    use Difference::*;
    let host = "Host: a\r\n";
    let chunked = "Transfer-Encoding: chunked\r\n";
    let post = format!("POST / HTTP/1.1\r\n{host}");
    let extension = "x".repeat(9000);
    for (request, expected) in [
        ("GET / HTTP/1.1\nHost: a\n\n".to_owned(), LineFeed),
        (format!("\r\n\r\nGET / HTTP/1.1\r\n{host}\r\n"), EmptyLines),
        (
            format!("{post}Content-Length: 9\r\n{chunked}\r\n0\r\n\r\n"),
            TwoFramings,
        ),
        (
            format!("{post}Transfer-Encoding: gzip\r\n{chunked}\r\n0\r\n\r\n"),
            Coding,
        ),
        (
            format!("{post}Transfer-Encoding: chunked, chunked\r\n\r\n0\r\n\r\n"),
            Coding,
        ),
        (format!("GET /a#b HTTP/1.1\r\n{host}\r\n"), Fragment),
        (format!("GET * HTTP/1.1\r\n{host}\r\n"), TargetForm),
        (format!("GET a:1 HTTP/1.1\r\n{host}\r\n"), TargetForm),
        (format!("CONNECT / HTTP/1.1\r\n{host}\r\n"), TargetForm),
        ("GET / HTTP/1.1\r\n\r\n".to_owned(), Host),
        (format!("GET / HTTP/1.1\r\n{host}{host}\r\n"), Host),
        (
            format!("{} / HTTP/1.1\r\n{host}\r\n", "A".repeat(33)),
            Method,
        ),
        (
            format!("{post}Content-Length: 9223372036854775808\r\n\r\n"),
            HugeLength,
        ),
        (
            format!("{post}{chunked}\r\n1;{extension}\r\na\r\n0\r\n\r\n"),
            ChunkLimits,
        ),
        (
            format!("{post}{chunked}\r\n1;\0\r\na\r\n0\r\n\r\n"),
            ExtensionText,
        ),
        (format!("{post}{chunked}\r\n0\r\nA\r\n"), Sooner),
        ("GET / HTTP/1.1\r\nA b".to_owned(), Later),
        (format!("GET / HTTP/2.0\r\n{host}\r\n"), Status),
    ] {
        let found = difference(request.as_bytes());
        assert_eq!(found, Some(expected), "{request:?}");
    }
}

#[test]
fn generated_requests_differ_only_where_that_is_known() {
    const ROUNDS: usize = 60_000;
    let mut random = Random(0x5eed);
    let mut kinds = BTreeMap::new();
    for round in 0..ROUNDS {
        let mut input = requests(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        *kinds.entry(difference(&input)).or_insert(0) += 1;
    }
    // Most of the time they agree, or this test shows nothing.
    assert!(kinds[&None] > ROUNDS / 2, "{kinds:?}");
    assert!(kinds.len() > 10, "{kinds:?}");
}

#[test]
fn both_know_the_version() {
    for (line, version) in [("1.0", Version::HTTP_10), ("1.1", Version::HTTP_11)] {
        let request = format!("GET / HTTP/{line}\r\nHost: a\r\n\r\n");
        assert_eq!(difference(request.as_bytes()), None);
        let (seen, _) = read(&[request.as_bytes()], &Limits::default());
        assert_eq!(seen[0].head.request.version(), version);
    }
}
