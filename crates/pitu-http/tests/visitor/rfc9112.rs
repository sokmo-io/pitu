//! HTTP/1.1 at the limits of a request, and what the visitor hears.

use bytes::Bytes;
use http::{Response, Version};
use http_body_util::{BodyExt, Empty};
use pitu_http::Refusal;
use pitu_http::request::{Framing, Limits};
use pitu_http::visitor::{Connection, Error, Next};

use crate::invariants::{End, read};

const START: &str = "GET / HTTP/1.1\r\nHost: example.com\r\n";

#[test]
fn a_length_can_use_the_rest_of_the_head_for_leading_zeroes() {
    let limits = Limits::default();
    let start = format!("{START}Content-Length: ");
    let end = "1\r\n\r\n";
    let room = limits.head_bytes - start.len() - end.len();
    for extra in [0, 1] {
        let zeroes = "0".repeat(room + extra);
        let (seen, stop) = read(
            &[start.as_bytes(), zeroes.as_bytes(), end.as_bytes(), b"x"],
            &limits,
        );
        if extra == 0 {
            assert_eq!(stop, End::Waits);
            assert_eq!(seen[0].head.framing, Framing::Length(1));
            assert_eq!(seen[0].body, b"x");
            assert_eq!(seen[0].end, Some(limits.head_bytes + 1));
        } else {
            assert_eq!(stop, End::Refused(Refusal::HeadTooLarge));
            assert!(seen.is_empty());
        }
    }
}

#[test]
fn the_name_of_a_field_has_its_own_limit() {
    // Give the name room to reach its limit before the whole head reaches its own.
    let limits = Limits {
        head_bytes: 128 * 1024,
        ..Limits::default()
    };
    for length in [65_535, 65_536] {
        let name = "a".repeat(length);
        let (seen, stop) = read(
            &[START.as_bytes(), name.as_bytes(), b": b\r\n\r\n"],
            &limits,
        );
        if length == 65_535 {
            assert_eq!(stop, End::Waits);
            assert_eq!(seen[0].head.request.headers()[&name], "b");
        } else {
            assert_eq!(stop, End::Refused(Refusal::HeaderLine));
        }
    }
}

#[test]
fn the_first_field_cannot_start_with_whitespace() {
    for space in [" ", "\t"] {
        let request = format!("GET / HTTP/1.1\r\n{space}X: a\r\nHost: example.com\r\n\r\n");
        let (seen, stop) = read(&[request.as_bytes()], &Limits::default());
        assert_eq!(stop, End::Refused(Refusal::HeaderLine));
        assert!(seen.is_empty());
    }
}

#[test]
fn field_values_are_bytes_even_across_reads() {
    let parts = [START.as_bytes(), b"X: \xc3", b"\xff\r", b"\n\r\n"];
    let (seen, stop) = read(&parts, &Limits::default());
    assert_eq!(stop, End::Waits);
    assert_eq!(seen[0].head.request.headers()["x"].as_bytes(), b"\xc3\xff");
}

#[test]
fn an_enclosed_message_is_content_for_the_application() {
    let body = b"GET / HTTP/1.1\r\nHost: example.com\r\nX: a\r\n b\r\n\r\n";
    let head = format!(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Type: message/http\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let (seen, stop) = read(&[head.as_bytes(), body], &Limits::default());
    assert_eq!(stop, End::Waits);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body, body);
    assert_eq!(seen[0].end, Some(head.len() + body.len()));
}

#[tokio::test]
async fn an_empty_reason_still_has_a_space_before_it() {
    let input = format!("{START}\r\n");
    let mut answer = Vec::new();
    let io = tokio::io::join(input.as_bytes(), &mut answer);
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let next = connection
        .answer(head, |_| async {
            Response::builder()
                .version(Version::HTTP_10)
                .status(299)
                .header("connection", "close")
                .body(Empty::<Bytes>::new())
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(next, Next::Close);
    connection.close().await.unwrap();
    assert_eq!(
        answer,
        b"HTTP/1.1 299 \r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
    );
}

#[tokio::test]
async fn a_short_upload_ends_the_exchange() {
    let input = format!("{START}Content-Length: 2\r\n\r\nx");
    let mut answer = Vec::new();
    let io = tokio::io::join(input.as_bytes(), &mut answer);
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let result = connection
        .answer(head, |request| async move {
            request.into_body().collect().await.unwrap();
            Response::new(Empty::<Bytes>::new())
        })
        .await;
    assert!(matches!(result, Err(Error::Left)), "{result:?}");
    assert_eq!(answer, b"");
}

#[test]
fn a_request_line_leaves_room_for_host_and_the_empty_line() {
    let limits = Limits::default();
    let rest = " HTTP/1.1\r\nHost: example.com\r\n\r\n";
    let room = limits.head_bytes - "GET /".len() - rest.len();
    for extra in [0, 1] {
        let path = "a".repeat(room + extra);
        let (seen, stop) = read(&[b"GET /", path.as_bytes(), rest.as_bytes()], &limits);
        if extra == 0 {
            assert_eq!(stop, End::Waits);
            assert_eq!(seen[0].head.request.uri().path().len(), room + 1);
        } else {
            // The line itself still fits. Only the final LF falls outside the head.
            assert_eq!(stop, End::Refused(Refusal::HeadTooLarge));
        }
    }
}

#[test]
fn field_lines_count_before_equal_lengths_are_combined() {
    for count in [100, 101] {
        let lengths = "Content-Length: 0\r\n".repeat(count - 1);
        let parts = [START.as_bytes(), lengths.as_bytes(), b"\r\n"];
        let (seen, stop) = read(&parts, &Limits::default());
        if count == 100 {
            assert_eq!(stop, End::Waits);
            assert_eq!(seen[0].head.request.headers().len(), 2);
            assert_eq!(seen[0].head.framing, Framing::Empty);
        } else {
            assert_eq!(stop, End::Refused(Refusal::TooManyHeaders));
        }
    }
}

#[test]
fn padding_counts_towards_the_size_of_the_last_chunk() {
    use pitu_http::chunked::MOST_SIZE;

    let start = format!("{START}Transfer-Encoding: chunked\r\n\r\n0");
    for spaces in [MOST_SIZE - 1, MOST_SIZE] {
        let padding = " ".repeat(spaces);
        let end = b";last\r\n\r\n";
        let parts = [start.as_bytes(), padding.as_bytes(), end];
        let (seen, stop) = read(&parts, &Limits::default());
        if spaces < MOST_SIZE {
            assert_eq!(stop, End::Waits);
            assert_eq!(seen[0].end, Some(start.len() + spaces + end.len()));
        } else {
            assert_eq!(stop, End::Refused(Refusal::ChunkLine));
        }
    }
}

#[tokio::test]
async fn trailers_stay_out_of_the_headers_and_the_upload() {
    let input = format!(
        "{START}X: first\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\nX: last\r\nY: extra\r\n\r\n{START}\r\n"
    );
    let io = tokio::io::join(input.as_bytes(), tokio::io::sink());
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let next = connection
        .answer(head, |request| async move {
            let (parts, body) = request.into_parts();
            let body = body.collect().await.unwrap();
            assert!(body.trailers().is_none());
            assert_eq!(body.to_bytes(), "x");
            assert_eq!(
                parts.headers.get_all("x").iter().collect::<Vec<_>>(),
                ["first"]
            );
            assert!(!parts.headers.contains_key("y"));
            Response::new(Empty::<Bytes>::new())
        })
        .await
        .unwrap();
    assert_eq!(next, Next::Request);
    let next = connection.head().await.unwrap().unwrap();
    assert_eq!(next.request.headers().len(), 1);
}

#[tokio::test]
async fn a_switch_overrides_close() {
    let input = format!("{START}Connection: close, Upgrade\r\nUpgrade: websocket\r\n\r\nearly");
    let mut answer = Vec::new();
    let io = tokio::io::join(input.as_bytes(), &mut answer);
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let next = connection
        .answer(head, |_| async {
            Response::builder()
                .status(101)
                .header("upgrade", "websocket")
                .body(Empty::<Bytes>::new())
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(next, Next::Tunnel);
    assert_eq!(connection.into_tunnel().1, "early");
    assert_eq!(
        answer,
        b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n"
    );
}

#[tokio::test]
async fn a_declined_switch_and_an_empty_chunked_answer_allow_another_request() {
    for (first, framing) in [
        (
            "Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
            "content-length: 0\r\n\r\n",
        ),
        (
            "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "transfer-encoding: chunked\r\n\r\n0\r\n\r\n",
        ),
    ] {
        let input = format!("{START}{first}{START}Content-Length: 4\r\n\r\nnext");
        let mut answer = Vec::new();
        let io = tokio::io::join(input.as_bytes(), &mut answer);
        let mut connection = Connection::new(io, Limits::default());
        for _ in 0..2 {
            let head = connection.head().await.unwrap().unwrap();
            let next = connection
                .answer(
                    head,
                    |request| async move { Response::new(request.into_body()) },
                )
                .await
                .unwrap();
            assert_eq!(next, Next::Request);
        }
        let expected =
            format!("HTTP/1.1 200 OK\r\n{framing}HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\nnext");
        assert_eq!(answer, expected.as_bytes());
    }
}

#[tokio::test]
async fn a_failed_write_tells_the_application_the_visitor_left() {
    let input = format!("{START}Content-Length: 2\r\n\r\nx");
    let (writer, visitor) = tokio::io::duplex(1024);
    drop(visitor);
    let io = tokio::io::join(input.as_bytes(), writer);
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let mut kept = None;
    let result = connection
        .answer(head, |request| async {
            let mut upload = request.into_body();
            let first = upload.frame().await.unwrap().unwrap();
            assert_eq!(first.into_data().unwrap(), "x");
            kept = Some(upload);
            Response::new(Empty::<Bytes>::new())
        })
        .await;
    assert!(matches!(result, Err(Error::Io(_))), "{result:?}");
    assert!(matches!(
        kept.unwrap().frame().await,
        Some(Err(Error::Left))
    ));
}

#[tokio::test]
async fn a_head_in_two_parts_one_byte_over_the_limit_gets_431() {
    use tokio::io::AsyncReadExt;

    let end = b"\r\n";
    let limits = Limits {
        head_bytes: START.len() + end.len() - 1,
        ..Limits::default()
    };
    let mut answer = Vec::new();
    let io = tokio::io::join(START.as_bytes().chain(&end[..]), &mut answer);
    let mut connection = Connection::new(io, limits);
    assert!(matches!(
        connection.head().await,
        Err(Error::Refused(Refusal::HeadTooLarge))
    ));
    assert!(answer.starts_with(b"HTTP/1.1 431 "));
}
