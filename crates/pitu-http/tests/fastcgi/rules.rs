//! Each rule for a request to PHP-FPM and for its answer.

use std::collections::VecDeque;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use http_body::{Body, Frame};
use pitu_http::fastcgi::{Exchange, Params};
use pitu_http::{Error, Refusal, Settings, Stage};

use crate::checks::wire::{Step, Wire, run};
use crate::checks::{answers, end, exchange, record, whole};

const PART: usize = 64 * 1024;
/// The first record, one name with its value, and the empty record after it.
const PARAMS: usize = 16 + 8 + 2 + 14 + 4 + 8;

/// Everything that a script writes in one record, and its end.
fn told(text: &str) -> Vec<u8> {
    [record(6, text.as_bytes()), end()].concat()
}

/// A body that gives these parts, or breaks off.
#[derive(Debug)]
struct Parts(VecDeque<Result<&'static [u8], &'static str>>);

impl Parts {
    fn new<const N: usize>(parts: [Result<&'static [u8], &'static str>; N]) -> Self {
        Self(parts.into())
    }
}

impl Body for Parts {
    type Data = Bytes;
    type Error = &'static str;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
        let part = self.0.pop_front();
        Poll::Ready(part.map(|part| part.map(|part| Frame::data(Bytes::from_static(part)))))
    }
}

fn with_body(wire: Wire, ready: &'static [u8], parts: Parts, length: u64) -> Exchange<Wire, Parts> {
    let mut params = Params::new();
    params.add(b"REQUEST_METHOD", b"POST").unwrap();
    let ready = Bytes::from_static(ready);
    let settings = Settings::default();
    Exchange::new(wire, params, false, ready, Some(parts), length, settings).unwrap()
}

#[test]
fn an_answer_has_the_status_that_the_script_says() {
    for (head, expected) in [
        ("Content-Type: text/html\r\n\r\n", Ok(200)),
        // A script can take away every header.
        ("\r\n", Ok(200)),
        ("Status: 404 Not Found\r\n\r\n", Ok(404)),
        ("status: 503\r\n\r\n", Ok(503)),
        ("Status: 599 My Own\r\n\r\n", Ok(599)),
        ("Location: /a\r\nStatus: 302 Found\r\n\r\n", Ok(302)),
        ("Status: 100 Continue\r\n\r\n", Err(Refusal::StatusLine)),
        ("Status: 101\r\n\r\n", Err(Refusal::StatusLine)),
        ("Status: 99\r\n\r\n", Err(Refusal::StatusLine)),
        ("Status: 2000\r\n\r\n", Err(Refusal::StatusLine)),
        ("Status: OK\r\n\r\n", Err(Refusal::StatusLine)),
        ("Status:\r\n\r\n", Err(Refusal::StatusLine)),
        (
            "Status: 200\r\nStatus: 200\r\n\r\n",
            Err(Refusal::StatusLine),
        ),
        ("Content-Length: 1, 2\r\n\r\n", Err(Refusal::Length)),
        (
            "Transfer-Encoding: chunked\r\n\r\n",
            Err(Refusal::TransferCoding),
        ),
        ("A: b\n\n", Err(Refusal::LineEnd)),
        ("<html>\r\n\r\n", Err(Refusal::HeaderLine)),
        ("Content-Type: text/html\r\n", Err(Refusal::HeadEnd)),
    ] {
        let wire = Wire::new(answers(1, &told(head)), usize::MAX);
        let mut exchange = exchange(wire, false, (b"", None), Settings::default());
        let outcome = whole(&mut exchange, PART);
        match (outcome.head, outcome.error, expected) {
            (Some(head), None, Ok(status)) => {
                assert_eq!(head.status().as_u16(), status);
                assert!(!head.headers().contains_key("status"));
            }
            (None, Some(Error::Refused(refusal)), Err(expected)) => {
                assert_eq!(refusal, expected, "{head:?}");
            }
            other => panic!("{head:?}: {other:?}"),
        }
    }
}

#[test]
fn a_body_ends_where_the_answer_says() {
    let cut = Some(Error::Cut);
    for (is_head, head, body, expected, error) in [
        (false, "", "hello", "hello", None),
        (false, "Content-Length: 5\r\n", "hello", "hello", None),
        // The rest would look like the next answer on the connection of a visitor.
        (false, "Content-Length: 4\r\n", "hello", "hell", None),
        (false, "Content-Length: 0\r\n", "hello", "", None),
        (false, "Content-Length: 6\r\n", "hello", "hello", cut),
        (true, "Content-Length: 6\r\n", "", "", None),
        (true, "", "hello", "", None),
        (false, "Status: 204\r\n", "hello", "", None),
        (false, "Status: 304\r\nContent-Length: 9\r\n", "", "", None),
    ] {
        let answer = told(&format!("{head}\r\n{body}"));
        let wire = Wire::new(answers(1, &answer), usize::MAX);
        let mut exchange = exchange(wire, is_head, (b"", None), Settings::default());
        let outcome = whole(&mut exchange, PART);
        assert_eq!(outcome.body, expected.as_bytes(), "{head:?} {body:?}");
        assert_eq!(format!("{:?}", outcome.error), format!("{error:?}"));
    }
}

#[test]
fn only_the_last_record_is_a_good_end() {
    let page = |text: &str| record(6, text.as_bytes());
    let nothing: &[&str] = &[];
    for (records, body, expected) in [
        (vec![], nothing, "Closed"),
        (vec![record(7, b"PHP message: x\n")], nothing, "Closed"),
        (vec![end()], nothing, "Closed"),
        (vec![page("A: b\r\n")], nothing, "Cut"),
        (vec![page("\r\nhello")], &["hello"], "Cut"),
        (vec![page("\r\nhello"), page("")], &["hello"], "Cut"),
        // The process was not free, or does not know what a web server wants.
        (
            vec![page("\r\nhello"), record(3, &[0, 0, 0, 0, 2, 0, 0, 0])],
            &["hello"],
            "Refused(Record)",
        ),
        (vec![record(9, b"")], nothing, "Refused(Record)"),
    ] {
        let mut steps = vec![Step::Hear(1)];
        // One after the other, so that what came before an error is seen.
        for record in &records {
            steps.extend([Step::Say(record.clone()), Step::Pause]);
        }
        steps.push(Step::Close);
        let wire = Wire::new(steps, usize::MAX);
        let mut exchange = exchange(wire, false, (b"", None), Settings::default());
        let outcome = whole(&mut exchange, PART);
        assert_eq!(outcome.body, body.concat().as_bytes(), "{records:?}");
        assert_eq!(format!("{:?}", outcome.error.unwrap()), expected);
        // Its end is known only after the last record.
        assert!(!exchange.is_over() || records == [end()]);
    }
}

#[test]
fn a_request_leaves_with_its_body_and_the_empty_record_that_ends_it() {
    let last = record(5, b"");
    for (ready, rest, bodies) in [
        (&b""[..], None, vec![]),
        (b"abc", None, vec![record(5, b"abc")]),
        (
            b"abc",
            Some(&b"defgh"[..]),
            vec![record(5, b"abc"), record(5, b"defgh")],
        ),
        (b"", Some(b"defgh"), vec![record(5, b"defgh")]),
        (
            &vec![b'x'; 65_536],
            None,
            vec![record(5, &vec![b'x'; 65_535]), record(5, b"x")],
        ),
    ] {
        let size = PARAMS + bodies.concat().len() + last.len();
        for bite in [usize::MAX, 1000, 3] {
            let wire = Wire::new(answers(size, &told("\r\nok")), bite);
            let heard = wire.heard();
            let mut exchange = exchange(wire, false, (ready, rest), Settings::default());
            let outcome = whole(&mut exchange, PART);
            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_eq!(outcome.body, b"ok");
            assert_eq!(exchange.stage(), Stage::Sent);
            let heard = heard.lock().unwrap();
            assert!(heard[PARAMS..] == [bodies.concat(), last.clone()].concat());
            assert_eq!(exchange.sent_bytes(), u64::try_from(heard.len()).unwrap());
        }
    }
}

#[test]
fn an_upload_that_breaks_off_never_has_the_end_of_a_body() {
    let cases = [
        (Parts::new([Err("left")]), "Upload(\"left\")"),
        (Parts::new([Ok(b"de"), Err("left")]), "Upload(\"left\")"),
        // It ends before its length, or has more.
        (Parts::new([]), "UploadLength"),
        (Parts::new([Ok(b"de")]), "UploadLength"),
        (Parts::new([Ok(b"defghi")]), "UploadLength"),
    ];
    for (parts, expected) in cases {
        let wire = Wire::new([], usize::MAX);
        let heard = wire.heard();
        let mut exchange = with_body(wire, b"abc", parts, 8);
        let error = run(exchange.head()).unwrap().unwrap_err();
        assert_eq!(format!("{error:?}"), expected);
        let heard = heard.lock().unwrap();
        let body = &heard[PARAMS..];
        assert!(body.starts_with(&record(5, b"abc")));
        assert!(!body.ends_with(&record(5, b"")), "it looks complete");
        assert!(body.len() <= record(5, b"abc").len() + record(5, b"de").len());
        // Something left, so nobody gets the request back.
        drop(heard);
        assert!(exchange.into_body().is_none());
    }
    let new = |ready: &'static [u8], body: Option<Parts>, length| {
        let (wire, ready) = (Wire::new([], usize::MAX), Bytes::from_static(ready));
        let settings = Settings::default();
        Exchange::new(wire, Params::new(), false, ready, body, length, settings).is_ok()
    };
    assert!(new(b"abc", None, 3));
    assert!(!new(b"abc", None, 2));
    assert!(!new(b"abc", None, 4));
    assert!(!new(b"abc", Some(Parts::new([])), 2));
}

/// A socket that takes everything offered in one write and has no answer yet.
#[derive(Default)]
struct Writes {
    calls: Vec<Vec<u8>>,
    closed: bool,
}

impl tokio::io::AsyncRead for Writes {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        assert!(
            !self.calls.is_empty(),
            "PHP is still waiting for the request"
        );
        Poll::Pending
    }
}

impl tokio::io::AsyncWrite for Writes {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[IoSlice::new(bytes)])
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        assert!(!self.closed);
        let bytes: Vec<_> = parts.iter().flat_map(|part| part.iter().copied()).collect();
        let size = bytes.len();
        self.calls.push(bytes);
        Poll::Ready(Ok(size))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.closed = true;
        Poll::Ready(Ok(()))
    }
}

#[test]
fn the_head_and_first_record_leave_in_one_write_before_the_answer() {
    let head = [
        record(1, &[0, 1, 0, 0, 0, 0, 0, 0]),
        record(4, b"\x0e\x04REQUEST_METHODPOST"),
        record(4, b""),
    ]
    .concat();
    let body = record(5, b"abc");
    let last = record(5, b"");
    let later = Some(Parts::new([Ok(b"de")]));
    for (ready, rest, length, first, following) in [
        (&b""[..], None, 0, last.clone(), vec![]),
        (
            b"abc",
            None,
            3,
            [body.clone(), last.clone()].concat(),
            vec![],
        ),
        (b"abc", later, 5, body, [record(5, b"de"), last].concat()),
    ] {
        let mut params = Params::new();
        params.add(b"REQUEST_METHOD", b"POST").unwrap();
        let mut socket = Writes::default();
        let ready = Bytes::from_static(ready);
        let settings = Settings::default();
        let exchange = Exchange::new(&mut socket, params, false, ready, rest, length, settings);
        let mut exchange = exchange.unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(exchange.poll_head(&mut cx).is_pending());
        assert_eq!(socket.calls[0], [head.clone(), first].concat());
        assert_eq!(socket.calls[1..].concat(), following);
        assert!(socket.closed);
    }
}

/// A socket that takes so many bytes and then breaks.
struct Breaks(usize);

impl tokio::io::AsyncRead for Breaks {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into()))
    }
}

impl tokio::io::AsyncWrite for Breaks {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.0 == 0 {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        let taken = self.0.min(bytes.len());
        self.0 -= taken;
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn a_request_comes_back_only_if_no_byte_of_it_left() {
    for taken in [0, 1, 8, PARAMS, PARAMS + 9, PARAMS + 11] {
        let mut params = Params::new();
        params.add(b"REQUEST_METHOD", b"POST").unwrap();
        let (io, ready) = (Breaks(taken), Bytes::from_static(b"abc"));
        let body = Some(Parts::new([Ok(b"defgh")]));
        let settings = Settings::default();
        let exchange = Exchange::new(io, params, false, ready, body, 8, settings);
        let mut exchange = exchange.unwrap();
        let error = run(exchange.head()).unwrap().unwrap_err();
        assert_eq!(matches!(error, Error::Unsent), taken == 0, "{error:?}");
        let back = exchange.into_body();
        assert_eq!(back.is_some(), taken == 0);
        if let Some((ready, body)) = back {
            assert_eq!(ready, "abc");
            assert_eq!(body.unwrap().0.len(), 1, "the body was touched");
        }
    }
}

/// What a socket with room for so many bytes heard, and whether its sending side is closed.
#[derive(Clone, Default)]
struct Full(Arc<Mutex<(usize, Vec<u8>, bool)>>);

impl tokio::io::AsyncRead for Full {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
}

impl tokio::io::AsyncWrite for Full {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let mut state = self.0.lock().unwrap();
        let taken = state.0.min(bytes.len());
        if taken == 0 {
            return Poll::Pending;
        }
        state.0 -= taken;
        state.1.extend_from_slice(&bytes[..taken]);
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.0.lock().unwrap().2 = true;
        Poll::Ready(Ok(()))
    }
}

/// PHP must not get the rest of a request after somebody heard that it failed.
#[test]
fn nothing_leaves_after_a_request_was_given_up_but_the_end_of_the_connection() {
    let all = PARAMS + record(5, b"abc").len() + record(5, b"defgh").len() + 8;
    for room in [0, 1, PARAMS, PARAMS + 9, PARAMS + 11, all - 1, all] {
        let mut params = Params::new();
        params.add(b"REQUEST_METHOD", b"POST").unwrap();
        let socket = Full::default();
        socket.0.lock().unwrap().0 = room;
        let (io, ready) = (socket.clone(), Bytes::from_static(b"abc"));
        let body = Some(Parts::new([Ok(b"defgh")]));
        let settings = Settings::default();
        let exchange = Exchange::new(io, params, false, ready, body, 8, settings);
        let mut exchange = exchange.unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(exchange.poll_head(&mut cx).is_pending());
        assert_eq!(socket.0.lock().unwrap().2, room == all);
        exchange.give_up();
        socket.0.lock().unwrap().0 = usize::MAX;
        for _ in 0..3 {
            assert!(exchange.poll_head(&mut cx).is_pending());
        }
        let state = socket.0.lock().unwrap();
        assert_eq!((state.1.len(), state.2), (room, true));
        assert!(!exchange.is_uploading());
    }
}

/// A stream of events can go on for hours after the form that began it.
#[test]
fn a_body_is_out_of_memory_when_its_last_byte_has_left() {
    struct Memory {
        bytes: Vec<u8>,
        _is_there: Arc<()>,
    }
    impl AsRef<[u8]> for Memory {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }
    // One record, and more than one.
    for size in [3, 65_535, 65_536, 200_000] {
        let is_there = Arc::new(());
        let ready = Bytes::from_owner(Memory {
            bytes: vec![b'x'; size],
            _is_there: Arc::clone(&is_there),
        });
        // PHP answers after the last byte, and goes on.
        let wire = Wire::new(answers(1, &record(6, b"A: b\r\n\r\nhello")), usize::MAX);
        let (params, settings) = (Params::new(), Settings::default());
        let length = size as u64;
        let exchange = Exchange::new(wire, params, false, ready, None::<Parts>, length, settings);
        let mut exchange = exchange.unwrap();
        run(exchange.head()).unwrap().unwrap();
        assert_eq!(exchange.stage(), Stage::Sent);
        assert_eq!(Arc::strong_count(&is_there), 1, "{size}");
        assert!(!exchange.is_over());
    }
}

#[test]
fn a_script_that_answers_before_it_has_the_body_is_heard() {
    // The body never comes.
    #[derive(Debug)]
    struct Never;
    impl Body for Never {
        type Data = Bytes;
        type Error = &'static str;
        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
            Poll::Pending
        }
    }
    let early = record(6, b"Status: 413\r\n\r\ntoo large");
    let wire = Wire::new(
        [Step::Hear(1), Step::Say(early), Step::Say(end())],
        usize::MAX,
    );
    let settings = Settings::default();
    let ready = Bytes::from_static(b"abc");
    let exchange = Exchange::new(wire, Params::new(), false, ready, Some(Never), 8, settings);
    let mut exchange = exchange.unwrap();
    let head = run(exchange.head()).unwrap().unwrap();
    assert_eq!(head.status().as_u16(), 413);
    assert_eq!(exchange.stage(), Stage::Receiving);
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "too large");
    assert!(run(exchange.data()).unwrap().is_none());
    // Nobody waits for the rest once the script is done.
    assert!(exchange.is_over());
    assert_eq!(exchange.stage(), Stage::Sent);
}

#[test]
fn the_end_of_a_script_after_its_answer_is_waited_for() {
    let page = record(6, b"Content-Length: 2\r\n\r\nok");
    let steps = [
        Step::Hear(1),
        Step::Say(page),
        Step::Hear(usize::MAX),
        Step::Say(end()),
    ];
    let wire = Wire::new(steps, usize::MAX);
    let mut exchange = exchange(wire, false, (b"", None), Settings::default());
    run(exchange.head()).unwrap().unwrap();
    assert_eq!(exchange.size_hint().exact(), Some(2));
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "ok");
    // The visitor has all of it, and the script still works.
    assert!(exchange.is_end_stream() && !exchange.is_over());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(exchange.poll_end(&mut cx).is_pending());
}

#[test]
fn a_page_that_arrived_whole_has_a_length() {
    let wire = Wire::new(answers(1, &told("A: b\r\n\r\nhello")), usize::MAX);
    let mut exchange = exchange(wire, false, (b"", None), Settings::default());
    run(exchange.head()).unwrap().unwrap();
    assert!(exchange.is_over() && !exchange.is_end_stream());
    assert_eq!(exchange.size_hint().exact(), Some(5));
}

#[test]
fn messages_for_the_log_have_a_limit_and_never_reach_the_visitor() {
    let mut answer = record(7, b"PHP message: before\n");
    answer.extend(record(6, b"\r\nhello"));
    for _ in 0..100 {
        answer.extend(record(7, &[b'x'; 1000]));
    }
    answer.extend(end());
    for parts in [5, PART] {
        let settings = Settings {
            part_bytes: parts,
            ..Settings::default()
        };
        let wire = Wire::new(answers(1, &answer), usize::MAX);
        let mut exchange = exchange(wire, false, (b"", None), settings);
        let outcome = whole(&mut exchange, parts);
        assert_eq!(outcome.body, b"hello");
        assert_eq!(outcome.said.len(), 8 * 1024);
        assert!(outcome.said.starts_with(b"PHP message: before\nxxx"));
        assert_eq!(exchange.take_said(true), b"");
    }
}

#[test]
fn a_head_has_the_limits_of_the_other_client() {
    let settings = Settings {
        head_bytes: 100,
        headers: 3,
        ..Settings::default()
    };
    let long = |length: usize| format!("A: {}\r\n\r\n", "x".repeat(length - 7));
    for (head, expected) in [
        (long(100), None),
        (long(101), Some("Refused(HeadTooLarge)")),
        ("A: b\r\n".repeat(3) + "\r\n", None),
        (
            "A: b\r\n".repeat(4) + "\r\n",
            Some("Refused(TooManyHeaders)"),
        ),
        ("x".repeat(5000), Some("Refused(HeadTooLarge)")),
    ] {
        let wire = Wire::new(answers(1, &told(&head)), usize::MAX);
        let mut exchange = exchange(wire, false, (b"", None), settings);
        let error = whole(&mut exchange, PART).error;
        let error = error.map(|error| format!("{error:?}"));
        assert_eq!(error.as_deref(), expected, "{}", head.len());
    }
    for (most, there) in [(0, 0), (0, 1), (1, 1), (1, 2)] {
        let settings = Settings {
            headers: most,
            ..Settings::default()
        };
        let head = "A: b\r\n".repeat(there) + "\r\n";
        let wire = Wire::new(answers(1, &told(&head)), usize::MAX);
        let mut exchange = exchange(wire, false, (b"", None), settings);
        let is_refused = whole(&mut exchange, PART).error.is_some();
        assert_eq!(is_refused, there > most, "{there} of {most}");
    }
}
