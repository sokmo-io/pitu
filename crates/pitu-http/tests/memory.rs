//! Buffers of one request after a complete exchange. A global allocator would
//! need unsafe code. Count changes of capacity and check shared slices instead.

mod common;

use std::task::{Context, Waker};

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use pitu_http::http2::frame::{HEAD_BYTES, MOST_PAYLOAD, PREFACE, Setting, write};
use pitu_http::http2::hpack::{Encoder, Indexing};
use pitu_http::visitor::Upload;
use pitu_http::{http2, request, visitor};
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};
use tokio::time::Instant;

use common::{
    BODY, Case, LARGE, SMALL, answer, answer_http1, check_http1, finish, headers, http1_input,
    http2_poller, response, start, take,
};

impl Case {
    async fn serve(&self, request: Request<Upload>) -> Response<Full<Bytes>> {
        let path = request.uri().path_and_query().unwrap().as_str();
        let size = if path == "/" {
            SMALL
        } else {
            self.check_request(&request);
            Case::check_shared(&request);
            let body = request.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, &BODY[..self.upload]);
            self.answer
        };
        response(size)
    }
}

fn http1(case: &Case) {
    let (mut io, server) = duplex(2 * LARGE);
    let mut connection = visitor::Connection::new(server, request::Limits::default());
    let input = http1_input(case);
    for (head, size) in [
        ("GET / HTTP/1.1\r\nHost: example.com\r\n\r\n", SMALL),
        (&input, case.answer),
    ] {
        finish(io.write_all(head.as_bytes())).unwrap();
        answer_http1(&mut connection, |request| case.serve(request));
        check_http1(&mut io, size);
    }
}

fn http2(case: &Case) -> (usize, usize) {
    let (mut io, server) = duplex(2 * LARGE);
    let mut poll = http2_poller(server, |request| case.serve(request));
    let mut send = |io: &mut DuplexStream, bytes: &[u8]| {
        finish(io.write_all(bytes)).unwrap();
        poll()
    };
    send(&mut io, &start(200_000));
    let _ = take(&mut io);
    let quiet = send(&mut io, &headers(1, "GET", "/", ""));
    answer(&take(&mut io), 1, SMALL);
    // Neither side added a field to its header table.
    assert_eq!(quiet, 0);
    let head = case.headers(3);
    let (mut changes, mut total, mut last) = (0, 0, 0);
    for byte in &head[..head.len() - 1] {
        // No stream or table changes until the last byte, so the difference
        // is just the capacity of the unfinished frame.
        let capacity = send(&mut io, std::slice::from_ref(byte)) - quiet;
        assert!(capacity <= head.len());
        if capacity != last {
            changes += 1;
            total += capacity;
            last = capacity;
        }
    }
    let mut memory = send(&mut io, &head[head.len() - 1..]);
    for data in case.data(3) {
        memory = send(&mut io, &data);
    }
    assert_eq!(memory, quiet);
    case.check_answer(&take(&mut io), 3);
    (changes, total)
}

#[test]
fn one_warm_request() {
    for (upload, size) in [(0, SMALL), (0, LARGE), (LARGE, SMALL)] {
        let case = Case::new(upload, size);
        http1(&case);
        let (changes, total) = http2(&case);
        // Double to the nine-byte head, then from nine up to the 1175-byte frame.
        assert!(changes <= 13 && total <= 3485);
    }
    a_split_frame_never_reserves_past_its_end();
}

fn a_split_frame_never_reserves_past_its_end() {
    let (mut io, server) = duplex(2 * LARGE);
    let now = Instant::now();
    let mut connection = http2::Connection::new(server, http2::Limits::default(), now, |_| async {
        Response::new(Full::new(Bytes::from_static(&BODY[..SMALL])))
    });
    let mut send = |io: &mut DuplexStream, part: &[u8]| {
        finish(io.write_all(part)).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(connection.poll(&mut cx, now).is_pending());
        connection.memory()
    };
    let mut start = PREFACE.to_vec();
    write::settings(&mut start, &[]);
    let quiet = send(&mut io, &start);
    let _ = take(&mut io);
    let mut frame = Vec::new();
    write::headers(&mut frame, 1, true, MOST_PAYLOAD, |out| {
        // Three indexed fields, a literal name and a three-byte length.
        let mut encoder = Encoder::default();
        let mut block = encoder.block(out);
        block.field(b":method", b"GET", Indexing::Without);
        block.field(b":scheme", b"https", Indexing::Without);
        block.field(b":path", b"/", Indexing::Without);
        let value = vec![b'~'; MOST_PAYLOAD as usize - 9];
        block.field(b"x", &value, Indexing::Without);
    });
    assert_eq!(frame.len(), HEAD_BYTES + MOST_PAYLOAD as usize);
    let (last, rest) = frame.split_last().unwrap();
    for part in rest.chunks(257) {
        let capacity = send(&mut io, part) - quiet;
        assert!(capacity <= frame.len());
    }
    assert_eq!(send(&mut io, std::slice::from_ref(last)), quiet);
    answer(&take(&mut io), 1, SMALL);
    assert_eq!(connection.open(), 0);
}

#[test]
fn one_event_stream_after_a_busy_page() {
    for page in [30, 60, 99] {
        let (peak, after) = bursts(&[page, page]);
        assert!(
            after < peak / 2,
            "{page}: still holds {after} of {peak} bytes"
        );
    }
}

#[test]
fn repeated_pages_need_no_new_room() {
    bursts(&[20, 20, 20, 20, 19]);
}

fn bursts(pages: &[u32]) -> (usize, usize) {
    let (mut io, server) = duplex(2 * LARGE);
    let now = Instant::now();
    let event = b"data: hello\n\n";
    let mut connection = http2::Connection::new(server, http2::Limits::default(), now, |request| {
        let response = if request.uri().path() == "/events" {
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Full::new(Bytes::from_static(event)))
                .unwrap()
        } else {
            Response::new(Full::new(Bytes::from_static(b"x")))
        };
        std::future::ready(response)
    });
    let mut send = |bytes: &[u8], open| {
        finish(io.write_all(bytes)).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(connection.poll(&mut cx, now).is_pending());
        assert_eq!(connection.open(), open);
        connection.memory()
    };
    // A window for each answer lets us sample after every open and close.
    let mut start = PREFACE.to_vec();
    write::settings(&mut start, &[Setting::InitialWindowSize(0)]);
    start.extend(headers(1, "GET", "/events", ""));
    let mut after = send(&start, 1);
    let mut peak = after;
    let mut first = 3;
    for (page, &count) in pages.iter().enumerate() {
        let before = after;
        let mut changes = 0;
        for n in 0..count {
            let held = send(&headers(first + 2 * n, "GET", "/", ""), n as usize + 2);
            changes += usize::from(held != after);
            after = held;
        }
        peak = after;
        for n in 0..count {
            let mut window = Vec::new();
            write::window_update(&mut window, first + 2 * n, 1);
            let held = send(&window, (count - n) as usize);
            changes += usize::from(held != after);
            after = held;
        }
        if page > 0 {
            assert_eq!(changes, 0, "{before} -> {after} bytes");
        }
        first += 2 * count;
    }
    // Then only the event stream is left, and the visitor sends a sign of life now and then.
    for _ in 0..32 {
        after = send(&[0, 0, 8, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 1);
    }
    let mut last = Vec::new();
    write::window_update(&mut last, 1, 100);
    send(&last, 0);
    assert!(take(&mut io).ends_with(event));
    (peak, after)
}
