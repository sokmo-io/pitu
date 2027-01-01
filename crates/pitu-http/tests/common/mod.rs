use std::fmt::Write;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use http::{Request, Response, Version};
use http_body_util::Full;
use pitu_http::http2::frame::{HEAD_BYTES, Head, MOST_PAYLOAD, PREFACE, Setting, kind, write};
use pitu_http::http2::hpack::{Encoder, Indexing};
use pitu_http::visitor::{Next, Upload};
use pitu_http::{http2, visitor};
use tokio::io::{AsyncRead, DuplexStream, ReadBuf};
use tokio::time::Instant;

pub const SMALL: usize = 1024;
pub const LARGE: usize = 100_000;
pub const BODY: &[u8] = &[b'x'; LARGE];

pub struct Case {
    target: String,
    cookie: String,
    pub upload: usize,
    pub answer: usize,
}

impl Case {
    fn method(&self) -> &'static str {
        if self.upload == 0 { "GET" } else { "POST" }
    }

    pub fn new(upload: usize, answer: usize) -> Self {
        Self {
            target: format!("/orders?{}", "filter=x&".repeat(112)),
            cookie: format!("session={}", "a".repeat(592)),
            upload,
            answer,
        }
    }

    pub fn check_request<B>(&self, request: &Request<B>) {
        assert_eq!(request.method(), self.method());
        let path = request.uri().path_and_query().unwrap().as_str();
        assert_eq!(path, self.target);
        let cookie = request.headers()["cookie"].as_bytes();
        assert_eq!(cookie, self.cookie.as_bytes());
    }

    pub fn check_shared(request: &Request<Upload>) {
        let path = request.uri().path_and_query().unwrap().as_str();
        let cookie = request.headers()["cookie"].as_bytes();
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
    }

    pub fn headers(&self, id: u32) -> Vec<u8> {
        headers(id, self.method(), &self.target, &self.cookie)
    }

    pub fn data(&self, id: u32) -> impl Iterator<Item = Vec<u8>> {
        let mut parts = BODY[..self.upload].chunks(MOST_PAYLOAD as usize).peekable();
        std::iter::from_fn(move || {
            let part = parts.next()?;
            let mut data = Vec::new();
            let end = parts.peek().is_none();
            write::data(&mut data, id, u32::try_from(part.len()).unwrap(), end);
            data.extend_from_slice(part);
            Some(data)
        })
    }

    pub fn check_answer(&self, got: &[u8], id: u32) {
        let mut windows = Vec::new();
        // Every half window taken by the application opens the stream again.
        for _ in 0..self.upload / 32_768 {
            write::window_update(&mut windows, id, 32_768);
        }
        answer(got.strip_prefix(&windows[..]).unwrap(), id, self.answer);
    }
}

pub fn response(size: usize) -> Response<Full<Bytes>> {
    Response::new(Full::new(Bytes::from_static(&BODY[..size])))
}

// Both ends are here. A missing byte must fail the test instead of hanging it.
pub fn finish<T>(work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    for _ in 0..16 {
        if let Poll::Ready(done) = work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return done;
        }
    }
    panic!("exchange did not finish")
}

pub fn take(io: &mut DuplexStream) -> Vec<u8> {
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

pub fn http1_input(case: &Case) -> String {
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
    input
}

pub fn answer_http1<F: Future<Output = Response<Full<Bytes>>>>(
    connection: &mut visitor::Connection<DuplexStream>,
    application: impl FnOnce(Request<Upload>) -> F,
) {
    let head = finish(connection.head()).unwrap().unwrap();
    let next = finish(connection.answer(head, application)).unwrap();
    assert_eq!(next, Next::Request);
}

pub fn check_http1(io: &mut DuplexStream, size: usize) {
    assert_eq!(take(io), expected_http1(size, ""));
}

pub fn expected_http1(size: usize, fields: &str) -> Vec<u8> {
    let mut expected =
        format!("HTTP/1.1 200 OK\r\n{fields}content-length: {size}\r\n\r\n").into_bytes();
    expected.extend_from_slice(&BODY[..size]);
    expected
}

pub const POLLS: usize = 4;

pub fn http2_poller<F: Future<Output = Response<Full<Bytes>>>>(
    server: DuplexStream,
    application: impl FnMut(Request<Upload>) -> F,
) -> impl FnMut() -> usize {
    let now = Instant::now();
    let mut connection = http2::Connection::new(server, http2::Limits::default(), now, application);
    move || {
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..POLLS {
            assert!(connection.poll(&mut cx, now).is_pending());
        }
        connection.memory()
    }
}

pub fn start(window: u32) -> Vec<u8> {
    let mut start = PREFACE.to_vec();
    write::settings(&mut start, &[Setting::InitialWindowSize(200_000)]);
    write::window_update(&mut start, 0, window);
    start
}

pub fn headers(id: u32, method: &str, path: &str, cookie: &str) -> Vec<u8> {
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

pub fn answer(mut bytes: &[u8], id: u32, size: usize) {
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
    check_data(bytes, id, size);
}

pub fn check_data(mut bytes: &[u8], id: u32, size: usize) {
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
