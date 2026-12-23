//! What a visitor over HTTP/1.1 gets, whichever engine reads the request.

use std::fs;
use std::io::Write;
use std::net::Shutdown;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, file, free_port, get, header, is_own_visitor, site,
    status, write_config,
};

const SECOND: Duration = Duration::from_secs(1);
/// One that has two readings, so only the engine of hyper lets it pass.
const UNCLEAR: &str = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\
    Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n";

#[test]
fn every_answer_has_one_date() {
    const OLD: &str = "Tue, 01 Dec 2026 10:00:00 GMT";
    let app = App::start(|wire, head| {
        let date = if head.starts_with("GET /own") {
            format!("Date: {OLD}\r\n")
        } else {
            String::new()
        };
        wire.send(format!(
            "HTTP/1.1 200 OK\r\n{date}Content-Length: 0\r\n\r\n"
        ));
        true
    });
    let certificates = Certificates::new("date");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    wire.send(get("/own"));
    let head = wire.head().unwrap();
    assert_eq!(header(&head, "date"), Some(OLD));
    for (request, expected) in [
        (get("/"), 200),
        // From Pitu, and from the engine itself, which ends the connection.
        ("GET / HTTP/1.1\r\nHost: other\r\n\r\n".into(), 421),
        ("GET / HTTP/1.1\r\nHost : a\r\n\r\n".into(), 400),
    ] {
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        wire.send(request);
        let head = wire.head().unwrap();
        assert_eq!(status(&head), expected);
        let date = header(&head, "date").unwrap();
        assert!(date.len() == 29 && date.ends_with(" GMT"), "{head}");
        assert_ne!(date, OLD);
    }
}

#[test]
fn a_reload_changes_the_engine_for_new_connections() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let path = file("engine.toml");
    let mut open = proxy.connect();
    assert_eq!(open.ask(get("/")).0, 200);
    let accepts = |wire: &mut Wire| wire.ask(UNCLEAR).0 == 200;
    for engine in ["pitu-http", "hyper", "pitu-http"] {
        let server = format!("[server]\nvisitor_engine = '{engine}'\n");
        fs::write(&path, server + &site(app.port, "")).unwrap();
        proxy.live.reload(&path).unwrap();
        assert_eq!(accepts(&mut proxy.connect()), engine == "hyper");
        assert_eq!(open.ask(get("/")).0, 200);
    }
    // It kept the engine that it started with.
    assert_eq!(accepts(&mut open), !is_own_visitor());
}

#[test]
fn an_old_client_keeps_its_connection_only_if_it_asks() {
    let app = App::start(|wire, head| {
        wire.send(if head.starts_with("GET /length") {
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi"
        } else {
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n"
        });
        true
    });
    let proxy = Proxy::start(app.port);
    let old = |path: &str, headers: &str| {
        format!("GET {path} HTTP/1.0\r\nHost: example.com\r\n{headers}\r\n")
    };
    let mut client = proxy.connect();
    for _ in 0..2 {
        client.send(old("/length", "Connection: keep-alive\r\n"));
        let head = client.head().unwrap();
        assert_eq!(header(&head, "connection"), Some("keep-alive"));
        assert_eq!(client.body(&head).unwrap(), b"hi");
    }
    assert_eq!(client.ask(old("/length", "")).1, "hi");
    client.assert_closed();
    // It does not know chunks, so the end of the connection is the end of the body.
    let mut client = proxy.connect();
    client.send(old("/chunks", "Connection: keep-alive\r\n"));
    let head = client.head().unwrap();
    assert_eq!(header(&head, "transfer-encoding"), None);
    assert_eq!(header(&head, "content-length"), None);
    assert_eq!(client.exactly(2).unwrap(), b"hi");
    client.assert_closed();
}

#[test]
fn a_visitor_who_reads_slowly_does_not_hold_the_application() {
    // More than fits into the sockets, in one piece at the end.
    const SIZE: usize = 24 << 20;
    let app = App::beside_bystanders(|wire, _| {
        wire.send(format!("HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\n\r\n"));
        wire.send(vec![b'a'; SIZE]);
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/"));
    let head = client.head().unwrap();
    assert_eq!(status(&head), 200);
    // Until only the last part is left, which stays with Pitu and the sockets. How much room those
    // have is up to the system, so the steps are small at the end.
    let mut read = 0;
    while proxy.load.requests.count() > 0 {
        let left = SIZE - read;
        assert!(left > 64 << 10, "the application waits for the visitor");
        let step = if left > 1 << 20 { 1 << 20 } else { 32 << 10 };
        client.exactly(step).unwrap();
        read += step;
        sleep(Duration::from_millis(20));
    }
    assert_eq!(client.exactly(SIZE - read).unwrap().len(), SIZE - read);
    assert_eq!(client.ask("GET /bystander HTTP/1.1\r\nHost: example.com\r\n\r\n").0, 200);
    assert_eq!(app.connections(), 1);
}

#[test]
fn a_visitor_who_waits_to_send_and_leaves_gives_its_place_back() {
    // Nothing listens, so nobody asks for the body.
    let proxy = Proxy::with_limits(free_port(), "restart_wait_seconds = 4");
    let mut client = proxy.connect();
    let start = Instant::now();
    client.send(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 9\r\n\
         Expect: 100-continue\r\n\r\n",
    );
    eventually("it waits", || proxy.load.waiting.count() == 1);
    drop(client);
    proxy.assert_settles(0);
    assert_eq!(start.elapsed() < SECOND * 3, is_own_visitor());
}

#[test]
fn a_new_limit_counts_for_the_next_head_of_a_quiet_connection() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")).0, 200);
    // Longer than hyper needs to give its buffers back.
    sleep(SECOND);
    let path = file("next-head.toml");
    let next = format!("[server]\nheader_kib = 8\n{}", site(app.port, ""));
    write_config(&path, &next);
    proxy.live.reload(&path).unwrap();
    let long = "a".repeat(9 << 10);
    let head = format!("GET / HTTP/1.1\r\nHost: example.com\r\nX-Long: {long}\r\n\r\n");
    assert_eq!(client.ask(head).0, 431);
}

#[test]
fn a_stop_ends_a_connection_after_its_answer_and_says_so() {
    let app = App::start(|wire, _| {
        sleep(SECOND / 2);
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    // The second request does not get an answer any more.
    client.send(get("/1") + &get("/2"));
    app.wait_for_request();
    let stopping = proxy.stop();
    let head = client.head().unwrap();
    assert_eq!(header(&head, "connection"), Some("close"));
    client.assert_closed();
    drop(client);
    assert_eq!(stopping.join().unwrap(), 0);
    assert_eq!(app.requests(), ["GET /1"]);
}

#[test]
fn a_stop_does_not_wait_for_a_visitor_who_sent_everything() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client
        .stream()
        .write_all(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2\r\n\r\nhi")
        .unwrap();
    assert_eq!(client.response(), Some((200, "hi".into())));
    let start = Instant::now();
    assert_eq!(proxy.stop().join().unwrap(), 0);
    assert!(start.elapsed() < SECOND * 2, "{:?}", start.elapsed());
    client.assert_closed();
}

#[test]
fn a_body_that_ends_too_early_is_not_taken_for_a_whole_one() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 9\r\n\r\nbody");
    // The visitor still listens.
    client.stream().shutdown(Shutdown::Write).unwrap();
    let status = client.response().map(|(status, _)| status);
    assert_eq!(status, (!is_own_visitor()).then_some(400));
    client.assert_closed();
    proxy.assert_settles(0);
}
