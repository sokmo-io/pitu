//! Clients that leave and applications that break.

use std::net::{Ipv4Addr, TcpListener};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::thread::sleep;
use std::time::Duration;

use crate::support::{App, PATIENCE, Proxy, Wire, get, header, status};

/// An application that reports when Pitu closes the connection to it.
fn watched(
    before: impl Fn(&mut Wire, &str) + Send + Sync + 'static,
) -> (App, Receiver<&'static str>) {
    let (events, seen) = channel();
    let events = Mutex::new(events);
    let app = App::start(move |wire, head| {
        before(wire, head);
        events.lock().unwrap().send("started").unwrap();
        wire.assert_closed();
        events.lock().unwrap().send("closed").unwrap();
        false
    });
    (app, seen)
}

fn assert_released(seen: &Receiver<&'static str>, client: Wire) {
    assert_eq!(seen.recv_timeout(PATIENCE), Ok("started"));
    drop(client);
    assert_eq!(seen.recv_timeout(PATIENCE), Ok("closed"));
}

#[test]
fn a_client_that_leaves_releases_the_application() {
    // While it waits for an answer.
    let (app, seen) = watched(|_, _| {});
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/"));
    assert_released(&seen, client);

    // In the middle of a response that has no end.
    let (app, seen) = watched(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n");
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/"));
    client.head().unwrap();
    assert_eq!(client.chunk().unwrap(), b"abc");
    assert_released(&seen, client);
}

#[test]
fn an_interrupted_upload_never_looks_complete() {
    for (header, part) in [
        ("Content-Length: 10", "abc"),
        ("Transfer-Encoding: chunked", "3\r\nabc\r\n"),
    ] {
        let (results, result) = channel();
        let results = Mutex::new(results);
        let app = App::start(move |wire, head| {
            let body = wire.body(head).map_err(|error| error.kind());
            results.lock().unwrap().send(body).unwrap();
            false
        });
        let proxy = Proxy::start(app.port);
        let mut client = proxy.connect();
        client.send(format!(
            "POST / HTTP/1.1\r\nHost: example.com\r\n{header}\r\n\r\n{part}"
        ));
        app.wait_for_request();
        drop(client);
        assert!(result.recv_timeout(PATIENCE).unwrap().is_err(), "{header}");
    }
}

#[test]
fn an_application_that_is_down_gives_502_and_can_come_back() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let proxy = Proxy::start(port);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")), (502, "502 Bad Gateway\n".into()));

    // The same client connection works again once the application does.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    let app = std::thread::spawn(move || {
        let mut app = Wire::accept(&listener);
        app.head().unwrap();
        app.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        app.head()
    });
    assert_eq!(client.ask(get("/")).0, 200);
    drop(client);
    proxy.stop().join().unwrap();
    app.join().unwrap();
}

#[test]
fn a_broken_answer_gives_502_and_the_request_is_not_repeated() {
    for answer in [
        "",
        "HTTP/1.1 200",
        "nonsense\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\r\n",
    ] {
        let app = App::start(move |wire, head| {
            wire.body(head).unwrap();
            wire.send(answer);
            false
        });
        let proxy = Proxy::start(app.port);
        let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc";
        let mut client = proxy.connect();
        assert_eq!(client.ask(post).0, 502, "{answer:?}");
        assert_eq!(app.requests(), ["POST /"], "{answer:?}");
    }
}

#[test]
fn a_response_cut_short_never_looks_complete() {
    for (header, part) in [
        ("Content-Length: 10", "abc"),
        ("Transfer-Encoding: chunked", "3\r\nabc\r\n"),
    ] {
        let app = App::start(move |wire, _| {
            wire.send(format!("HTTP/1.1 200 OK\r\n{header}\r\n\r\n{part}"));
            false
        });
        let proxy = Proxy::start(app.port);
        let mut client = proxy.connect();
        client.send(get("/"));
        let head = client.head().unwrap();
        assert_eq!(status(&head), 200);
        assert!(client.body(&head).is_err(), "{header}");
        client.assert_closed();
    }
}

#[test]
fn an_early_answer_reaches_a_client_that_is_still_sending() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 413 Content Too Large\r\nContent-Length: 0\r\n\r\n");
        let _ = wire.exactly(20);
        false
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    let head = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 20\r\n\r\nabc";
    assert_eq!(client.ask(head).0, 413);
}

#[test]
fn a_connection_the_application_closed_is_not_used_again() {
    let app = App::start(|wire, head| {
        let body = wire.body(head).unwrap().len();
        // Promises to stay open and then closes, as a restarting app does.
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{body}"
        ));
        false
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc";
    for round in 1..=5 {
        assert_eq!(client.ask(post), (200, "3".into()));
        assert_eq!(app.requests().len(), round);
        // Time for the news to arrive. A request sent before that gets a 502,
        // because repeating a write is not safe.
        sleep(Duration::from_millis(100));
    }
}

#[test]
fn connection_headers_from_the_application_stay_there() {
    let app = App::start(|wire, _| {
        wire.send(
            "HTTP/1.1 200 OK\r\nConnection: close, x-internal\r\nX-Internal: 1\r\n\
             Keep-Alive: timeout=5\r\nX-Kept: yes\r\nContent-Length: 0\r\n\r\n",
        );
        false
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    // The application closes its connection, and the client keeps its own.
    for _ in 0..2 {
        client.send(get("/"));
        let head = client.head().unwrap();
        for (name, value) in [
            ("connection", None),
            ("keep-alive", None),
            ("x-internal", None),
            ("x-kept", Some("yes")),
        ] {
            assert_eq!(header(&head, name), value, "{name}");
        }
    }
}
