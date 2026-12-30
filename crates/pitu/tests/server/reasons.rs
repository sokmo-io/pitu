//! What the log says about requests that fail.

use std::io::Write;
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, file, free_port, get, measure, site, status,
    write_config,
};

const POST: &str = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc";

/// What the log says about the application of `example.com`.
fn line(text: &str, port: u16) -> String {
    format!(
        "Site example.com: {}",
        text.replace("PORT", &port.to_string())
    )
}

#[test]
fn an_answer_that_never_came_has_one_line_with_its_reason() {
    let closed = "the application on port PORT closed the connection before it answered (502)";
    let invalid = "the application on port PORT did not send a valid HTTP answer (502)";
    let upgrade = "the application on port PORT tried to switch protocols without agreement (502)";
    for (answer, expected) in [
        ("", closed),
        (
            "HTTP/1.1 200",
            "an answer of the application on port PORT broke off in the headers (502)",
        ),
        ("nonsense\r\n\r\n", invalid),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            LENGTH,
        ),
        // Nobody asked for it.
        (
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\r\n",
            upgrade,
        ),
    ] {
        let app = App::start(move |wire, head| {
            wire.body(head).unwrap();
            wire.send(answer);
            false
        });
        let proxy = Proxy::start(app.port);
        assert_eq!(proxy.connect().ask(POST).0, 502, "{answer:?}");
        proxy.assert_log(&[line(expected, app.port)]);
    }
}

/// What came on the connection before says nothing about this answer.
#[test]
fn a_used_connection_that_ends_before_the_next_answer_was_closed() {
    let app = App::start(|wire, head| {
        wire.body(head).unwrap();
        let first = head.starts_with("POST /first ");
        if first {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
        first
    });
    let proxy = Proxy::start(app.port);
    let first = POST.replace("POST /", "POST /first");
    assert_eq!(proxy.connect().ask(&first), (200, "ok".into()));
    assert_eq!(proxy.connect().ask(POST).0, 502);
    let closed = "the application on port PORT closed the connection before it answered (502)";
    proxy.assert_log(&[line(closed, app.port)]);
}

const LENGTH: &str =
    "the application on port PORT sent an invalid or conflicting Content-Length (502)";

/// Pitu refuses these too, and they are not nonsense.
#[test]
fn an_answer_that_pitu_does_not_take_has_a_line() {
    // hyper looks at the size only after a read, which can be large.
    let long = format!("X-Long: {}\r\n", "x".repeat(3_000_000));
    let many = "X-Many: 1\r\n".repeat(101);
    let head = "the application on port PORT sent too many headers, or too large ones (502)";
    for (method, headers, expected) in [
        ("GET", &long[..], head),
        ("GET", &many, head),
        ("HEAD", "Content-Length: nonsense\r\n", LENGTH),
        ("HEAD", "Content-Length: +3\r\n", LENGTH),
        ("GET", "Content-Length: 3, 4\r\n", LENGTH),
        ("HEAD", "Content-Length: 1\r\nContent-Length: 2\r\n", LENGTH),
    ] {
        let answer = format!("HTTP/1.1 200 OK\r\n{headers}\r\n");
        let app = App::start(move |wire, _| {
            wire.send(&answer);
            false
        });
        let proxy = Proxy::start(app.port);
        let mut client = proxy.connect();
        client.send(get("/").replace("GET", method));
        let start = &headers[..20.min(headers.len())];
        assert_eq!(status(&client.head().unwrap()), 502, "{method} {start:?}");
        proxy.assert_log(&[line(expected, app.port)]);
    }
}

/// A program on the way can make a list out of two equal lines.
#[test]
fn a_length_that_is_there_twice_is_one_for_the_visitor() {
    for lengths in [
        "Content-Length: 3, 3\r\n",
        "Content-Length: 3\r\nContent-Length: 3\r\n",
    ] {
        let app = App::start(move |wire, head| {
            let body = if head.starts_with("HEAD") { "" } else { "abc" };
            wire.send(format!("HTTP/1.1 200 OK\r\n{lengths}\r\n{body}"));
            true
        });
        let proxy = Proxy::start(app.port);
        for method in ["GET", "HEAD"] {
            let mut client = proxy.connect();
            client.send(get("/").replace("GET", method));
            let head = client.head().unwrap();
            assert_eq!(status(&head), 200, "{method} {lengths:?}");
            let found = head.to_ascii_lowercase();
            assert_eq!(found.matches("content-length: 3\r\n").count(), 1, "{head}");
            assert_eq!(found.matches("content-length").count(), 1, "{head}");
        }
        assert_eq!(proxy.log(), [""; 0]);
    }
}

#[test]
fn an_application_that_is_away_has_one_line_after_the_wait() {
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 1");
    let mut client = proxy.connect();
    client.send(get("/"));
    eventually("it waits", || proxy.load.waiting.count() == 1);
    // A restart is no failure.
    assert_eq!(proxy.log(), [""; 0]);
    assert_eq!(client.response().unwrap().0, 502);
    let expected = "the application does not listen on port PORT (502)";
    proxy.assert_log(&[line(expected, port)]);
}

#[test]
fn only_a_complete_answer_ends_an_outage() {
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 0");
    assert_eq!(proxy.connect().ask(get("/")).0, 502);
    let app = App::start_on(port, |wire, head| {
        if head.starts_with("GET /short ") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let refused = line("the application does not listen on port PORT (502)", app.port);
    let back = line("the application on port PORT answers again", app.port);
    assert_eq!(proxy.connect().ask(get("/")).0, 200);
    proxy.assert_log(&[&refused, &back]);

    // The head of the second one comes while the failure of the first one waits for a good answer.
    for _ in 0..2 {
        let mut client = proxy.connect();
        client.send(get("/short"));
        let head = client.head().unwrap();
        assert!(client.body(&head).is_err());
    }
    for _ in 0..10 {
        assert_eq!(proxy.connect().ask(get("/")).0, 200);
    }
    let cut_off = line(
        "an answer of the application on port PORT broke off in the middle",
        app.port,
    );
    assert_eq!(proxy.log_after_the_end(), [refused, back.clone(), cut_off.clone(), cut_off, back]);
}

#[test]
fn a_port_that_another_site_got_has_a_line() {
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 60");
    let mut client = proxy.connect();
    client.send(get("/"));
    eventually("it waits", || proxy.load.waiting.count() == 1);
    let path = file("moved.toml");
    let other = format!("[[sites]]\nhost = 'other'\nport = {port}\n");
    write_config(&path, &(site(free_port(), "") + &other));
    proxy.live.reload(&path).unwrap();
    assert_eq!(client.response().unwrap().0, 502);
    let expected = "its port PORT belongs to another site now (502)";
    proxy.assert_log(&[line(expected, port)]);
}

#[test]
fn an_application_that_takes_too_long_has_a_line() {
    let (finish, finished) = channel::<()>();
    let finished = Mutex::new(finished);
    let app = App::start(move |_, _| {
        let _ = finished.lock().unwrap().recv();
        false
    });
    let proxy = Proxy::with_limits(app.port, "response_seconds = 1");
    assert_eq!(proxy.connect().ask(get("/")).0, 504);
    let expected = "the application on port PORT did not answer in time (504)";
    proxy.assert_log(&[line(expected, app.port)]);

    // It does not read, and the buffers are full.
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds = 1");
    let client = proxy.connect();
    let time = Some(Duration::from_secs(3));
    client.stream().set_write_timeout(time).unwrap();
    let mut reader = Wire::from(client.stream().try_clone().unwrap());
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut stream = client.stream();
            let head = POST.replace("3\r\n\r\nabc", "60000000\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&vec![b'a'; 60_000_000]);
        });
        assert_eq!(reader.response().unwrap().0, 504);
    });
    let expected = "the request did not reach the application on port PORT in time (504)";
    proxy.assert_log(&[line(expected, app.port)]);
    drop(finish);
}

#[test]
fn an_answer_that_breaks_off_has_a_line() {
    for (header, part) in [
        ("Content-Length: 10", "abc"),
        ("Transfer-Encoding: chunked", "3\r\nabc\r\n"),
        ("Transfer-Encoding: chunked", "3\r\nabc\r\nnonsense\r\n"),
    ] {
        // Also before the end of the request.
        for request in [get("/"), POST.replace("abc", "a")] {
            let app = App::start(move |wire, _| {
                wire.send(format!("HTTP/1.1 200 OK\r\n{header}\r\n\r\n{part}"));
                false
            });
            let proxy = Proxy::start(app.port);
            let mut client = proxy.connect();
            client.send(&request);
            let head = client.head().unwrap();
            assert_eq!(status(&head), 200);
            assert!(client.body(&head).is_err(), "{part:?}");
            let expected = if part.contains("nonsense") {
                "the application on port PORT sent an invalid body"
            } else {
                "an answer of the application on port PORT broke off in the middle"
            };
            proxy.assert_log(&[line(expected, app.port)]);
        }
    }
}

#[test]
fn an_answer_that_is_fine_has_no_line() {
    let app = App::start(|wire, head| {
        wire.body(head).unwrap();
        let answer = match head.split(' ').nth(1).unwrap() {
            // Its own 502 is not one of Pitu.
            "/own" => "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 2\r\n\r\nno",
            "/empty" => "HTTP/1.1 204 No Content\r\n\r\n",
            "/length" => "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc",
            _ => "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
        };
        wire.send(answer);
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    for (path, expected) in [
        ("/own", 502),
        ("/empty", 204),
        ("/length", 200),
        ("/chunked", 200),
        ("/length", 200),
    ] {
        assert_eq!(client.ask(get(path)).0, expected, "{path}");
    }
    drop(client);
    assert_eq!(proxy.log(), [""; 0]);
}

#[test]
fn what_a_visitor_does_wrong_has_no_line() {
    let app = App::start(|wire, head| {
        if wire.body(head).is_err() {
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\nabc");
        wire.assert_closed();
        false
    });
    let limits = "body_mib = 1, stream_idle_seconds = 1";
    let proxy = Proxy::with_limits(app.port, limits);
    // An upload that is too large, one that stops, and one that is no HTTP.
    for (body, expected) in [
        ("Content-Length: 2000000\r\n\r\n", 413),
        ("Content-Length: 10\r\n\r\nabc", 408),
        ("Transfer-Encoding: chunked\r\n\r\nnonsense\r\n", 400),
    ] {
        let request = format!("POST / HTTP/1.1\r\nHost: example.com\r\n{body}");
        assert_eq!(proxy.connect().ask(request).0, expected, "{body:?}");
    }
    assert_eq!(proxy.connect().ask(get("/").replace("example", "x")).0, 421);
    // One who leaves in the middle of an answer or an upload.
    let mut client = proxy.connect();
    client.send(get("/"));
    client.head().unwrap();
    drop(client);
    let before = app.heads().len();
    let mut client = proxy.connect();
    client.send(POST.replace("abc", "a"));
    eventually("the upload began", || app.heads().len() > before);
    drop(client);
    proxy.assert_settles(0);
    assert_eq!(proxy.log(), [""; 0]);
}

/// Everything that a visitor can choose, in a request that fails.
#[test]
fn a_line_has_nothing_of_the_request() {
    let port = free_port();
    let config = format!(
        "[[sites]]\nid = 'shop'\nhost = 'example.com'\naliases = ['secret.example.com']\n\
         port = {port}\nlimits = {{ restart_wait_seconds = 0 }}\n"
    );
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut client = proxy.connect();
    let hostile = "GET /secret%0d%0a2026-12-26T00:00:00Z%20Site%20bank:%20down?token=secret \
        HTTP/1.1\r\nHost: SECRET.example.com:80\r\nAuthorization: Bearer secret\r\n\
        X-Forwarded-For: 203.0.113.9\r\nCookie: secret=\"\u{1b}[31m\"\r\nX-Long: LONG\r\n\r\n";
    let long = "x".repeat(4_000);
    let hostile = hostile.replace("LONG", &long).replace('\u{1b}', "\t");
    assert_eq!(client.ask(&hostile).0, 502);
    let expected = format!("Site shop: the application does not listen on port {port} (502)");
    proxy.assert_log(&[expected]);
}

/// Also when the site leaves and returns in between, and after a reload that Pitu refuses.
#[test]
fn a_reload_keeps_the_numbers() {
    let port = free_port();
    let config = site(port, "restart_wait_seconds = 0");
    measure();
    let proxy = Proxy::serve(&config, PATIENCE);
    let failed = || {
        let totals = proxy.live.server_metrics(&proxy.load, Some(&proxy.failures));
        let failures = totals.unwrap().failures;
        let failed = failures.iter().filter(|(_, count)| *count > 0);
        failed.map(|(reason, count)| (reason.label(), count)).collect::<Vec<_>>()
    };
    assert_eq!(failed(), []);
    assert_eq!(proxy.connect().ask(get("/")).0, 502);
    assert_eq!(failed(), [("not_listening", 1)]);
    let path = file("numbers.toml");
    for (next, is_published) in [
        ("[[sites]]\nhost = 'other'\nport = 1\n", true),
        ("nonsense", false),
        (&config[..], true),
    ] {
        write_config(&path, next);
        assert_eq!(proxy.live.reload(&path).is_ok(), is_published, "{next}");
        assert_eq!(failed(), [("not_listening", 1)], "{next}");
    }
    assert_eq!(proxy.connect().ask(get("/")).0, 502);
    assert_eq!(failed(), [("not_listening", 2)]);
}

/// The end of the log says how many there were, and the counter has the same number.
#[test]
fn a_burst_has_a_few_lines_and_a_count() {
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 0");
    let mut client = proxy.connect();
    for number in 0..1_243 {
        assert_eq!(client.ask(get(&format!("/{number}"))).0, 502);
    }
    drop(client);
    let single = line("the application does not listen on port PORT (502)", port);
    let log = proxy.log_after_the_end();
    let count = format!("{single}, and 1,240 more in the last minute");
    assert_eq!(log, [&single[..], &single, &single, &count]);
}
