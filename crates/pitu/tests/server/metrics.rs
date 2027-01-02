//! Handoff on all four pairs of engines.
use std::sync::Mutex;
use std::sync::mpsc::channel;

use http::StatusCode;
use pitu::metrics::{End, SiteMetrics};

use crate::frames::{CANCEL, DATA, END, Http2, RESET, fields};
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, eventually, file, free_port, get, header, measure, site, status,
    write_config,
};

const HOST: &str = "example.com";

fn counts(proxy: &Proxy, requests: u64) -> SiteMetrics {
    let row = proxy.live.metrics(HOST).unwrap();
    let codes = [
        101, 200, 201, 204, 206, 301, 302, 304, 308, 400, 403, 404, 429, 500, 502, 503, 504, 100,
        202, 300, 401, 501,
    ];
    let statuses = codes.map(|code| row.responses(Some(StatusCode::from_u16(code).unwrap())));
    let ends = [
        End::Complete,
        End::Application,
        End::Limit,
        End::Left,
        End::Unknown,
    ];
    assert_eq!(row.requests(), requests);
    assert_eq!(row.responses(None) + statuses.iter().sum::<u64>(), requests);
    assert_eq!(
        ends.map(|end| row.answers(end)).iter().sum::<u64>(),
        requests
    );
    row
}

#[test]
fn only_body_bytes_after_compression() {
    let (release, wait) = channel();
    let wait = Mutex::new(wait);
    let app = App::start(move |wire, head| {
        let path = head.split_whitespace().nth(1).unwrap();
        let (status, body) = match path {
            "/empty" => ("200 OK", String::new()),
            "/204" => ("204 No Content", String::new()),
            "/304" => ("304 Not Modified", String::new()),
            "/gzip" => ("200 OK", "x".repeat(8192)),
            _ => ("200 OK", "part".into()),
        };
        let length = match path {
            "/204" => String::new(),
            "/head" | "/304" | "/broken" => "Content-Length: 99\r\n".into(),
            _ => format!("Content-Length: {}\r\n", body.len()),
        };
        wire.send(format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\n{length}\r\n"
        ));
        if path != "/head" {
            wire.send(body);
        }
        if path == "/broken" {
            wait.lock().unwrap().recv_timeout(PATIENCE).unwrap();
            return false;
        }
        true
    });
    measure();
    let proxy = Proxy::start(app.port);
    let mut sent = 0;
    for (count, path, code) in [
        (1, "empty", 200),
        (2, "plain", 200),
        (3, "head", 200),
        (4, "204", 204),
        (5, "304", 304),
        (6, "gzip", 200),
        (7, "broken", 200),
    ] {
        let mut visitor = proxy.connect();
        let method = if path == "head" { "HEAD" } else { "GET" };
        let accept = if path == "gzip" {
            "Accept-Encoding: gzip\r\n"
        } else {
            ""
        };
        visitor.send(format!(
            "{method} /{path} HTTP/1.1\r\nHost: example.com\r\n{accept}\r\n"
        ));
        let head = visitor.head().unwrap();
        assert_eq!(status(&head), code);
        match path {
            "head" | "204" | "304" => {}
            "broken" => {
                assert_eq!(visitor.exactly(4).unwrap(), b"part");
                release.send(()).unwrap();
                visitor.assert_closed();
                sent += 4;
            }
            _ => {
                let bytes = visitor.body(&head).unwrap();
                if path == "gzip" {
                    assert_eq!(header(&head, "content-encoding"), Some("gzip"));
                    assert!(!bytes.is_empty() && bytes.len() < 8192);
                }
                sent += bytes.len() as u64;
            }
        }
        drop(visitor);
        proxy.assert_settles(7);
        let row = counts(&proxy, count);
        let broken = u64::from(path == "broken");
        assert_eq!(row.answers(End::Complete), count - broken);
        assert_eq!(row.answers(End::Application), broken);
        assert_eq!(row.response_body_bytes(), sent);
        assert!(row.responses(Some(StatusCode::from_u16(code).unwrap())) > 0);
    }
}

#[test]
fn a_retry_stays_one_request() {
    let port = free_port();
    measure();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds=60");
    let mut visitor = proxy.connect();
    visitor.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\n\r\nonce");
    eventually("the first attempt failed", || {
        proxy.load.waiting.count() == 1
    });
    counts(&proxy, 0);
    let app = App::echo_on(port, "");
    assert_eq!(visitor.response(), Some((200, "once".into())));
    drop(visitor);
    proxy.assert_settles(1);
    assert_eq!(app.requests(), ["POST /"]);
    let row = counts(&proxy, 1);
    assert_eq!(row.answers(End::Complete), 1);
    assert_eq!(row.received_bytes(), 4);
    assert_eq!(row.response_body_bytes(), 4);
}

#[test]
fn no_series_before_lookup_then_redirect_maintenance_and_rate_refusal() {
    measure();
    let config =
        site(8001, "") + "rate={requests=1,per_seconds=3600,burst=0}\n[sites.maintenance]\n";
    let proxy = Proxy::serve(&config, PATIENCE);
    for (count, host, status) in [
        (0, "other.example.com", 421),
        (1, "www.example.com", 308),
        (2, HOST, 503),
        (3, HOST, 429),
    ] {
        let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(proxy.connect().ask(request).0, status);
        proxy.assert_settles(0);
        let row = counts(&proxy, count);
        assert_eq!(row.answers(End::Complete), count);
        assert_eq!(
            row.responses(Some(StatusCode::from_u16(status).unwrap())),
            u64::from(count != 0)
        );
        assert!(proxy.live.metrics("other.example.com").is_none());
    }
}

#[test]
fn a_reset_on_one_stream_leaves_the_other_alone() {
    let (release, wait) = channel();
    let wait = Mutex::new(wait);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /open ") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\npart");
            wait.lock().unwrap().recv_timeout(PATIENCE).unwrap();
            return false;
        }
        assert_eq!(wire.body(head).unwrap(), b"post");
        wire.send("HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let certs = Certificates::new("metrics");
    let client = certs.issue(HOST, &[HOST]);
    measure();
    let proxy = Proxy::secured(&site(app.port, ""), certs.path(), PATIENCE);
    let mut visitor = Http2::open(&client, &proxy);
    let open = visitor.get(&fields("GET", "/open"));
    assert_eq!(visitor.first_status(open), Some(200));
    while visitor.answers[&open].body.len() < 4 {
        visitor.frame().unwrap();
    }
    let post = visitor.start(&fields("POST", "/fast"));
    visitor.send(DATA, END, post, "post");
    assert_eq!(visitor.answer(post).body, b"ok");
    let row = counts(&proxy, 1);
    assert_eq!(row.responses(Some(StatusCode::CREATED)), 1);
    assert_eq!(row.received_bytes(), 4);
    visitor.send(RESET, 0, open, CANCEL.to_be_bytes());
    eventually("stream released", || proxy.load.requests.count() == 0);
    release.send(()).unwrap();
    drop(visitor);
    proxy.assert_settles(2);
    let row = counts(&proxy, 2);
    assert_eq!(row.answers(End::Left), 1);
    assert_eq!(row.answers(End::Complete), 1);
    assert_eq!(row.response_body_bytes(), 6);
}

#[test]
fn a_stream_deadline_stops_an_unfinished_answer() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\npart");
        wire.stream().set_read_timeout(Some(PATIENCE)).unwrap();
        wire.assert_closed();
        false
    });
    measure();
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds=1");
    let mut visitor = proxy.connect();
    visitor.send(get("/"));
    assert_eq!(status(&visitor.head().unwrap()), 200);
    assert_eq!(visitor.exactly(4).unwrap(), b"part");
    visitor.assert_closed();
    drop(visitor);
    proxy.assert_settles(0);
    let row = counts(&proxy, 1);
    assert_eq!(row.answers(End::Limit), 1);
    assert_eq!(row.response_body_bytes(), 4);
}

#[test]
fn the_old_answer_cannot_reach_a_returning_site() {
    let (release, wait) = channel();
    let wait = Mutex::new(wait);
    let app = App::start(move |wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\npart");
        wait.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wire.send("rest");
        true
    });
    measure();
    let proxy = Proxy::start(app.port);
    let mut old = proxy.connect();
    old.send(get("/"));
    assert_eq!(status(&old.head().unwrap()), 200);
    assert_eq!(old.exactly(4).unwrap(), b"part");
    let path = file("metrics.toml");
    write_config(&path, "[[sites]]\nhost='other.example.com'\nport=8002\n");
    proxy.live.reload(&path).unwrap();
    assert!(proxy.live.metrics(HOST).is_none());
    write_config(&path, &site(app.port, ""));
    proxy.live.reload(&path).unwrap();
    release.send(()).unwrap();
    assert_eq!(old.exactly(4).unwrap(), b"rest");
    drop(old);
    proxy.assert_settles(1);
    counts(&proxy, 0);
}

fn chunked() -> App {
    App::start(|wire, head| {
        let path = head.split_whitespace().nth(1).unwrap();
        wire.send(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n",
        );
        if path != "/head" {
            wire.send("4\r\npart\r\n");
        }
        if path == "/whole" {
            wire.send("0\r\n\r\n");
            return true;
        }
        wire.stream().set_read_timeout(Some(PATIENCE)).unwrap();
        wire.assert_closed();
        false
    })
}

fn check_part(path: &str, bytes: &[u8]) {
    match path {
        "/head" => assert_eq!(bytes, b""),
        "/gzip" => assert!(bytes.starts_with(&[0x1f, 0x8b])),
        _ => assert_eq!(bytes, b"part"),
    }
}

fn check_chunked(proxy: &Proxy, mut visit: impl FnMut(&str) -> Vec<u8>) {
    let mut sent = 0;
    for (left, path) in [(0, "/whole"), (1, "/head"), (2, "/part"), (3, "/gzip")] {
        let bytes = visit(path);
        check_part(path, &bytes);
        sent += bytes.len() as u64;
        proxy.assert_settles(1);
        let row = counts(proxy, left + 1);
        assert_eq!(row.answers(End::Complete), 1, "{path}");
        assert_eq!(row.answers(End::Left), left, "{path}");
        assert!(row.response_body_bytes() >= sent);
    }
}

#[test]
fn http1_leaving_a_chunked_answer_open() {
    let app = chunked();
    measure();
    let proxy = Proxy::start(app.port);
    check_chunked(&proxy, |path| {
        let mut visitor = proxy.connect();
        let encoding = if path == "/gzip" { "gzip" } else { "identity" };
        visitor.send(format!(
            "GET {path} HTTP/1.1\r\nHost: example.com\r\nAccept-Encoding: {encoding}\r\n\r\n"
        ));
        let head = visitor.head().unwrap();
        assert_eq!(status(&head), 200);
        match path {
            "/whole" => visitor.body(&head).unwrap(),
            "/head" => Vec::new(),
            _ => visitor.chunk().unwrap(),
        }
    });
}

#[test]
fn http2_leaving_a_chunked_answer_open() {
    let app = chunked();
    let certs = Certificates::new("metrics-chunked");
    let client = certs.issue(HOST, &[HOST]);
    measure();
    let proxy = Proxy::secured(&site(app.port, ""), certs.path(), PATIENCE);
    check_chunked(&proxy, |path| {
        let mut visitor = Http2::open(&client, &proxy);
        let mut request = fields("GET", path);
        if path == "/gzip" {
            request.push(("accept-encoding", "gzip"));
        }
        let stream = visitor.get(&request);
        assert_eq!(visitor.first_status(stream), Some(200));
        if path == "/whole" {
            let answer = visitor.answer(stream);
            assert!(answer.ended);
            return answer.body;
        }
        while path != "/head" && visitor.answers[&stream].body.is_empty() {
            visitor.frame().unwrap();
        }
        visitor.send(RESET, 0, stream, CANCEL.to_be_bytes());
        eventually("the reset released the request", || {
            proxy.load.requests.count() == 0
        });
        visitor.answers.remove(&stream).unwrap().body
    });
}

#[test]
fn only_a_stream_window_can_charge_a_download() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n");
        let _ = wire.try_send(vec![b'x'; 1 << 20]);
        false
    });
    let certs = Certificates::new("metrics-windows");
    let client = certs.issue(HOST, &[HOST]);
    measure();
    // Shorter than this, a stream that waits for the whole connection ends before the connection does.
    crate::support::shorten_patience(std::time::Duration::from_secs(1));
    let proxy = Proxy::secured(&site(app.port, ""), certs.path(), PATIENCE);
    for (window, requests, end) in [(1024, 2, End::Limit), (1 << 20, 4, End::Unknown)] {
        let mut visitor = Http2::with_settings(&client, &proxy, &[(4, window)]);
        let downloads = ["/one", "/two"].map(|path| visitor.get(&fields("GET", path)));
        for stream in downloads {
            assert_eq!(visitor.first_status(stream), Some(200));
        }
        eventually("both downloads released", || {
            proxy.load.requests.count() == 0
        });
        drop(visitor);
        proxy.assert_settles(0);
        let row = counts(&proxy, requests);
        assert_eq!(row.answers(end), 2, "{row:?}");
    }
}

#[test]
fn connection_places_return_after_a_broken_answer_and_stop() {
    let (release, wait) = channel();
    let wait = Mutex::new(wait);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /broken ") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\npart");
            wait.lock().unwrap().recv_timeout(PATIENCE).unwrap();
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    measure();
    let proxy = Proxy::start(app.port);
    let live = proxy.live.clone();
    let load = proxy.load.clone();
    let places = || {
        let totals = live.server_metrics(&load, None).unwrap();
        (totals.visitor, totals.application)
    };
    let mut visitor = proxy.connect();
    visitor.send(get("/broken"));
    assert_eq!(status(&visitor.head().unwrap()), 200);
    assert_eq!(visitor.exactly(4).unwrap(), b"part");
    assert_eq!(places(), (1, 1));
    release.send(()).unwrap();
    visitor.assert_closed();
    proxy.assert_settles(0);
    assert_eq!(places(), (0, 0));
    let mut idle = proxy.connect();
    assert_eq!(idle.ask(get("/")).0, 200);
    assert_eq!(places(), (1, 1));
    proxy.stop().join().unwrap();
    assert_eq!(places(), (0, 0));
}

#[test]
fn closing_twice_counts_one_repeat_and_one_failed_visit() {
    let app = App::beside_bystanders(|_, _| false);
    measure();
    let proxy = Proxy::start(app.port);
    let mut visitor = proxy.connect();
    assert_eq!(visitor.ask(get("/bystander")).0, 200);
    assert_eq!(visitor.ask(get("/orders")).0, 502);
    drop(visitor);
    proxy.assert_settles(0);
    let repeats = usize::from(crate::support::is_own());
    assert_eq!(app.requests(), vec!["GET /orders"; 1 + repeats]);
    assert_eq!(app.connections(), 1 + repeats);
    assert_eq!(proxy.load.application_repeats(), repeats as u64);
    assert_eq!(counts(&proxy, 2).responses(Some(StatusCode::BAD_GATEWAY)), 1);
}
