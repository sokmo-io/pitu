//! A visitor who stops listening at any byte of the answer.

use std::cell::Cell;
use std::io;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::{BodyExt, Full};
use pitu_http::Refusal;
use pitu_http::request::{Limits, status};
use pitu_http::visitor::{Connection, Error, Next};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, duplex};

use super::{EXPECT, GET, LAST, Parts, echo, text};

struct Socket<'a> {
    request: &'a [u8],
    room: &'a Cell<usize>,
    heard: &'a mut Vec<u8>,
    unflushed: bool,
    fail_when_full: bool,
}

impl Socket<'_> {
    fn full<T>(&mut self) -> Poll<io::Result<T>> {
        if self.fail_when_full {
            self.unflushed = false;
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        } else {
            Poll::Pending
        }
    }
}

impl AsyncRead for Socket<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.request).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Socket<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let taken = bytes.len().min(self.room.get());
        if taken == 0 {
            return self.full();
        }
        self.room.set(self.room.get() - taken);
        self.unflushed = true;
        self.heard.extend_from_slice(&bytes[..taken]);
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.room.get() == 0 {
            return self.full();
        }
        self.unflushed = false;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        assert!(!self.unflushed);
        Poll::Ready(Ok(()))
    }
}

fn once<F: Future>(future: F) -> Poll<F::Output> {
    pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn a_chunked_answer_can_stop_at_every_byte() {
    for sizes in [[1, 15, 16], [4096, 4097, 2], [5000, 5001, 8192]] {
        let mut expected = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
        let mut parts = Vec::new();
        for (size, byte) in sizes.into_iter().zip(*b"abc") {
            let part = Bytes::from(vec![byte; size]);
            expected.extend_from_slice(format!("{size:x}\r\n").as_bytes());
            expected.extend_from_slice(&part);
            expected.extend_from_slice(b"\r\n");
            parts.push(part);
        }
        expected.extend_from_slice(b"0\r\n\r\n");
        let request = format!("{GET}G");
        let mut heard = Vec::with_capacity(expected.len());
        for stop in 0..=expected.len() {
            heard.clear();
            let room = Cell::new(stop);
            // A byte of the next request keeps the visitor here.
            let mut connection = connection(&request, &room, &mut heard);
            let parsed = finish(connection.head()).unwrap().unwrap();
            {
                let answer = Response::new(Parts(parts.clone()));
                let mut writing = pin!(connection.answer(parsed, |_| async { answer }));
                assert!(once(writing.as_mut()).is_pending());
                assert_eq!(room.get(), 0);
                room.set(usize::MAX);
                assert!(matches!(once(writing), Poll::Ready(Ok(Next::Request))));
            }
            assert!(heard == expected, "chunks {sizes:?}, stopped at {stop}");
        }
    }
}

#[test]
fn close_finishes_a_large_last_chunk_after_dropping_answer_at_every_byte() {
    let request = format!("{GET}G");
    let data = Bytes::from(vec![b'x'; 8192]);
    let mut expected = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n2000\r\n".to_vec();
    expected.extend_from_slice(&data);
    expected.extend_from_slice(b"\r\n0\r\n\r\n");
    let mut heard = Vec::with_capacity(expected.len());
    for stop in 0..=expected.len() {
        heard.clear();
        let room = Cell::new(stop);
        let mut connection = connection(&request, &room, &mut heard);
        let parsed = finish(connection.head()).unwrap().unwrap();
        // The frame is known to be last, but its length is unknown to the writer.
        let body = Full::new(data.clone()).map_frame(std::convert::identity);
        assert!(once(connection.answer(parsed, |_| async { Response::new(body) })).is_pending());
        assert_eq!(room.get(), 0);
        room.set(usize::MAX);
        finish(connection.close()).unwrap();
        assert!(heard == expected, "stopped at {stop}");
    }
}

const BAD: &str = "GET / HTTP/1.1\r\n\r\n";
const REFUSED: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
const TIMEOUT: &[u8] =
    b"HTTP/1.1 408 Request Timeout\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";

fn connection<'a>(
    request: &'a str,
    room: &'a Cell<usize>,
    heard: &'a mut Vec<u8>,
) -> Connection<Socket<'a>> {
    let socket = Socket {
        request: request.as_bytes(),
        room,
        heard,
        unflushed: false,
        fail_when_full: false,
    };
    Connection::new(socket, Limits::default())
}

fn finish<F: Future>(future: F) -> F::Output {
    let Poll::Ready(result) = once(future) else {
        panic!("still waiting");
    };
    result
}

#[test]
fn a_kept_connection_can_refuse_the_next_arrival_once() {
    let room = Cell::new(usize::MAX);
    let mut heard = Vec::new();
    let request = format!("{GET}G");
    let mut connection = connection(&request, &room, &mut heard);
    let parsed = finish(connection.head()).unwrap().unwrap();
    let next = finish(connection.answer(parsed, |_| async { text("ok") })).unwrap();
    assert_eq!(next, Next::Request);
    finish(connection.arrival()).unwrap();
    finish(connection.refuse(StatusCode::REQUEST_TIMEOUT)).unwrap();
    finish(connection.refuse(StatusCode::BAD_GATEWAY)).unwrap();
    finish(connection.close()).unwrap();
    let first = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
    assert_eq!(heard, [first.as_slice(), TIMEOUT].concat());
}

/// The answer of a caller who words them.
fn worded(refusal: Refusal) -> Option<Response<Bytes>> {
    let status = status(refusal)?;
    let mut answer = Response::new(Bytes::from(format!("{}!", status.as_str())));
    *answer.status_mut() = status;
    Some(answer)
}

#[test]
fn a_refused_request_is_reported_once_and_answered_in_the_words_of_the_caller() {
    let start = "HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 4\r\n\r\n";
    let first_head = GET.replace("GET", "HEAD");
    // A HEAD gets no words, also in several parts, and the request after one does.
    for (request, is_worded, rule) in [
        (BAD.to_owned(), true, Refusal::Host),
        (BAD.replace("GET", "HEAD"), false, Refusal::Host),
        (
            format!("\r\n{}", BAD.replace("GET", "HEAD")),
            false,
            Refusal::Host,
        ),
        (format!("{first_head}{BAD}"), true, Refusal::Host),
        (format!("{first_head}@"), true, Refusal::RequestLine),
    ] {
        for stop in [0, 10, usize::MAX] {
            let room = Cell::new(usize::MAX);
            let mut heard = Vec::new();
            let mut connection = connection(&request, &room, &mut heard);
            if request.starts_with(&first_head) {
                let parsed = finish(connection.head()).unwrap().unwrap();
                let next = finish(connection.answer(parsed, |_| async { text("") })).unwrap();
                assert_eq!(next, Next::Request);
            }
            room.set(stop);
            let mut reported = Vec::new();
            // The caller stops waiting, and asks again.
            let mut refused = |refusal| {
                reported.push(refusal);
                worded(refusal)
            };
            let _ = once(connection.head_with_events(&mut refused));
            room.set(usize::MAX);
            let again = finish(connection.head_with_events(&mut refused));
            assert!(matches!(again, Err(Error::Refused(refusal)) if refusal == rule));
            assert_eq!(reported, [rule], "{request:?} {stop}");
            finish(connection.close()).unwrap();
            let words = if is_worded { "400!" } else { "" };
            let heard = String::from_utf8(heard).unwrap();
            let last = &heard[heard.rfind("HTTP/1.1").unwrap()..];
            assert_eq!(last, format!("{start}{words}"), "{request:?} {stop}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn close_reads_while_the_refusal_waits_for_room() {
    let (mut visitor, io) = duplex(32);
    let mut connection = Connection::new(io, Limits::default());
    assert!(once(connection.refuse(StatusCode::REQUEST_TIMEOUT)).is_pending());
    let talking = async {
        visitor.write_all(&[b'x'; 100]).await.unwrap();
        visitor.shutdown().await.unwrap();
        let mut heard = Vec::new();
        visitor.read_to_end(&mut heard).await.unwrap();
        assert_eq!(heard, TIMEOUT);
    };
    let both = async { tokio::join!(connection.close(), talking).0 };
    tokio::time::timeout(std::time::Duration::from_secs(1), both)
        .await
        .expect("both sides finish")
        .unwrap();
}

#[test]
fn close_never_retries_a_failed_write_or_flush() {
    let word = b"HTTP/1.1 100 Continue\r\n\r\n";
    for (request, expected) in [(BAD, REFUSED), (EXPECT, word.as_slice())] {
        for stop in [1, expected.len()] {
            let mut heard = Vec::new();
            let socket = Socket {
                request: request.as_bytes(),
                room: &Cell::new(stop),
                heard: &mut heard,
                unflushed: false,
                fail_when_full: true,
            };
            let mut connection = Connection::new(socket, Limits::default());
            let error = match finish(connection.head()) {
                Ok(Some(parsed)) => finish(connection.answer(parsed, echo)).unwrap_err(),
                result => result.unwrap_err(),
            };
            assert!(matches!(error, Error::Io(e) if e.kind() == io::ErrorKind::BrokenPipe));
            finish(connection.close()).unwrap();
            assert_eq!(heard, &expected[..stop]);
        }
    }
}

#[test]
fn close_never_retries_a_failed_answer() {
    let request = format!("{GET}G");
    let expected = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
    for stop in [1, expected.len()] {
        let mut heard = Vec::new();
        let room = Cell::new(stop);
        let mut failing = connection(&request, &room, &mut heard);
        failing = Connection::new(
            Socket {
                fail_when_full: true,
                ..failing.into_tunnel().0
            },
            Limits::default(),
        );
        let parsed = finish(failing.head()).unwrap().unwrap();
        let result = finish(failing.answer(parsed, |_| async { text("ok") }));
        assert!(matches!(result, Err(Error::Io(_))));
        room.set(usize::MAX);
        finish(failing.close()).unwrap();
        assert_eq!(heard, &expected[..stop]);
    }
}

/// Nothing can be read from it any more.
struct Gone;

impl AsyncRead for Gone {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()))
    }
}

#[test]
fn close_finishes_a_refusal_for_a_visitor_who_cannot_be_read() {
    let room = Cell::new(1);
    let mut heard = Vec::new();
    let (socket, _) = connection("", &room, &mut heard).into_tunnel();
    let mut connection = Connection::new(tokio::io::join(Gone, socket), Limits::default());
    assert!(once(connection.refuse(StatusCode::REQUEST_TIMEOUT)).is_pending());
    {
        let mut closing = pin!(connection.close());
        assert!(once(closing.as_mut()).is_pending());
        room.set(usize::MAX);
        assert!(matches!(once(closing), Poll::Ready(Err(Error::Io(_)))));
    }
    assert_eq!(heard, TIMEOUT);
}

#[test]
fn two_heads_that_were_read_together_get_their_answers() {
    let request = format!("{GET}{GET}G");
    let room = Cell::new(usize::MAX);
    let mut heard = Vec::new();
    let mut connection = connection(&request, &room, &mut heard);
    let first = finish(connection.head()).unwrap().unwrap();
    let second = finish(connection.head()).unwrap().unwrap();
    for (head, says) in [(first, "a"), (second, "b")] {
        let next = finish(connection.answer(head, |_| async { text(says) })).unwrap();
        assert_eq!(next, Next::Request);
    }
    let answer = |says| format!("HTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\n{says}");
    assert_eq!(heard, (answer("a") + &answer("b")).as_bytes());
}

#[test]
fn head_resumes_the_same_refusal_before_reading_again() {
    for stop in 0..=REFUSED.len() {
        let room = Cell::new(stop);
        let mut heard = Vec::new();
        let request = format!("{BAD}{GET}");
        let mut connection = connection(&request, &room, &mut heard);
        for _ in 0..4 {
            assert!(once(connection.head()).is_pending(), "stopped at {stop}");
            assert_eq!(room.get(), 0);
        }
        room.set(usize::MAX);
        let result = finish(connection.head());
        assert!(matches!(result, Err(Error::Refused(Refusal::Host))));
        finish(connection.refuse(StatusCode::BAD_GATEWAY)).unwrap();
        finish(connection.close()).unwrap();
        assert_eq!(heard, REFUSED, "stopped at {stop}");
    }
}

#[test]
fn close_finishes_a_refusal_after_head_is_dropped() {
    for stop in 0..=REFUSED.len() {
        let room = Cell::new(stop);
        let mut heard = Vec::new();
        let mut connection = connection(BAD, &room, &mut heard);
        assert!(once(connection.head()).is_pending());
        assert_eq!(room.get(), 0);
        assert!(!connection.is_quiet());
        room.set(usize::MAX);
        finish(connection.close()).unwrap();
        assert_eq!(heard, REFUSED, "stopped at {stop}");
    }
}

#[test]
fn a_refusal_by_the_caller_can_only_be_finished() {
    let expected =
        b"HTTP/1.1 502 Bad Gateway\r\ndate: now\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
    let date = || http::HeaderValue::from_static("now");
    for stop in 0..=expected.len() {
        for retry in [false, true] {
            let room = Cell::new(stop);
            let mut heard = Vec::new();
            let mut connection = connection(GET, &room, &mut heard).dated(date);
            assert!(once(connection.refuse(StatusCode::BAD_GATEWAY)).is_pending());
            assert_eq!(room.get(), 0);
            room.set(usize::MAX);
            if retry {
                finish(connection.refuse(StatusCode::REQUEST_TIMEOUT)).unwrap();
                assert!(finish(connection.head()).unwrap().is_none());
            }
            finish(connection.close()).unwrap();
            assert_eq!(heard, expected, "stopped at {stop}");
        }
    }
}

#[test]
fn a_refusal_cannot_follow_an_answer_that_started() {
    let request = format!("{LAST}G");
    let answer = b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nok";
    for stop in 1..=answer.len() + 1 {
        let room = Cell::new(stop);
        let mut heard = Vec::new();
        let mut connection = connection(&request, &room, &mut heard);
        let parsed = finish(connection.head()).unwrap().unwrap();
        let result = once(connection.answer(parsed, |_| async { text("ok") }));
        if stop <= answer.len() {
            assert!(result.is_pending());
        } else {
            assert!(matches!(result, Poll::Ready(Ok(Next::Close))));
        }
        room.set(usize::MAX);
        finish(connection.refuse(StatusCode::BAD_GATEWAY)).unwrap();
        finish(connection.close()).unwrap();
        assert_eq!(heard, answer, "stopped at {stop}");
    }
}

#[test]
fn dropping_answer_does_not_cut_a_continue_before_a_refusal() {
    let word = b"HTTP/1.1 100 Continue\r\n\r\n";
    for stop in 0..=word.len() {
        let room = Cell::new(stop);
        let mut heard = Vec::new();
        let mut connection = connection(EXPECT, &room, &mut heard);
        let parsed = finish(connection.head()).unwrap().unwrap();
        assert!(once(connection.answer(parsed, echo)).is_pending());
        room.set(usize::MAX);
        finish(connection.refuse(StatusCode::REQUEST_TIMEOUT)).unwrap();
        finish(connection.close()).unwrap();
        let expected = if stop == 0 { &[][..] } else { &word[..] };
        assert_eq!(heard, [expected, TIMEOUT].concat(), "stopped at {stop}");
    }
}

#[test]
fn changing_calls_never_changes_the_refusal() {
    let room = Cell::new(1);
    let mut heard = Vec::new();
    let mut connection = connection(BAD, &room, &mut heard);
    assert!(once(connection.head()).is_pending());
    room.set(7);
    assert!(once(connection.refuse(StatusCode::REQUEST_TIMEOUT)).is_pending());
    assert_eq!(room.get(), 0);
    room.set(usize::MAX);
    finish(connection.arrival()).unwrap();
    let result = finish(connection.head());
    assert!(matches!(result, Err(Error::Refused(Refusal::Host))));
    finish(connection.close()).unwrap();
    assert_eq!(heard, REFUSED);
}
