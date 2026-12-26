//! Request bodies: how they are framed, how they stop, and how they go on while the
//! application answers.

use std::collections::VecDeque;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Request};
use http_body::{Body, Frame, SizeHint};
use pitu_http::{Connection, Error, Exchange, Settings, Stage};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufStream, DuplexStream, ReadBuf, duplex,
};
use tokio::time::timeout;

use crate::invariants::{Step, Wire, run, script};

const PATIENCE: Duration = Duration::from_secs(20);

/// What a visitor does next.
#[derive(Debug, Clone)]
enum Part {
    /// Nothing now, and something in the next turn of the task.
    Turn,
    Data(&'static [u8]),
    Trailers,
    /// Nothing more for now, and nobody says when.
    Silence,
    Break,
}

/// The body of a visitor who follows a script.
#[derive(Debug, Default)]
struct Visitor {
    parts: VecDeque<Part>,
    /// Then this part again and again.
    endless: Option<&'static [u8]>,
    /// The body knows its end without another look, also right after an error.
    foresees: bool,
    taken: Arc<AtomicUsize>,
}

impl Visitor {
    fn new(parts: &[Part]) -> Self {
        Self {
            parts: parts.iter().cloned().collect(),
            ..Self::default()
        }
    }
}

impl Body for Visitor {
    type Data = Bytes;
    type Error = &'static str;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
        let next = self.parts.pop_front().or(self.endless.map(Part::Data));
        let frame = match next {
            None => return Poll::Ready(None),
            Some(Part::Silence) => {
                self.parts.push_front(Part::Silence);
                return Poll::Pending;
            }
            Some(Part::Turn) => {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Some(Part::Break) => return Poll::Ready(Some(Err("the visitor left"))),
            Some(Part::Trailers) => Frame::trailers(HeaderMap::new()),
            Some(Part::Data(data)) => {
                self.taken.fetch_add(data.len(), Ordering::Relaxed);
                Frame::data(Bytes::from_static(data))
            }
        };
        Poll::Ready(Some(Ok(frame)))
    }

    fn is_end_stream(&self) -> bool {
        self.foresees && self.parts.is_empty()
    }
}

fn post<S: AsyncRead + AsyncWrite + Unpin>(
    io: S,
    length: Option<usize>,
    body: Visitor,
) -> Exchange<S, Visitor> {
    let mut request = Request::post("/").header("host", "a");
    if let Some(length) = length {
        request = request.header("content-length", length);
    }
    let request = request.body(body).unwrap();
    Connection::new(io)
        .send(request, Settings::default())
        .unwrap()
}

const HEAD: &str = "POST / HTTP/1.1\r\nhost: a\r\n";
const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
const HELLO: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";

#[test]
fn a_body_is_framed_by_its_length_or_in_chunks() {
    use Part::{Data, Trailers};
    let chunked = "transfer-encoding: chunked\r\n\r\n";
    for (length, parts, expected) in [
        (
            Some(5),
            vec![Data(b"ab"), Data(b""), Data(b"cde")],
            "content-length: 5\r\n\r\nabcde",
        ),
        // What the body has beyond its length stays here.
        (
            Some(2),
            vec![Data(b"ab"), Data(b"cde")],
            "content-length: 2\r\n\r\nab",
        ),
        (Some(0), vec![Data(b"ab")], "content-length: 0\r\n\r\n"),
        // A part without data is not the last chunk, and trailers are dropped.
        (
            None,
            vec![
                Data(b""),
                Data(b"ab"),
                Data(b""),
                Data(b"0123456789abcdefg"),
                Trailers,
            ],
            &format!("{chunked}2\r\nab\r\n11\r\n0123456789abcdefg\r\n0\r\n\r\n"),
        ),
        (None, vec![], &format!("{chunked}0\r\n\r\n")),
    ] {
        let expected = format!("{HEAD}{expected}");
        // However few bytes the application takes at once.
        for bite in [1, 2, 3, 7, 50, usize::MAX] {
            let mut steps = script(EMPTY, &[], false);
            steps.insert(0, Step::Hear(expected.len()));
            let wire = Wire::new(steps, bite);
            let heard = wire.heard();
            let mut exchange = post(wire, length, Visitor::new(&parts));
            assert_eq!(exchange.stage(), Stage::Sending);
            run(exchange.head()).unwrap().unwrap();
            assert_eq!(exchange.stage(), Stage::Sent);
            let heard = heard.lock().unwrap().clone();
            assert_eq!(
                String::from_utf8(heard).unwrap(),
                expected,
                "{bite} at once"
            );
            assert!(exchange.into_connection().is_some());
        }
    }
}

#[test]
fn a_body_that_breaks_never_looks_complete() {
    use Part::{Break, Data};
    for (length, parts, sent) in [
        (
            Some(5),
            vec![Data(b"ab"), Break],
            "content-length: 5\r\n\r\nab",
        ),
        (Some(5), vec![Data(b"ab")], "content-length: 5\r\n\r\nab"),
        // Too much at once, so nothing of that part leaves.
        (
            Some(3),
            vec![Data(b"ab"), Data(b"cd")],
            "content-length: 3\r\n\r\nab",
        ),
        (
            None,
            vec![Data(b"ab"), Break],
            "transfer-encoding: chunked\r\n\r\n2\r\nab\r\n",
        ),
    ] {
        for foresees in [false, true] {
            let wire = Wire::new([], usize::MAX);
            let heard = wire.heard();
            let mut visitor = Visitor::new(&parts);
            visitor.foresees = foresees;
            let mut exchange = post(wire, length, visitor);
            let result = run(exchange.head());
            let heard = String::from_utf8(heard.lock().unwrap().clone()).unwrap();
            assert_eq!(heard, format!("{HEAD}{sent}"), "foresees: {foresees}");
            let error = result.unwrap().unwrap_err();
            let expected = matches!(parts.last(), Some(Break));
            assert_eq!(matches!(error, Error::Upload(_)), expected, "{error:?}");
            assert_eq!(matches!(error, Error::UploadLength), !expected, "{error:?}");
            // A part of it left, so nobody may send it again.
            assert!(matches!(run(exchange.head()), Some(Err(Error::OutOfTurn))));
            assert!(run(exchange.data()).unwrap().is_none());
            assert!(!exchange.is_end_stream());
            assert!(exchange.into_request().is_none());
        }
    }
}

/// The application answers after the head of the request and before its body.
fn early(parts: &[Part], answer: &[u8]) -> Exchange<Wire, Visitor> {
    let wire = Wire::new(script(answer, &[], false), usize::MAX);
    let mut exchange = post(wire, None, Visitor::new(parts));
    let head = run(exchange.head()).unwrap().unwrap();
    assert_eq!(head.status(), 200);
    exchange
}

#[test]
fn an_early_answer_is_complete_without_the_rest_of_the_request() {
    use Part::{Data, Silence};
    let mut exchange = early(&[Data(b"ab"), Silence], HELLO);
    assert_eq!(exchange.stage(), Stage::Receiving);
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "hello");
    assert!(exchange.is_end_stream());
    assert!(run(exchange.data()).unwrap().is_none());
    // The visitor is still sending, and the connection cannot be used again.
    assert!(run(exchange.upload()).is_none());
    assert!(exchange.into_connection().is_none());
}

#[test]
fn a_request_that_ends_after_its_answer_ends_the_connection_too() {
    use Part::Data;
    // The first bytes of the answer are there before the request ends.
    let wire = Wire::new(script(HELLO, &[], false), 10);
    let heard = wire.heard();
    let mut exchange = post(
        wire,
        None,
        Visitor::new(&[Data(b"abcdefghijklmnopqrstuvwxyz")]),
    );
    run(exchange.head()).unwrap().unwrap();
    assert_ne!(exchange.stage(), Stage::Sent);
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "hello");
    run(exchange.upload()).unwrap().unwrap();
    assert_eq!(exchange.stage(), Stage::Sent);
    assert!(heard.lock().unwrap().ends_with(b"z\r\n0\r\n\r\n"));
    assert!(exchange.into_connection().is_none());
}

#[test]
fn a_visitor_who_leaves_during_an_early_answer_ends_it() {
    use Part::{Break, Data};
    // The answer stops in the middle, and waits for the rest of the request.
    let wire = Wire::new(script(&HELLO[..HELLO.len() - 3], &[], false), 30);
    let visitor = Visitor::new(&[Data(b"abcdefghijklmnopq"), Break]);
    let mut exchange = post(wire, None, visitor);
    run(exchange.head()).unwrap().unwrap();
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "he");
    let error = run(exchange.data()).unwrap().unwrap().unwrap_err();
    assert!(matches!(error, Error::Upload(_)), "{error:?}");
    assert!(run(exchange.data()).unwrap().is_none());
    assert!(!exchange.is_end_stream() && exchange.into_connection().is_none());
}

#[test]
fn an_upload_without_end_does_not_hold_the_answer_back() {
    let wire = Wire::new(script(HELLO, &[], false), usize::MAX);
    let visitor = Visitor {
        endless: Some(b"more"),
        ..Visitor::default()
    };
    let mut exchange = post(wire, None, visitor);
    run(exchange.head()).unwrap().unwrap();
    assert_eq!(run(exchange.data()).unwrap().unwrap().unwrap(), "hello");
}

#[test]
fn a_switch_before_the_end_of_the_request_is_refused() {
    let switch = b"HTTP/1.1 101 X\r\nUpgrade: websocket\r\n\r\n";
    let wire = Wire::new(script(switch, &[], false), usize::MAX);
    let request = Request::post("/").header("host", "a");
    let request = request.header("upgrade", "websocket");
    let request = request.body(Visitor::new(&[Part::Silence])).unwrap();
    let mut exchange = Connection::new(wire)
        .send(request, Settings::default())
        .unwrap();
    let error = run(exchange.head()).unwrap().unwrap_err();
    assert!(matches!(error, Error::Refused(pitu_http::Refusal::Upgrade)));
    assert!(exchange.into_tunnel().is_none());
}

/// Read the head of a request.
async fn hear(app: &mut DuplexStream) {
    let mut last = [0; 4];
    while last != *b"\r\n\r\n" {
        last.rotate_left(1);
        last[3] = app.read_u8().await.unwrap();
    }
}

const PIECE: &[u8] = &[b'x'; 1000];

#[tokio::test]
async fn both_directions_flow_at_the_same_time() {
    const ROUNDS: usize = 500;
    // So small that nothing fits, if one side waits for the end of the other.
    let (mut app, io) = duplex(100);
    let app = tokio::spawn(async move {
        hear(&mut app).await;
        let length = ROUNDS * PIECE.len();
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
        app.write_all(head.as_bytes()).await.unwrap();
        let mut piece = [0; PIECE.len()];
        for _ in 0..ROUNDS {
            app.write_all(PIECE).await.unwrap();
            app.read_exact(&mut piece).await.unwrap();
            assert_eq!(piece, PIECE);
        }
    });
    let body = Visitor::new(&[const { Part::Data(PIECE) }; ROUNDS]);
    let mut exchange = post(io, Some(ROUNDS * PIECE.len()), body);
    let all = timeout(PATIENCE, async {
        exchange.head().await.unwrap();
        let mut length = 0;
        while let Some(part) = exchange.data().await {
            length += part.unwrap().len();
        }
        exchange.upload().await.unwrap();
        length
    });
    assert_eq!(all.await.unwrap(), ROUNDS * PIECE.len());
    app.await.unwrap();
}

#[tokio::test]
async fn nothing_stays_behind_in_a_stream_that_collects_what_is_written() {
    let (mut app, io) = duplex(1000);
    let body = Visitor::new(&[Part::Data(b"hello"), Part::Silence]);
    let mut exchange = post(BufStream::new(io), Some(10), body);
    // The visitor is slow, and the application should know what it has to say.
    let expected = format!("{HEAD}content-length: 10\r\n\r\nhello");
    let mut heard = vec![0; expected.len()];
    let hear = timeout(PATIENCE, async {
        tokio::select! {
            _ = exchange.head() => panic!("there is no answer"),
            read = app.read_exact(&mut heard) => read.unwrap(),
        }
    });
    hear.await.expect("the start of the request arrives");
    assert_eq!(heard, expected.as_bytes());
}

#[tokio::test]
async fn an_upload_goes_on_while_nobody_has_room_for_the_answer() {
    let (mut app, io) = duplex(100);
    let app = tokio::spawn(async move {
        hear(&mut app).await;
        app.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 200\r\n\r\n")
            .await
            .unwrap();
        // It wants the whole request before the rest of the answer.
        let mut body = vec![0; 20 * PIECE.len()];
        app.read_exact(&mut body).await.unwrap();
        app.write_all(&PIECE[..200]).await.unwrap();
        app
    });
    let body = Visitor::new(&[const { Part::Data(PIECE) }; 20]);
    let mut exchange = post(io, Some(20 * PIECE.len()), body);
    timeout(PATIENCE, async {
        exchange.head().await.unwrap();
        // The visitor sends and does not read.
        exchange.upload().await.unwrap();
        assert_eq!(exchange.stage(), Stage::Sent);
        let mut length = 0;
        while let Some(part) = exchange.data().await {
            length += part.unwrap().len();
        }
        assert_eq!(length, 200);
    })
    .await
    .unwrap();
    drop(app.await.unwrap());
}

/// An application that never answers, and each write to it.
#[derive(Debug, Default)]
struct Writes {
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    /// It takes nothing at first, and is gone when somebody looks again.
    leaves: bool,
    /// It takes one write and never another one.
    stops: bool,
}

impl AsyncRead for Writes {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.leaves && !self.seen.lock().unwrap().is_empty() {
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    }
}

impl AsyncWrite for Writes {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[IoSlice::new(bytes)])
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.stops && !self.seen.lock().unwrap().is_empty() {
            return Poll::Pending;
        }
        let bytes: Vec<u8> = parts.iter().flat_map(|part| part.iter().copied()).collect();
        let size = bytes.len();
        self.seen.lock().unwrap().push(bytes);
        if self.leaves {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(Ok(size))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn parts_that_are_there_leave_together_and_none_waits_for_the_next() {
    const FRAME: &[u8] = &[b'x'; 16 * 1024];
    let data = Part::Data(FRAME);
    let small = Part::Data(b"ab");
    for (parts, expected) in [
        // All that is there leaves with the head.
        (vec![data.clone(); 6], vec![6 * FRAME.len()]),
        // Eight parts at once, however small they are, and then the error.
        (vec![small.clone(); 10], vec![16, 4]),
        (
            vec![small, data.clone(), Part::Silence],
            vec![FRAME.len() + 2],
        ),
        (vec![Part::Silence], vec![0]),
        // One part in each turn, as over HTTP/1.1. The first leaves with the head, and a
        // turn without a part ends the wait.
        (
            [&[&data; 5][..], &[&data, &Part::Turn], &[&data]]
                .concat()
                .into_iter()
                .flat_map(|part| [part.clone(), Part::Turn])
                .collect(),
            vec![FRAME.len(), 5 * FRAME.len(), FRAME.len()],
        ),
        (vec![Part::Break], vec![0]),
    ] {
        let app = Writes::default();
        let seen = Arc::clone(&app.seen);
        let mut exchange = post(app, Some(7 * FRAME.len()), Visitor::new(&parts));
        let _ = run(exchange.head());
        let seen = seen.lock().unwrap();
        let head = seen[0].windows(4).position(|part| part == b"\r\n\r\n");
        let mut sizes: Vec<usize> = seen.iter().map(Vec::len).collect();
        sizes[0] -= head.unwrap() + 4;
        assert_eq!(sizes, expected);
    }
}

/// An upload that arrived, one part of 16 KiB in each turn as over HTTP/1.1.
fn arrived(size: usize) -> Vec<Part> {
    const TEXT: &[u8] = &[b'x'; 16 * 1024];
    let whole = std::iter::repeat_n(TEXT, size / TEXT.len());
    let parts = whole.chain([&TEXT[..size % TEXT.len()]]);
    let parts = parts.filter(|part| !part.is_empty());
    parts
        .flat_map(|part| [Part::Data(part), Part::Turn])
        .collect()
}

/// What each write of an upload brings, without the head.
fn writes(exchange: &mut Exchange<Writes, Visitor>, seen: &Mutex<Vec<Vec<u8>>>) -> Vec<usize> {
    let _ = run(exchange.head());
    let seen = seen.lock().unwrap();
    let head = seen[0].windows(4).position(|part| part == b"\r\n\r\n");
    let mut sizes: Vec<usize> = seen.iter().map(Vec::len).collect();
    sizes[0] -= head.unwrap() + 4;
    sizes
}

#[test]
fn an_upload_that_has_arrived_needs_few_writes() {
    const PART: usize = 16 * 1024;
    for (size, expected) in [
        (PART, vec![PART]),
        (100_000, vec![PART, 100_000 - PART]),
        // With parts of 16 KiB no write has more than 128 KiB.
        (20 * PART, vec![PART, 8 * PART, 8 * PART, 3 * PART]),
    ] {
        for length in [Some(size), None] {
            let app = Writes::default();
            let seen = Arc::clone(&app.seen);
            let mut exchange = post(app, length, Visitor::new(&arrived(size)));
            let mut found = writes(&mut exchange, &seen);
            if length.is_none() {
                found = chunks(&seen);
                // The end can come a turn after the last part.
                found.retain(|&size| size > 0);
            }
            assert_eq!(found, expected, "{size} {length:?}");
        }
    }
}

/// Whatever is missing, and however little of it.
#[test]
fn nothing_waits_for_the_rest_of_an_upload() {
    const PART: usize = 16 * 1024;
    for there in [1, 100, PART, 3 * PART, 5 * PART + 7, 100_000 - 1] {
        let mut parts = arrived(there);
        // A visitor who is silent wakes nobody, so the client has to do that itself.
        assert!(matches!(parts.pop(), Some(Part::Turn)));
        parts.push(Part::Silence);
        for length in [Some(100_000), None] {
            let visitor = Visitor::new(&parts);
            let taken = Arc::clone(&visitor.taken);
            let app = Writes::default();
            let seen = Arc::clone(&app.seen);
            let mut exchange = post(app, length, visitor);
            let mut sizes = writes(&mut exchange, &seen);
            if length.is_none() {
                sizes = chunks(&seen);
            }
            assert_eq!(taken.load(Ordering::Relaxed), there);
            assert_eq!(sizes.iter().sum::<usize>(), there, "{there} {length:?}");
            assert_eq!(exchange.stage(), Stage::Receiving);
        }
    }
}

/// The size of the chunk in each write.
fn chunks(seen: &Mutex<Vec<Vec<u8>>>) -> Vec<usize> {
    let seen = seen.lock().unwrap();
    let sizes = seen.iter().map(|write| {
        let start = write.windows(4).position(|part| part == b"\r\n\r\n");
        let start = start.filter(|_| write.starts_with(b"POST"));
        chunk(&write[start.map_or(0, |start| start + 4)..]).0
    });
    sizes.collect()
}

/// The last part goes along as a whole. So an application that takes nothing leaves less
/// than 128 KiB and one part here, and the visitor is not asked for more.
#[test]
fn an_upload_holds_at_most_one_part_more_than_it_gathers() {
    const TEXT: &[u8] = &[b'x'; 64 * 1024];
    for part in [16 * 1024, 40_000, 48 * 1024, TEXT.len()] {
        let gathered = (128 * 1024_usize).div_ceil(part) * part;
        assert!(gathered < 128 * 1024 + part);
        for (has_length, at_once) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut parts = vec![Part::Data(&TEXT[..part])];
            if !at_once {
                parts.push(Part::Turn);
            }
            let visitor = Visitor::new(&vec![parts; 20].concat());
            let taken = Arc::clone(&visitor.taken);
            let app = Writes {
                stops: true,
                ..Writes::default()
            };
            let mut exchange = post(app, has_length.then_some(20 * part), visitor);
            assert!(run(exchange.head()).is_none());
            assert_eq!(exchange.stage(), Stage::Sending);
            // Only what is there at once leaves with the head.
            let first = if at_once { gathered } else { part };
            assert_eq!(taken.load(Ordering::Relaxed), first + gathered);
        }
    }
}

/// Many uploads at once would hold much more memory, so they gather more only while few run.
#[test]
fn an_upload_gathers_much_only_while_few_run() {
    const PART: usize = 16 * 1024;
    // It waits for its visitor, and holds nothing.
    let waiting = || {
        let parts = [Part::Silence];
        let mut exchange = post(Writes::default(), Some(100_000), Visitor::new(&parts));
        let _ = run(exchange.head());
        assert_eq!(exchange.stage(), Stage::Receiving);
        exchange
    };
    let upload = |parts: &[Part]| {
        let app = Writes::default();
        let seen = Arc::clone(&app.seen);
        let mut exchange = post(app, Some(100_000), Visitor::new(parts));
        writes(&mut exchange, &seen)
    };
    let next = || upload(&arrived(100_000));
    let few = [PART, 100_000 - PART];
    let many = [PART, 2 * PART, 2 * PART, 100_000 - 5 * PART];
    let mut others: Vec<_> = (0..15).map(|_| waiting()).collect();
    assert_eq!(next(), few);
    // One that ended does not count, although its connection is still there.
    let app = Writes::default();
    let seen = Arc::clone(&app.seen);
    let mut ended = post(app, Some(100_000), Visitor::new(&arrived(100_000)));
    assert_eq!(writes(&mut ended, &seen), few);
    assert_eq!(next(), few);
    others.push(waiting());
    assert_eq!(next(), many);
    // What is there without another look leaves in parts too.
    let at_once: Vec<_> = arrived(100_000)
        .into_iter()
        .filter(|part| matches!(part, Part::Data(_)))
        .collect();
    assert_eq!(upload(&at_once), [4 * PART, 100_000 - 4 * PART]);
    // One that is given up does not count either.
    others.pop();
    assert_eq!(next(), few);
    // One that failed does not count either, although somebody still has it.
    let broken = [Part::Data(b"ab"), Part::Break];
    let mut failed = post(Writes::default(), Some(5), Visitor::new(&broken));
    assert!(run(failed.head()).unwrap().is_err());
    assert_eq!(next(), few);
    // One that is sent again counts, also when its visitor has nothing left to give.
    let gone = Writes {
        leaves: true,
        ..Writes::default()
    };
    let mut exchange = post(gone, Some(100_000), Visitor::new(&at_once));
    assert!(run(exchange.head()).unwrap().is_err());
    let request = exchange.into_request().unwrap();
    assert_eq!(next(), few);
    let mut again = Connection::new(Writes::default())
        .send(request, Settings::default())
        .unwrap();
    assert_eq!(next(), many);
    assert!(run(again.head()).is_none());
    assert_eq!(again.stage(), Stage::Sent);
    assert_eq!(next(), few);
    // Requests without a body are no uploads.
    let _requests: Vec<_> = (0..20)
        .map(|_| post(Writes::default(), Some(0), Visitor::new(&[])))
        .collect();
    assert_eq!(next(), few);
}

#[test]
fn parts_without_a_length_leave_together_as_one_chunk() {
    const FRAME: &[u8] = &[b'x'; 16 * 1024];
    let data = Part::Data(FRAME);
    let small = Part::Data(b"ab");
    // The size of the chunk in each write, or 0 for none, and whether the body ends.
    for (parts, expected) in [
        (vec![data.clone(); 6], vec![(6 * FRAME.len(), true)]),
        (vec![small.clone(); 10], vec![(16, false), (4, true)]),
        (vec![], vec![(0, true)]),
        // Nothing waits for a visitor who is silent.
        (vec![small.clone(), Part::Silence], vec![(2, false)]),
        (vec![Part::Silence], vec![(0, false)]),
        // One part in each turn, as over HTTP/1.1.
        (
            [&[&data; 5][..], &[&small, &Part::Turn], &[&small]]
                .concat()
                .into_iter()
                .flat_map(|part| [part.clone(), Part::Turn])
                .collect(),
            vec![
                (FRAME.len(), false),
                (4 * FRAME.len() + 2, false),
                (2, true),
            ],
        ),
        // What came before the end of the visitor leaves, and nothing looks complete.
        (vec![small, Part::Break], vec![(2, false)]),
    ] {
        let app = Writes::default();
        let seen = Arc::clone(&app.seen);
        let mut exchange = post(app, None, Visitor::new(&parts));
        let _ = run(exchange.head());
        let mut seen = seen.lock().unwrap().clone();
        let head = seen[0].windows(4).position(|part| part == b"\r\n\r\n");
        seen[0].drain(..head.unwrap() + 4);
        let written: Vec<_> = seen.iter().map(|write| chunk(write)).collect();
        assert_eq!(written, expected);
    }
}

/// The size of the only chunk in a write, and whether the end follows it.
fn chunk(write: &[u8]) -> (usize, bool) {
    let last = b"0\r\n\r\n";
    let (write, ends) = match write.strip_suffix(last) {
        Some(rest) if rest.is_empty() || rest.ends_with(b"\r\n") => (rest, true),
        _ => (write, false),
    };
    if write.is_empty() {
        return (0, ends);
    }
    let line = write.windows(2).position(|part| part == b"\r\n").unwrap();
    let size = usize::from_str_radix(std::str::from_utf8(&write[..line]).unwrap(), 16).unwrap();
    assert_eq!(write.len(), line + 2 + size + 2);
    assert!(write.ends_with(b"\r\n"));
    (size, ends)
}

#[test]
fn a_request_that_comes_back_still_has_the_parts_that_were_ready() {
    let parts = [const { Part::Data(b"0123456789") }; 12];
    let body = "0123456789".repeat(12);
    let whole = format!("content-length: 120\r\n\r\n{body}");
    let (first, second) = body.split_at(80);
    let chunks =
        format!("transfer-encoding: chunked\r\n\r\n50\r\n{first}\r\n28\r\n{second}\r\n0\r\n\r\n");
    for (announced, known, expected) in [
        (true, true, &whole),
        (false, true, &whole),
        (false, false, &chunks),
    ] {
        // It takes parts of the body from the visitor, and none of them leaves.
        let gone = Writes {
            leaves: true,
            ..Writes::default()
        };
        let mut request = Request::post("/").header("host", "a");
        if announced {
            request = request.header("content-length", 120);
        }
        let body = Known(Visitor::new(&parts), known.then_some(120));
        let mut request = request.body(body).unwrap();
        for _ in 0..2 {
            let gone = Writes {
                seen: Arc::default(),
                ..gone
            };
            let mut exchange = Connection::new(gone)
                .send(request, Settings::default())
                .unwrap();
            assert!(run(exchange.head()).unwrap().is_err());
            request = exchange.into_request().unwrap();
        }
        let app = Writes::default();
        let seen = Arc::clone(&app.seen);
        let mut exchange = Connection::new(app)
            .send(request, Settings::default())
            .unwrap();
        assert!(run(exchange.head()).is_none());
        assert_eq!(exchange.stage(), Stage::Sent);
        let seen = String::from_utf8(seen.lock().unwrap().concat()).unwrap();
        assert_eq!(seen, format!("{HEAD}{expected}"));
    }
}

#[test]
fn every_method_states_the_length_of_its_body() {
    for method in ["GET", "DELETE", "OPTIONS", "QUERY", "POST", "PUT"] {
        let body = Visitor {
            foresees: true,
            ..Visitor::new(&[Part::Data(b"01234"), Part::Data(b"56789")])
        };
        let request = Request::builder().method(method).uri("/");
        let request = request.header("host", "a").body(body).unwrap();
        let gone = Writes {
            leaves: true,
            ..Writes::default()
        };
        let mut exchange = Connection::new(gone)
            .send(request, Settings::default())
            .unwrap();
        assert!(run(exchange.head()).unwrap().is_err());
        let request = exchange.into_request().unwrap();
        let app = Writes::default();
        let seen = Arc::clone(&app.seen);
        let mut exchange = Connection::new(app)
            .send(request, Settings::default())
            .unwrap();
        assert!(run(exchange.head()).is_none());
        let seen = String::from_utf8(seen.lock().unwrap().concat()).unwrap();
        let expected =
            format!("{method} / HTTP/1.1\r\nhost: a\r\ncontent-length: 10\r\n\r\n0123456789");
        assert_eq!(seen, expected);
    }
}

/// A body that can know how much is left.
struct Known(Visitor, Option<u64>);

impl Body for Known {
    type Data = Bytes;
    type Error = &'static str;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
        let frame = Pin::new(&mut self.0).poll_frame(cx);
        if let (Poll::Ready(Some(Ok(frame))), Some(left)) = (&frame, &mut self.1) {
            *left -= frame.data_ref().map_or(0, Bytes::len) as u64;
        }
        frame
    }

    fn size_hint(&self) -> SizeHint {
        self.1.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

#[tokio::test]
async fn neither_side_is_read_faster_than_the_other_one_takes_it() {
    // The application takes 100 bytes and then stops.
    let (_app, io) = duplex(100);
    let visitor = Visitor {
        endless: Some(PIECE),
        ..Visitor::default()
    };
    let taken = Arc::clone(&visitor.taken);
    let mut exchange = post(io, None, visitor);
    let head = timeout(Duration::from_millis(20), exchange.head());
    assert!(head.await.is_err());
    assert_eq!(exchange.stage(), Stage::Sending);
    // As many parts as may leave together.
    assert!(taken.load(Ordering::Relaxed) <= 8 * PIECE.len());

    // And here nobody takes the answer.
    let (mut app, io) = duplex(100);
    let mut exchange = post(io, Some(0), Visitor::default());
    let written = AtomicUsize::new(0);
    let app = async {
        hear(&mut app).await;
        app.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        loop {
            app.write_all(&PIECE[..10]).await.unwrap();
            written.fetch_add(10, Ordering::Relaxed);
        }
    };
    let visitor = async {
        exchange.head().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::select! {
        () = app => {}
        () = visitor => {}
    }
    assert!(written.load(Ordering::Relaxed) <= 200);
}

#[tokio::test]
async fn an_application_that_leaves_during_an_upload_can_have_answered() {
    for (answer, status) in [
        (
            &b"HTTP/1.1 413 No\r\nContent-Length: 0\r\n\r\n"[..],
            Some(413),
        ),
        (b"", None),
    ] {
        let (mut app, io) = duplex(100);
        let visitor = Visitor {
            endless: Some(PIECE),
            ..Visitor::default()
        };
        let mut exchange = post(io, None, visitor);
        let app = async {
            hear(&mut app).await;
            app.write_all(answer).await.unwrap();
            drop(app);
        };
        let (head, ()) = tokio::join!(timeout(PATIENCE, exchange.head()), app);
        match (head.unwrap(), status) {
            (Ok(head), Some(status)) => assert_eq!(head.status(), status),
            (Err(Error::Closed), None) => {}
            (head, _) => panic!("{head:?}"),
        }
        assert!(exchange.into_connection().is_none());
    }
}
