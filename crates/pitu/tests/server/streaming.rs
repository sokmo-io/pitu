//! Bodies pass through as they arrive, in both directions.

use std::io::{ErrorKind, Write};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::Duration;

use crate::support::{App, PATIENCE, Proxy, get, header, status};

const CHUNKED: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
    X-Accel-Buffering: no\r\nTransfer-Encoding: chunked\r\n\r\n";

#[test]
fn events_arrive_one_by_one() {
    // The application sends an event only after the client saw the last one.
    let (received, next) = channel::<()>();
    let next = Mutex::new(next);
    let app = App::start(move |wire, _| {
        wire.send(CHUNKED);
        for number in 0..5 {
            wire.send(format!("9\r\ndata: {number}\n\n\r\n"));
            next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("0\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/events"));
    let head = client.head().unwrap();
    assert_eq!(header(&head, "content-type"), Some("text/event-stream"));
    for number in 0..5 {
        let event = client.chunk().unwrap();
        assert_eq!(event, format!("data: {number}\n\n").as_bytes());
        received.send(()).unwrap();
    }
    assert_eq!(client.chunk().unwrap(), b"");
}

#[test]
fn an_upload_reaches_the_application_while_it_is_sent() {
    let (received, next) = channel::<Vec<u8>>();
    let received = Mutex::new(received);
    let app = App::start(move |wire, _| {
        for _ in 0..5 {
            let part = wire.exactly(4).unwrap();
            received.lock().unwrap().send(part).unwrap();
        }
        wire.send("HTTP/1.1 204 No Content\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 20\r\n\r\n");
    for part in ["aaaa", "bbbb", "cccc", "dddd", "eeee"] {
        client.send(part);
        assert_eq!(next.recv_timeout(PATIENCE).unwrap(), part.as_bytes());
    }
    assert_eq!(status(&client.head().unwrap()), 204);
}

#[test]
fn a_large_upload_and_download_arrive_unchanged() {
    // 251 is prime, so a lost or repeated block changes what follows.
    let body: Vec<u8> = (0..=250).cycle().take(64 << 20).collect();
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    let length = body.len();
    client.send(format!(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n"
    ));
    client.send(&body);
    let head = client.head().unwrap();
    assert!(client.body(&head).unwrap() == body);
    // The connection is ready for another request.
    assert_eq!(client.ask(get("/")).0, 200);
}

#[test]
fn a_slow_application_slows_the_upload_down() {
    let (finish, finished) = channel::<()>();
    let finished = Mutex::new(finished);
    let app = App::start(move |_, _| {
        let _ = finished.lock().unwrap().recv_timeout(PATIENCE);
        false
    });
    let proxy = Proxy::with_limits(app.port, "body_mib = 10240");
    let mut client = proxy.connect();
    let length = 1_u64 << 30;
    client.send(format!(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n"
    ));
    let pause = Some(Duration::from_secs(1));
    client.stream().set_write_timeout(pause).unwrap();
    // Socket buffers take some megabytes. Pitu must not take the rest.
    let block = vec![0; 1 << 20];
    let blocked = (0..512).find_map(|_| client.stream().write_all(&block).err());
    let blocked = blocked.expect("512 MB went into memory").kind();
    assert!(matches!(
        blocked,
        ErrorKind::WouldBlock | ErrorKind::TimedOut
    ));
    finish.send(()).unwrap();
}

#[test]
fn an_upload_waits_for_permission_when_the_client_asks() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\nExpect: 100-continue\r\n\r\n",
    );
    assert_eq!(status(&client.head().unwrap()), 100);
    assert_eq!(client.ask("abc"), (200, "abc".into()));
}

#[test]
fn head_requests_keep_the_length_and_have_no_body() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    for _ in 0..2 {
        client.send("HEAD / HTTP/1.1\r\nHost: example.com\r\n\r\n");
        let head = client.head().unwrap();
        assert_eq!(header(&head, "content-length"), Some("1000"));
    }
}
