//! The same conversation on either side of a reload or a refused answer.

use std::cell::Cell;
use std::convert::Infallible;
use std::future::ready;
use std::pin::pin;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body::Body;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::request::Limits;
use pitu_http::visitor::{Connection, Error, Next};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::drive;
use Engine::{Hyper, PituHttp};

const GET: &str = "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";
const NEXT: &str = "GET /next HTTP/1.1\r\nHost: example.com\r\n";
const ROOM: usize = 16 * 1024;

fn finish<F: Future>(work: F) -> F::Output {
    drive(pin!(work)).expect("both ends are here")
}

fn server(bytes: usize) -> http1::Builder {
    let mut server = http1::Builder::new();
    server
        .header_read_timeout(None)
        .auto_date_header(false)
        .max_header_size(bytes)
        .max_buf_size(bytes);
    server
}

#[derive(Clone, Copy)]
enum Engine {
    Hyper,
    PituHttp,
}

#[derive(Clone, Copy)]
enum At {
    Quiet,
    Rested,
    Answering,
}

fn answer(request: &Request<impl Sized>, size: usize) -> Response<Full<Bytes>> {
    match request.uri().path() {
        "/" => Response::new(Full::new(Bytes::from(vec![b'a'; size]))),
        "/next" => Response::new(Full::new(Bytes::from_static(b"next"))),
        path => panic!("unexpected request for {path}"),
    }
}

fn close(connection: Connection<DuplexStream>, visitor: &mut DuplexStream, heard: &mut String) {
    // The visitor must see EOF before it closes its own end.
    let mut closing = pin!(connection.close());
    assert!(drive(closing.as_mut()).is_none());
    finish(visitor.read_to_string(heard)).unwrap();
    finish(visitor.shutdown()).unwrap();
    finish(closing).unwrap();
}

async fn ours(connection: &mut Connection<DuplexStream>, live: &Cell<Limits>, size: usize) {
    loop {
        // Like Gateway::requests, look again after the wait for the first byte.
        connection.arrival().await.unwrap();
        connection.limit(live.get());
        let head = match connection.head().await {
            Ok(Some(head)) => head,
            Err(Error::Refused(_)) => break,
            other => panic!("{other:?}"),
        };
        let next = connection
            .answer(head, |request| ready(answer(&request, size)))
            .await
            .unwrap();
        if next != Next::Request {
            assert_eq!(next, Next::Close);
            break;
        }
    }
}

fn reload(at: At, engine: Engine) -> String {
    let live = Cell::new(Limits {
        head_bytes: 32 * 1024,
        ..Limits::default()
    });
    let (mut visitor, io) = duplex(ROOM);
    // Fill the pipe to stop the writer in the middle of the body.
    let size = if matches!(at, At::Answering) { ROOM } else { 2 };
    let first = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {size}\r\n\r\n{}",
        "a".repeat(size)
    );
    finish(visitor.write_all(GET.as_bytes())).unwrap();
    let mut heard = String::new();
    let mut change = || {
        let mut bytes = Vec::new();
        assert!(drive(pin!(visitor.read_to_end(&mut bytes))).is_none());
        heard = String::from_utf8(bytes).unwrap();
        match at {
            At::Quiet | At::Rested => assert_eq!(heard, first),
            At::Answering => {
                assert!(heard.contains("\r\n\r\na"));
                assert!(first.starts_with(&heard) && heard.len() < first.len());
            }
        }
        live.set(Limits {
            head_bytes: 8 * 1024,
            ..live.get()
        });
        let value = "x".repeat(9 * 1024);
        let next = format!("{NEXT}X-Test: {value}\r\nConnection: close\r\n\r\n");
        finish(visitor.write_all(next.as_bytes())).unwrap();
    };
    if matches!(engine, Hyper) {
        let service = service_fn(|request| ready(Ok::<_, Infallible>(answer(&request, size))));
        let open = |io| server(live.get().head_bytes).serve_connection(io, &service);
        let mut connection = open(TokioIo::new(io));
        assert!(drive(pin!(&mut connection)).is_none());
        if matches!(at, At::Rested) {
            // Gateway::hyper takes the socket back after a spell of silence.
            let parts = connection.into_parts();
            assert!(parts.read_buf.is_empty());
            change();
            connection = open(parts.io);
        } else {
            change();
        }
        if let Err(error) = finish(connection) {
            assert!(error.is_parse_too_large(), "{error}");
        }
        finish(visitor.read_to_string(&mut heard)).unwrap();
    } else {
        let mut connection = Connection::new(io, live.get());
        {
            let mut serving = pin!(ours(&mut connection, &live, size));
            assert!(drive(serving.as_mut()).is_none());
            change();
            finish(serving);
        }
        close(connection, &mut visitor, &mut heard);
    }
    heard.strip_prefix(&first).unwrap().to_owned()
}

const ACCEPTED: &str = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 4\r\n\r\nnext";
const TOO_LARGE: &str = "HTTP/1.1 431 Request Header Fields Too Large\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";

#[test]
fn only_hyper_keeps_the_old_limit_until_a_quiet_socket_is_taken_back() {
    assert_eq!(reload(At::Quiet, PituHttp), TOO_LARGE);
    assert_eq!(reload(At::Quiet, Hyper), ACCEPTED);
    assert_eq!(reload(At::Rested, PituHttp), TOO_LARGE);
    assert_eq!(reload(At::Rested, Hyper), TOO_LARGE);
}

#[test]
fn only_hyper_keeps_the_old_limit_for_the_request_behind_an_answer() {
    assert_eq!(reload(At::Answering, PituHttp), TOO_LARGE);
    assert_eq!(reload(At::Answering, Hyper), ACCEPTED);
}

#[test]
fn a_refused_answer_closes_both_connections_but_only_pitu_http_allows_a_502() {
    let invalid = |path: &str| {
        assert_eq!(path, "/", "no second request");
        // With no size hint, both writers have to read the invalid length.
        let body = Full::new(Bytes::from_static(b"private")).map_frame(std::convert::identity);
        assert_eq!(body.size_hint().exact(), None);
        Response::builder()
            .header("content-length", "wrong")
            .body(body)
            .unwrap()
    };
    for engine in [PituHttp, Hyper] {
        let (mut visitor, io) = duplex(ROOM);
        let requests = format!("{GET}{NEXT}\r\n");
        finish(visitor.write_all(requests.as_bytes())).unwrap();
        let mut heard = String::new();
        if matches!(engine, Hyper) {
            let service = service_fn(|request: Request<_>| {
                ready(Ok::<_, Infallible>(invalid(request.uri().path())))
            });
            let connection = server(ROOM).serve_connection(TokioIo::new(io), service);
            let error = finish(connection).unwrap_err();
            assert!(error.is_user(), "{error}");
            finish(visitor.read_to_string(&mut heard)).unwrap();
        } else {
            let mut connection = Connection::new(io, Limits::default());
            let first = finish(connection.head()).unwrap().unwrap();
            let result =
                finish(connection.answer(first, |request| ready(invalid(request.uri().path()))));
            assert!(matches!(result, Err(Error::Answer(_))), "{result:?}");
            // Gateway::requests supplies the 502 after the engine refuses the answer.
            finish(connection.refuse(StatusCode::BAD_GATEWAY)).unwrap();
            assert!(finish(connection.head()).unwrap().is_none());
            close(connection, &mut visitor, &mut heard);
        }
        match engine {
            Hyper => assert_eq!(heard, ""),
            PituHttp => assert_eq!(
                heard,
                "HTTP/1.1 502 Bad Gateway\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
            ),
        }
    }
}
