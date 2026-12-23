//! How long it takes to read the head of an answer and a chunked body.
//!
//! `cargo bench -p pitu-http`. It compares the splitter of this crate with httparse
//! and with the same splitter without `memchr`. All of them end in a `HeaderMap`
//! whose values share one piece of memory. httparse also takes a line feed alone for
//! the end of a line, which this crate would have to refuse in a pass of its own.

use std::fmt::Write;
use std::hint::black_box;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use pitu_http::Settings;
use pitu_http::answer::{Asked, Reader};
use pitu_http::chunked::Chunks;

const SMALL: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1024\r\n\
    Date: Wed, 23 Dec 2026 05:36:10 GMT\r\n\r\n";

/// What a Laravel application sends with a page.
fn page() -> String {
    let cookie = "eyJpdiI6Ik".repeat(34);
    format!(
        "HTTP/1.1 200 OK\r\nDate: Wed, 23 Dec 2026 05:36:10 GMT\r\n\
         Content-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\
         Connection: keep-alive\r\nVary: X-Inertia\r\nCache-Control: no-cache, private\r\n\
         X-Frame-Options: SAMEORIGIN\r\nX-Content-Type-Options: nosniff\r\n\
         Set-Cookie: XSRF-TOKEN={cookie}; expires=Wed, 23 Dec 2026 07:36:10 GMT; path=/\r\n\
         Set-Cookie: shop_session={cookie}; path=/; httponly; samesite=lax\r\n\r\n"
    )
}

fn large() -> String {
    let mut head = "HTTP/1.1 200 OK\r\n".to_owned();
    for number in 0..60 {
        write!(head, "X-Header-{number}: some value of a usual length\r\n").unwrap();
    }
    head + "\r\n"
}

fn ours(bytes: &[u8]) -> HeaderMap {
    let mut bytes = BytesMut::from(bytes);
    let head = Reader::default().read(&mut bytes, &Asked::default(), &Settings::default());
    head.unwrap().unwrap().response.into_parts().0.headers
}

fn httparse(bytes: &[u8]) -> HeaderMap {
    let bytes = Bytes::copy_from_slice(bytes);
    let mut lines = [httparse::EMPTY_HEADER; 100];
    let mut head = httparse::Response::new(&mut lines);
    assert!(head.parse(&bytes).unwrap().is_complete());
    black_box(StatusCode::from_u16(head.code.unwrap()).unwrap());
    let mut headers = HeaderMap::with_capacity(head.headers.len());
    for line in head.headers.iter() {
        let value = HeaderValue::from_maybe_shared(bytes.slice_ref(line.value));
        let name = HeaderName::from_bytes(line.name.as_bytes()).unwrap();
        headers.append(name, value.unwrap());
    }
    headers
}

fn plain(bytes: &[u8]) -> HeaderMap {
    let bytes = Bytes::copy_from_slice(bytes);
    let find = |byte: u8, text: &[u8]| text.iter().position(|&found| found == byte);
    // One pass for the end and one for the lines, as in the crate.
    let (mut count, mut rest) = (0, &bytes[..]);
    loop {
        let end = find(b'\n', rest).unwrap();
        let line = rest[..end].strip_suffix(b"\r").unwrap();
        rest = &rest[end + 1..];
        if line.is_empty() {
            break;
        }
        count += 1;
    }
    let mut headers = HeaderMap::with_capacity(count - 1);
    let mut rest = &bytes[..];
    loop {
        let end = find(b'\n', rest).unwrap();
        let line = &rest[..end - 1];
        rest = &rest[end + 1..];
        if line.is_empty() {
            return headers;
        }
        if line.starts_with(b"HTTP/1.1 ") {
            black_box(StatusCode::from_bytes(&line[9..12]).unwrap());
            continue;
        }
        let colon = find(b':', line).unwrap();
        let name = HeaderName::from_bytes(&line[..colon]).unwrap();
        let value = bytes.slice_ref(line[colon + 1..].trim_ascii());
        headers.append(name, HeaderValue::from_maybe_shared(value).unwrap());
    }
}

/// The middle and the fastest of many short runs, for one call.
fn time<T>(mut call: impl FnMut() -> T) -> (Duration, Duration) {
    const CALLS: u32 = 2_000;
    let mut runs: Vec<_> = (0..201)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..CALLS {
                black_box(call());
            }
            start.elapsed() / CALLS
        })
        .collect();
    runs.sort_unstable();
    (runs[runs.len() / 2], runs[0])
}

type Read = fn(&[u8]) -> HeaderMap;

fn main() {
    for (name, head) in [
        ("small", SMALL.to_owned()),
        ("page", page()),
        ("large", large()),
    ] {
        let head = head.as_bytes();
        let readers: [(&str, Read); 3] = [("ours", ours), ("httparse", httparse), ("plain", plain)];
        for (reader, read) in readers {
            assert_eq!(read(head), ours(head));
            let (middle, fastest) = time(|| read(black_box(head)));
            println!(
                "{name:6} {:5} bytes  {reader:9} {middle:?} ({fastest:?})",
                head.len()
            );
        }
    }
    for size in [16, 1024, 16 * 1024] {
        let chunk = format!("{size:x}\r\n{}\r\n", "x".repeat(size));
        let body = chunk.repeat(64 * 1024 / chunk.len()) + "0\r\n\r\n";
        let (middle, fastest) = time(|| {
            let (mut chunks, mut input, mut text) = (Chunks::default(), body.as_bytes(), 0);
            while let Some(piece) = chunks.next(&mut input).unwrap() {
                text += black_box(piece).len();
            }
            text
        });
        println!(
            "chunks of {size:5}, {:5} bytes  {middle:?} ({fastest:?})",
            body.len()
        );
    }
}
