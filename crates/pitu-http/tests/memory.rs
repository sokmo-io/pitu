//! Buffers of one request after a complete exchange. A global allocator would
//! need unsafe code. Count changes of capacity and check shared slices instead.

use std::fmt::Write;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use http::{Request, Response, Version};
use http_body_util::{BodyExt, Full};
use pitu_http::http2::frame::{HEAD_BYTES, Head, MOST_PAYLOAD, PREFACE, Setting, kind, write};
use pitu_http::http2::hpack::{Encoder, Indexing};
use pitu_http::visitor::{Next, Upload};
use pitu_http::{http2, request, visitor};
use tokio::io::{AsyncRead, AsyncWriteExt, DuplexStream, ReadBuf, duplex};
use tokio::time::Instant;

const SMALL: usize = 1024;
const LARGE: usize = 100_000;
const BODY: &[u8] = &[b'x'; LARGE];

struct Case {
    target: String,
    cookie: String,
    upload: usize,
    answer: usize,
}

impl Case {
    fn method(&self) -> &'static str {
        if self.upload == 0 { "GET" } else { "POST" }
    }

    async fn serve(&self, request: Request<Upload>) -> Response<Full<Bytes>> {
        let path = request.uri().path_and_query().unwrap().as_str();
        let size = if path == "/" {
            SMALL
        } else {
            assert_eq!(path, self.target);
            let cookie = request.headers()["cookie"].as_bytes();
            assert_eq!(cookie, self.cookie.as_bytes());
            // The target and cookie share one head. HTTP/1 keeps the punctuation too.
            let gap = if request.version() == Version::HTTP_11 {
                b" HTTP/1.1\r\nCookie: ".len()
            } else {
                0
            };
            assert_eq!(
                path.as_ptr().wrapping_add(path.len() + gap),
                cookie.as_ptr()
            );
            let body = request.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, &BODY[..self.upload]);
            self.answer
        };
        Response::new(Full::new(Bytes::from_static(&BODY[..size])))
    }
}

// Both ends are here. A missing byte must fail the test instead of hanging it.
fn finish<T>(work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    for _ in 0..16 {
        if let Poll::Ready(done) = work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return done;
        }
    }
    panic!("exchange did not finish")
}

fn take(io: &mut DuplexStream) -> Vec<u8> {
    let mut bytes = vec![0; 2 * LARGE];
    let mut read = ReadBuf::new(&mut bytes);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        let before = read.remaining();
        let Poll::Ready(result) = Pin::new(&mut *io).poll_read(&mut cx, &mut read) else {
            break;
        };
        result.unwrap();
        assert!(read.remaining() < before);
    }
    let size = read.filled().len();
    bytes.truncate(size);
    bytes
}

fn http1(case: &Case) {
    let (mut io, server) = duplex(2 * LARGE);
    let mut connection = visitor::Connection::new(server, request::Limits::default());
    let mut input = format!(
        "{} {} HTTP/1.1\r\nCookie: {}\r\nHost: example.com\r\n",
        case.method(),
        case.target,
        case.cookie
    );
    if case.upload > 0 {
        write!(
            input,
            "Transfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            case.upload
        )
        .unwrap();
        input.push_str(&"x".repeat(case.upload));
        input.push_str("\r\n0\r\n\r\n");
    } else {
        input.push_str("\r\n");
    }
    for (head, size) in [
        ("GET / HTTP/1.1\r\nHost: example.com\r\n\r\n", SMALL),
        (&input, case.answer),
    ] {
        finish(io.write_all(head.as_bytes())).unwrap();
        let head = finish(connection.head()).unwrap().unwrap();
        let next = finish(connection.answer(head, |request| case.serve(request))).unwrap();
        assert_eq!(next, Next::Request);
        let mut expected =
            format!("HTTP/1.1 200 OK\r\ncontent-length: {size}\r\n\r\n").into_bytes();
        expected.extend_from_slice(&BODY[..size]);
        assert_eq!(take(&mut io), expected);
    }
}

fn headers(id: u32, method: &str, path: &str, cookie: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    write::headers(&mut bytes, id, method == "GET", MOST_PAYLOAD, |out| {
        let mut encoder = Encoder::default();
        let mut block = encoder.block(out);
        for (name, value) in [
            (":method", method),
            (":scheme", "https"),
            (":authority", "example.com"),
            (":path", path),
            ("cookie", cookie),
            ("accept", "*/*"),
        ] {
            block.field(name.as_bytes(), value.as_bytes(), Indexing::Without);
        }
    });
    bytes
}

fn answer(mut bytes: &[u8], id: u32, size: usize) {
    let mut expected = Vec::new();
    write::headers(&mut expected, id, false, MOST_PAYLOAD, |out| {
        let mut encoder = Encoder::default();
        let mut block = encoder.block(out);
        block.status(http::StatusCode::OK);
        block.field(
            b"content-length",
            size.to_string().as_bytes(),
            Indexing::Without,
        );
    });
    bytes = bytes
        .strip_prefix(&expected[..])
        .expect("same header block");
    let mut left = size;
    while left > 0 {
        let (head, rest) = bytes.split_first_chunk::<HEAD_BYTES>().unwrap();
        let head = Head::read(*head);
        let length = head.length as usize;
        assert!((1..=left).contains(&length));
        left -= length;
        assert_eq!(
            (head.kind, head.stream, head.flags),
            (kind::DATA, id, u8::from(left == 0))
        );
        bytes = rest.strip_prefix(&BODY[..length]).unwrap();
    }
    assert_eq!(bytes, b"");
}

fn http2(case: &Case) -> (usize, usize) {
    let (mut io, server) = duplex(2 * LARGE);
    let now = Instant::now();
    let mut connection = http2::Connection::new(server, http2::Limits::default(), now, |request| {
        case.serve(request)
    });
    let mut send = |io: &mut DuplexStream, bytes: &[u8]| {
        finish(io.write_all(bytes)).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..4 {
            assert!(connection.poll(&mut cx, now).is_pending());
        }
        connection.memory()
    };
    let mut start = PREFACE.to_vec();
    write::settings(&mut start, &[Setting::InitialWindowSize(200_000)]);
    write::window_update(&mut start, 0, 200_000);
    send(&mut io, &start);
    let _ = take(&mut io);
    let quiet = send(&mut io, &headers(1, "GET", "/", ""));
    answer(&take(&mut io), 1, SMALL);
    let head = headers(3, case.method(), &case.target, &case.cookie);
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
    let mut parts = BODY[..case.upload].chunks(MOST_PAYLOAD as usize).peekable();
    while let Some(part) = parts.next() {
        let mut data = Vec::new();
        let end = parts.peek().is_none();
        write::data(&mut data, 3, u32::try_from(part.len()).unwrap(), end);
        data.extend_from_slice(part);
        memory = send(&mut io, &data);
    }
    assert_eq!(memory, quiet);
    let got = take(&mut io);
    let mut windows = Vec::new();
    // Every half window taken by the application opens the stream again.
    for _ in 0..case.upload / 32_768 {
        write::window_update(&mut windows, 3, 32_768);
    }
    answer(got.strip_prefix(&windows[..]).unwrap(), 3, case.answer);
    (changes, total)
}

#[test]
fn one_warm_request() {
    for (upload, size) in [(0, SMALL), (0, LARGE), (LARGE, SMALL)] {
        let case = Case {
            target: format!("/orders?{}", "filter=x&".repeat(112)),
            cookie: format!("session={}", "a".repeat(592)),
            upload,
            answer: size,
        };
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
