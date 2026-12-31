use h2::client;
use http::Request;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

use super::*;

async fn exchange(request: &[u8]) -> Vec<u8> {
    let (mut client, server) = duplex(8192);
    let visitor = async {
        client.write_all(request).await.unwrap();
        client.shutdown().await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        response
    };
    let ((), response) = tokio::join!(http1(server), visitor);
    response
}

#[tokio::test(start_paused = true)]
async fn probe_replies() {
    let cases: &[(&str, &[u8])] = &[
        (
            "GET /echo?q HTTP/1.1\r\nHost: example.com\r\nX: a\r\nX: b\r\n\r\n",
            b"host: example.com\nx: a\nx: b\n",
        ),
        (
            "GET /cookie HTTP/1.1\r\nHost: example.com\r\nCookie: a=; b=x=y\r\nCookie: c=3\r\n\r\n",
            b"a=\nb=x=y\nc=3\n",
        ),
        (
            "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
            b"abc",
        ),
        ("HEAD / HTTP/1.1\r\nHost: example.com\r\n\r\n", b""),
        (
            "OPTIONS * HTTP/1.1\r\nHost: example.com\r\n\r\n",
            &[b'x'; 1024],
        ),
    ];
    for (request, body) in cases {
        let response = exchange(request.as_bytes()).await;
        let (head, actual) = std::str::from_utf8(&response)
            .unwrap()
            .split_once("\r\n\r\n")
            .unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        if request.starts_with("OPTIONS") {
            assert!(head.contains("allow: GET, HEAD, POST, OPTIONS"));
        }
        assert_eq!(actual.as_bytes(), *body);
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_ends_the_connection() {
    for headers in [
        "Content-Length: 18446744073709551616\r\n\r\n",
        "Content-Length: 1\r\nContent-Length: 2\r\n\r\nab",
        "Transfer-Encoding: chunked\r\n\r\nz\r\n",
    ] {
        let request = format!(
            "POST / HTTP/1.1\r\nHost: example.com\r\n{headers}GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"
        );
        let response = exchange(request.as_bytes()).await;
        assert!(response.starts_with(b"HTTP/1.1 400"));
        assert_eq!(response.windows(5).filter(|w| *w == b"HTTP/").count(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn prior_knowledge() {
    let (client, server) = duplex(8192);
    let visitor = async {
        let (mut sender, connection) = client::handshake(client).await.unwrap();
        let request = Request::get("http://example.com/").body(()).unwrap();
        let (answer, _) = sender.send_request(request, true).unwrap();
        drop(sender);
        let read = async {
            let mut body = answer.await.unwrap().into_body();
            assert_eq!(body.data().await.unwrap().unwrap().len(), 1024);
        };
        let (result, ()) = tokio::join!(connection, read);
        result.unwrap();
    };
    tokio::join!(http2(server), visitor);
}
