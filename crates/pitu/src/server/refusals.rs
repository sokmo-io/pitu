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
        let (mut sender, connection) = http1::handshake(TokioIo::new(near)).await.unwrap();
        tokio::spawn(connection);
        match sender.send_request(request).await {
            Ok(mut response) => application::check_answer(&mut response).unwrap_err(),
            Err(error) => transfer::of_hyper(&error),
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
