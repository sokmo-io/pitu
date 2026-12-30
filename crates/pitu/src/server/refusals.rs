//! Application replies over an in-memory connection, including the log that reaches the operator.

use std::sync::mpsc::channel;

use http::{Request, StatusCode};
use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Failure, Log, Owner, Reason, application, exchange, transfer};
use crate::failures::Writer;

const HEAD: &str = "the application on port 8001 sent too many headers, or too large ones";

async fn refused(answer: &str, own: bool) -> Reason {
    let (near, mut far) = tokio::io::duplex(8192);
    let request = Request::get("/private")
        .header("host", "example.com")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let reply = async {
        let mut buf = [0; 1024];
        assert_ne!(far.read(&mut buf).await.unwrap(), 0);
        let _ = far.write_all(answer.as_bytes()).await;
        drop(far);
    };
    let ask = async {
        if own {
            let connection = pitu_http::Connection::new(near);
            let mut exchange = connection
                .send(request, pitu_http::Settings::default())
                .unwrap();
            return exchange::http_failure(&exchange.head().await.unwrap_err());
        }
        let current = super::reported::Current::default();
        let socket = super::reported::Reported::new(near, current.clone());
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await.unwrap();
        tokio::spawn(connection);
        match sender.send_request(request).await {
            Ok(mut response) => application::check_answer(&mut response).unwrap_err(),
            Err(error) => transfer::of_hyper(&error, current.began()),
        }
    };
    tokio::join!(ask, reply).0
}

#[tokio::test]
async fn a_refused_answer_has_one_fixed_reason() {
    let owner = Owner {
        site: "shop".into(),
        port: 8001,
    };
    let large = format!("HTTP/1.1 200 OK\r\nX-Test: {}\r\n\r\n", "x".repeat(500_000));
    let many = format!(
        "HTTP/1.1 200 OK\r\n{}\r\n",
        "X-Test: private\r\n".repeat(101)
    );
    for own in [true, false] {
        for (answer, expected) in [
            (&large[..], HEAD),
            (&many, HEAD),
            (
                "private\r\n\r\n",
                "the application on port 8001 did not send a valid HTTP answer",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
                "the application on port 8001 sent an invalid or conflicting Content-Length",
            ),
            (
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\r\n",
                "the application on port 8001 tried to switch protocols without agreement",
            ),
            (
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nContent-Length: x\r\n\r\n",
                "the application on port 8001 sent an invalid or conflicting Content-Length",
            ),
        ] {
            let reason = refused(answer, own).await;
            assert_eq!(
                Failure::Application(reason).response().status(),
                StatusCode::BAD_GATEWAY
            );
            let (send, receive) = channel();
            let writer = Writer::start(move |line| send.send(line.to_owned()).unwrap()).unwrap();
            Log::new(Some(writer.failures())).failed(&owner, reason);
            writer.finish().await;
            let lines: Vec<_> = receive.try_iter().collect();
            let expected = format!("Site shop: {expected} (502)");
            assert_eq!(lines.len(), 1, "own={own}, {expected}: {lines:?}");
            assert_eq!(lines[0].split_once(' ').unwrap().1, expected, "own={own}");
        }
    }
}

#[tokio::test]
async fn a_head_that_began_is_distinct_from_no_answer() {
    for own in [true, false] {
        let closed = refused("", own).await;
        let partial = refused("HTTP/1.1 200 OK\r\nX-Test: private", own).await;
        assert_ne!(partial, closed, "own={own}");
        assert_eq!(partial.status(), Some(StatusCode::BAD_GATEWAY));
    }
}

#[test]
fn failure_reasons_for_fastcgi_heads() {
    use pitu_http::{Error, Refusal};
    let why = exchange::why;
    assert_eq!(why(&Error::Cut), why(&Error::Refused(Refusal::HeadEnd)));
    assert_ne!(why(&Error::Cut), why(&Error::Closed));
}

#[test]
fn failure_reasons_for_fastcgi_refusals() {
    use pitu_http::{Error, Refusal};
    let why = exchange::why;
    for refusal in [
        Refusal::HeadTooLarge,
        Refusal::TooManyHeaders,
        Refusal::Length,
    ] {
        let error = Error::Refused(refusal);
        assert_eq!(why(&error), exchange::http_failure(&error));
    }
    assert_eq!(why(&Error::Refused(Refusal::Record)), Reason::InvalidAnswer);
}

#[test]
fn failure_reasons_for_denied_connections() {
    use std::io::ErrorKind;
    assert_eq!(
        Reason::of_dial(&ErrorKind::PermissionDenied.into()),
        Reason::SocketRefused
    );
}

struct Reset;

impl tokio::io::AsyncRead for Reset {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into()))
    }
}

#[tokio::test]
async fn a_reset_during_the_http_head_keeps_the_step() {
    let (near, mut far) = tokio::io::duplex(1024);
    let (read, write) = tokio::io::split(near);
    let socket = tokio::io::join(read.chain(Reset), write);
    let request = Request::get("/")
        .header("host", "example.com")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let mut exchange = pitu_http::Connection::new(socket)
        .send(request, pitu_http::Settings::default())
        .unwrap();
    let app = async move {
        far.read_exact(&mut [0; 1]).await.unwrap();
        far.write_all(b"HTTP/1.1 200 OK\r\nX: private")
            .await
            .unwrap();
    };
    let (head, ()) = tokio::join!(exchange.head(), app);
    assert_eq!(
        exchange::http_failure(&head.unwrap_err()),
        refused("HTTP/1.1 200", true).await
    );
}

#[tokio::test]
async fn a_reset_during_the_php_head_keeps_the_step() {
    use pitu_http::fastcgi::{Exchange, Params};

    let bytes = &b"\x01\x06\0\x01\0\x08\0\0X: value"[..];
    let socket = tokio::io::join(bytes.chain(Reset), tokio::io::sink());
    let mut exchange = Exchange::new(
        socket,
        Params::new(),
        false,
        Bytes::new(),
        None::<Empty<Bytes>>,
        0,
        pitu_http::Settings::default(),
    )
    .unwrap();
    assert_eq!(
        exchange::why(&exchange.head().await.unwrap_err()),
        exchange::why(&pitu_http::Error::Cut)
    );
}

#[test]
fn failure_reasons_distinguish_a_connection_lost_before_sending() {
    use pitu_http::Error;
    for reason in [exchange::why, exchange::http_failure] {
        assert_ne!(reason(&Error::Unsent), reason(&Error::Closed));
        assert_eq!(
            reason(&Error::Unsent).status(),
            Some(StatusCode::BAD_GATEWAY)
        );
    }
}
