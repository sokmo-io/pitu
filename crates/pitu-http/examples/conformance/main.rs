//! Loopback server for the public HTTP suites. HTTP/2 starts with the client preface.

mod driver;
#[cfg(test)]
mod tests;

use std::io;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use pitu_http::visitor::{Connection, Next, Upload};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::task::{JoinSet, LocalSet};
use tokio::time::{sleep, timeout};

enum Protocol {
    Http1,
    Http2,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let protocol = match std::env::args().nth(1).as_deref() {
        Some("http1") => Protocol::Http1,
        Some("http2") => Protocol::Http2,
        _ => return Err(io::Error::other("choose http1 or http2")),
    };
    LocalSet::new().run_until(listen(protocol)).await
}

async fn listen(protocol: Protocol) -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    eprintln!("Listening on http://{}, ready", listener.local_addr()?);
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        if connections.len() >= 64 {
            connections.join_next().await;
        }
        let (socket, _) = listener.accept().await?;
        let limit = Duration::from_secs(30);
        match protocol {
            Protocol::Http1 => connections.spawn_local(timeout(limit, http1(socket))),
            Protocol::Http2 => connections.spawn_local(timeout(limit, http2(socket))),
        };
    }
}

async fn http1(io: impl AsyncRead + AsyncWrite + Unpin) {
    let mut connection = Connection::new(io, pitu_http::request::Limits::default());
    while let Ok(Some(head)) = connection.head().await {
        if !matches!(connection.answer(head, answer).await, Ok(Next::Request)) {
            break;
        }
    }
    let _ = connection.close().await;
}

async fn http2(io: impl AsyncRead + AsyncWrite + Unpin) {
    let _ = driver::serve(io, answer).await;
}

fn error(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::default();
    *response.status_mut() = status;
    response
}

async fn answer(request: Request<Upload>) -> Response<Full<Bytes>> {
    let (head, upload) = request.into_parts();
    let body = match Limited::new(upload, 64 << 20).collect().await {
        Ok(body) => body,
        Err(e) if e.is::<LengthLimitError>() => return error(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => return error(StatusCode::BAD_REQUEST),
    };
    if head.version == http::Version::HTTP_2 {
        // As in tests/http2/clients.rs, keep the stream open for the next frame.
        sleep(Duration::from_millis(100)).await;
    }
    match head.method {
        Method::GET
        | Method::POST
        | Method::HEAD
        | Method::PUT
        | Method::DELETE
        | Method::PATCH
        | Method::OPTIONS => {}
        _ => return error(StatusCode::NOT_IMPLEMENTED),
    }
    let content = match head.uri.path() {
        "/echo" => echo(&head.headers),
        "/cookie" => cookies(&head.headers),
        _ if head.method == Method::POST => body.to_bytes(),
        // Long enough for the small windows that h2spec sets.
        _ => Bytes::from_static(&[b'x'; 1024]),
    };
    let mut response = Response::new(Full::new(content));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    if head.method == Method::OPTIONS {
        headers.insert(
            header::ALLOW,
            HeaderValue::from_static("GET, HEAD, POST, OPTIONS"),
        );
    }
    response
}

fn echo(headers: &HeaderMap) -> Bytes {
    let mut text = Vec::new();
    for (name, value) in headers {
        text.extend_from_slice(name.as_str().as_bytes());
        text.extend_from_slice(b": ");
        text.extend_from_slice(value.as_bytes());
        text.push(b'\n');
    }
    text.into()
}

fn cookies(headers: &HeaderMap) -> Bytes {
    let mut text = Vec::new();
    for value in headers.get_all(header::COOKIE) {
        for pair in value.as_bytes().split(|&b| b == b';') {
            if pair.contains(&b'=') {
                text.extend_from_slice(pair.trim_ascii());
                text.push(b'\n');
            }
        }
    }
    text.into()
}
