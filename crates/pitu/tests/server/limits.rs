//! Clients and applications that are too slow, too large or too many.
//!
//! Each test keeps a [`Bystander`] that has to be served all the time, and
//! checks that everything the offender used is given back.

use std::io::{Read, Write};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::support::{
    App, Bystander, PATIENCE, Proxy, Wire, eventually, file, get, header, site, status,
    write_config,
};

const SECOND: Duration = Duration::from_secs(1);

fn proxy(server: &str, port: u16, limits: &str) -> Proxy {
    Proxy::serve(
        &format!("[server]\n{server}\n{}", site(port, limits)),
        PATIENCE,
    )
}

fn post(headers: &str) -> String {
    format!("POST / HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n\r\n")
}

/// Send one byte at a time until the server closes. Returns how long it took.
fn trickle(client: &mut Wire, pause: Duration) -> Duration {
    let start = Instant::now();
    client.stream().set_read_timeout(Some(pause)).unwrap();
    while start.elapsed() < PATIENCE {
        let sent = client.stream().write_all(b"a");
        // A timeout means that the connection is still open.
        let closed = match client.stream().read(&mut [0]) {
            Ok(0) => true,
            Ok(_) => panic!("the server answered half a head"),
            Err(error) => error.kind() == std::io::ErrorKind::ConnectionReset,
        };
        if closed || sent.is_err() {
            return start.elapsed();
        }
    }
    panic!("still open after {PATIENCE:?}");
}

/// Give a running server another limit on the time for heads.
fn reload_header_seconds(proxy: &Proxy, port: u16, seconds: u64) {
    let next = file("next.toml");
    let server = format!("[server]\nheader_seconds = {seconds}\n");
    write_config(&next, &(server + &site(port, "")));
    proxy.live.reload(&next).unwrap();
}

#[test]
fn a_new_limit_for_heads_counts_from_the_next_one() {
    let app = App::echo("");
    let mut found = Vec::new();
    for (old, new, begun) in [(1, 10, false), (10, 1, false), (2, 10, true), (10, 1, true)] {
        let proxy = proxy(&format!("header_seconds = {old}"), app.port, "");
        let mut client = proxy.connect();
        assert_eq!(client.ask(get("/")).0, 200);
        if begun {
            client.send("GET / HT");
            sleep(SECOND / 2);
        }
        reload_header_seconds(&proxy, app.port, new);
        client.send(if begun { "TP/1.1\r\n" } else { "GET / HTTP/1.1\r\n" });
        sleep(SECOND * 3);
        let _ = client.try_send("Host: example.com\r\n\r\n");
        found.push((old, new, begun, client.head().is_some()));
    }
    // The old limit, the new one, whether the head had begun, and whether 3 seconds
    // were short enough for it.
    let expected = [
        (1, 10, false, true),
        (10, 1, false, false),
        (2, 10, true, false),
        (10, 1, true, true),
    ];
    assert_eq!(found, expected);
}

#[test]
fn a_head_behind_an_open_request_keeps_the_limit_from_its_first_byte() {
    let (arrived, arrivals) = channel();
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /slow ") {
            arrived.send(()).unwrap();
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let mut found = Vec::new();
    for (old, new) in [(1, 10), (10, 1)] {
        let proxy = proxy(&format!("header_seconds = {old}"), app.port, "");
        let mut client = proxy.connect();
        client.send(get("/slow"));
        arrivals.recv_timeout(PATIENCE).unwrap();
        client.send("GET /next HT");
        // If Pitu reads that later, it gets the new limit and the test fails.
        sleep(SECOND / 2);
        reload_header_seconds(&proxy, app.port, new);
        release.send(()).unwrap();
        assert_eq!(client.response().unwrap().0, 200);
        sleep(SECOND * 3);
        let _ = client.try_send("TP/1.1\r\nHost: example.com\r\n\r\n");
        found.push((old, new, client.head().is_some()));
    }
    // The old limit, the new one, and whether 3 seconds were short enough.
    assert_eq!(found, [(1, 10, false), (10, 1, true)]);
}

#[test]
fn a_head_that_came_with_the_request_before_it_counts_from_the_answer() {
    let (arrived, arrivals) = channel();
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /slow ") {
            arrived.send(()).unwrap();
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let mut found = Vec::new();
    for (old, new) in [(1, 10), (10, 1)] {
        let proxy = proxy(&format!("header_seconds = {old}"), app.port, "");
        let mut client = proxy.connect();
        client.send(get("/slow") + "GET /next HT");
        arrivals.recv_timeout(PATIENCE).unwrap();
        sleep(SECOND * 2);
        reload_header_seconds(&proxy, app.port, new);
        release.send(()).unwrap();
        assert_eq!(client.response().unwrap().0, 200);
        sleep(SECOND * 3);
        let _ = client.try_send("TP/1.1\r\nHost: example.com\r\n\r\n");
        found.push((old, new, client.head().is_some()));
    }
    // The old limit, the new one, and whether 3 seconds were short enough.
    assert_eq!(found, [(1, 10, true), (10, 1, false)]);
}

#[test]
fn a_head_that_trickles_in_is_cut_off() {
    let app = App::echo("");
    let proxy = proxy("header_seconds = 1", app.port, "");
    let bystander = Bystander::start(&proxy);
    // On a new connection, and after an earlier request.
    for used in [false, true] {
        let mut client = proxy.connect();
        if used {
            assert_eq!(client.ask(get("/")).0, 200);
        }
        client.send("GET / HTTP/1.1\r\nHost: example.com\r\nX-Slow: ");
        let elapsed = trickle(&mut client, Duration::from_millis(100));
        assert!(elapsed > SECOND / 2, "{elapsed:?}");
        assert!(elapsed < SECOND * 10, "{elapsed:?}");
    }
    bystander.assert_served();
    proxy.assert_settles(2);
    assert_eq!(app.requests(), ["GET /"]);
}

#[test]
fn a_connection_without_a_request_is_closed() {
    let app = App::echo("");
    let proxy = proxy("idle_seconds = 1", app.port, "");
    let bystander = Bystander::start(&proxy);
    let mut silent = proxy.connect();
    let mut used = proxy.connect();
    assert_eq!(used.ask(get("/")).0, 200);
    let start = Instant::now();
    used.assert_closed();
    silent.assert_closed();
    let elapsed = start.elapsed();
    assert!((SECOND / 2..SECOND * 10).contains(&elapsed), "{elapsed:?}");
    bystander.assert_served();
    proxy.assert_settles(2);
}

#[test]
fn a_head_may_be_as_large_as_the_limit() {
    let app = App::echo("");
    let proxy = proxy("header_kib = 8", app.port, "");
    let bystander = Bystander::start(&proxy);
    let start = "GET / HTTP/1.1\r\nHost: example.com\r\nX-Large: ";
    let head = |size: usize| {
        let filler = "a".repeat(size - start.len() - 4);
        format!("{start}{filler}\r\n\r\n")
    };
    let mut client = proxy.connect();
    assert_eq!(client.ask(head(8192)).0, 200);
    for size in [8193, 9000, 100_000, 1 << 20] {
        let mut client = proxy.connect();
        client.send(head(size));
        assert_eq!(status(&client.head().unwrap()), 431, "{size}");
    }
    // The number of headers has a limit of its own.
    let many = |count: usize| {
        let headers = "A: 1\r\n".repeat(count - 1);
        format!("GET / HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n")
    };
    assert_eq!(client.ask(many(100)).0, 200);
    assert_eq!(client.ask(many(101)).0, 431);
    client.assert_closed();
    bystander.assert_served();
    proxy.assert_settles(2);
    assert_eq!(app.requests().len(), 2);
}

#[test]
fn an_announced_body_above_the_limit_never_reaches_the_application() {
    let app = App::echo("");
    let proxy = Proxy::with_limits(app.port, "body_mib = 1");
    let bystander = Bystander::start(&proxy);
    let limit = 1 << 20;
    let mut client = proxy.connect();
    client.send(post(&format!("Content-Length: {limit}")));
    client.send(vec![b'a'; limit]);
    assert_eq!(client.response().unwrap().0, 200);
    drop(client);

    // The answer comes without waiting for the body or asking for it.
    for headers in [
        format!("Content-Length: {}", limit + 1),
        "Content-Length: 9223372036854775807".into(),
        format!("Content-Length: {}\r\nExpect: 100-continue", limit + 1),
    ] {
        let mut client = proxy.connect();
        assert_eq!(client.ask(post(&headers)).0, 413, "{headers}");
        drop(client);
    }

    // A client that sends everything first can still read the answer.
    let mut client = proxy.connect();
    client.send(post(&format!("Content-Length: {}", 32 * limit)));
    client.send(vec![b'a'; 32 * limit]);
    let head = client.head().unwrap();
    assert_eq!(status(&head), 413);
    assert_eq!(header(&head, "connection"), Some("close"));
    client.body(&head).unwrap();
    client.assert_closed();
    drop(client);

    bystander.assert_served();
    proxy.assert_settles(2);
    assert_eq!(app.requests(), ["POST /"]);
}

#[test]
fn a_client_that_ignores_the_refusal_is_cut_off() {
    let app = App::echo("");
    let proxy = Proxy::with_limits(app.port, "body_mib = 1");
    let bystander = Bystander::start(&proxy);
    let mut client = proxy.connect();
    assert_eq!(client.ask(post("Content-Length: 99999999999")).0, 413);
    let start = Instant::now();
    let block = vec![b'a'; 1 << 16];
    while client.stream().write_all(&block).is_ok() {
        assert!(start.elapsed() < PATIENCE, "still reading");
        sleep(Duration::from_millis(20));
    }
    bystander.assert_served();
    proxy.assert_settles(1);
}

#[test]
fn a_chunked_body_is_cut_off_at_the_limit() {
    let (results, result) = channel();
    let results = Mutex::new(results);
    let app = App::beside_bystanders(move |wire, _| {
        let mut bytes = 0;
        let complete = loop {
            match wire.chunk() {
                Ok(chunk) if chunk.is_empty() => break true,
                Ok(chunk) => bytes += chunk.len(),
                Err(_) => break false,
            }
        };
        results.lock().unwrap().send((bytes, complete)).unwrap();
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        complete
    });
    let proxy = Proxy::with_limits(app.port, "body_mib = 1");
    let bystander = Bystander::start(&proxy);
    let limit = 1 << 20;
    let chunk = format!("10000\r\n{}\r\n", "a".repeat(1 << 16));
    let mut client = proxy.connect();
    client.send(post("Transfer-Encoding: chunked") + &chunk.repeat(16) + "0\r\n\r\n");
    assert_eq!(client.response().unwrap().0, 200);
    assert_eq!(result.recv_timeout(PATIENCE).unwrap(), (limit, true));
    drop(client);

    // One byte more, and a client that goes on for much longer.
    for more in ["1\r\na\r\n0\r\n\r\n".to_owned(), chunk.repeat(200)] {
        let mut client = proxy.connect();
        client.send(post("Transfer-Encoding: chunked") + &chunk.repeat(16) + &more);
        assert_eq!(client.response().unwrap().0, 413);
        drop(client);
        let (bytes, complete) = result.recv_timeout(PATIENCE).unwrap();
        assert!(bytes <= limit, "{bytes}");
        assert!(!complete, "the application took it for the whole body");
    }
    bystander.assert_served();
    proxy.assert_settles(2);
}

#[test]
fn a_body_slower_than_the_lowest_rate_is_cut_off() {
    // The rate is not a setting, so this test takes as long as the grace.
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let bystander = Bystander::start(&proxy);
    let steady = |rate: usize, seconds: usize| {
        let mut client = proxy.connect().patient(SECOND * 60);
        let length = rate * seconds;
        client.send(post(&format!("Content-Length: {length}")));
        let start = Instant::now();
        let mut sent = 0;
        while sent < length {
            sleep(SECOND / 10);
            // By the clock: on a busy machine a pause can take much longer.
            let elapsed = usize::try_from(start.elapsed().as_millis()).unwrap();
            let due = rate * elapsed / 1000;
            let part = vec![b'a'; due.min(length) - sent];
            if client.stream().write_all(&part).is_err() {
                break;
            }
            sent += part.len();
        }
        (client.response().map(|(status, _)| status), start.elapsed())
    };
    let silent = || {
        let mut client = proxy.connect().patient(SECOND * 60);
        // It announces ten bytes and sends three.
        client.send(post("Content-Length: 10") + "abc");
        let start = Instant::now();
        (client.response().map(|(status, _)| status), start.elapsed())
    };
    thread::scope(|scope| {
        let silent = scope.spawn(silent);
        // 5,000 bytes per second, for longer than the grace.
        let steady = scope.spawn(|| steady(5000, 25));
        let (status, elapsed) = silent.join().unwrap();
        assert_eq!(status, Some(408));
        assert!((SECOND * 19..SECOND * 40).contains(&elapsed), "{elapsed:?}");
        let (status, elapsed) = steady.join().unwrap();
        assert_eq!(status, Some(200));
        assert!(elapsed > SECOND * 24, "{elapsed:?}");
    });
    bystander.assert_served();
    proxy.assert_settles(2);
}

#[test]
fn a_client_that_does_not_read_is_cut_off() {
    let app = App::beside_bystanders(|wire, _| {
        // Until Pitu closes the connection.
        let block = vec![b'a'; 1 << 20];
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 1099511627776\r\n\r\n");
        while wire.stream().write_all(&block).is_ok() {}
        false
    });
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds = 2");
    let bystander = Bystander::start(&proxy);
    let mut reader = proxy.connect();
    reader.send(get("/"));
    reader.head().unwrap();
    let mut stuck = proxy.connect();
    stuck.send(get("/"));
    stuck.head().unwrap();

    // One that pauses and then goes on is fine, for twice the limit.
    let start = Instant::now();
    while start.elapsed() < SECOND * 5 {
        reader.exactly(8 << 20).unwrap();
        sleep(SECOND / 10);
    }
    eventually("only the reader is left", || {
        // The bystander leaves an unused connection on each core.
        let upstreams = 1 + proxy.load.cores.len();
        proxy.load.requests.count() <= 1
            && proxy.load.upstreams.count() <= upstreams
            && app.requests().len() == 2
    });
    reader.exactly(8 << 20).unwrap();
    drop(reader);
    bystander.assert_served();
    proxy.assert_settles(1);
    drop(stuck);
}

#[test]
fn an_event_stream_may_pause_up_to_the_limit() {
    let app = App::beside_bystanders(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        for _ in 0..4 {
            sleep(SECOND);
            wire.send("3\r\nabc\r\n");
        }
        wire.assert_closed();
        false
    });
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds = 3");
    let bystander = Bystander::start(&proxy);
    let mut client = proxy.connect();
    client.send(get("/"));
    client.head().unwrap();
    for _ in 0..4 {
        assert_eq!(client.chunk().unwrap(), b"abc");
    }
    let start = Instant::now();
    // The response must not look complete.
    assert!(client.chunk().is_err());
    let elapsed = start.elapsed();
    assert!((SECOND * 2..SECOND * 12).contains(&elapsed), "{elapsed:?}");
    bystander.assert_served();
    proxy.assert_settles(1);
}

#[test]
fn an_application_that_does_not_answer_gives_504() {
    let (events, closed) = channel();
    let events = Mutex::new(events);
    let app = App::beside_bystanders(move |wire, head| {
        wire.body(head).unwrap();
        if head.starts_with("GET") {
            wire.assert_closed();
            events.lock().unwrap().send(()).unwrap();
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let proxy = Proxy::with_limits(app.port, "response_seconds = 1");
    let bystander = Bystander::start(&proxy);
    let mut client = proxy.connect();
    let start = Instant::now();
    assert_eq!(client.ask(get("/")), (504, "504 Gateway Timeout\n".into()));
    let elapsed = start.elapsed();
    assert!((SECOND..SECOND * 10).contains(&elapsed), "{elapsed:?}");
    assert_eq!(closed.recv_timeout(PATIENCE), Ok(()));
    // The time to send a body does not count, and the client connection is
    // still good.
    client.send(post("Content-Length: 5"));
    for _ in 0..5 {
        sleep(SECOND / 2);
        client.send("a");
    }
    assert_eq!(client.response().unwrap().0, 200);
    drop(client);
    bystander.assert_served();
    proxy.assert_settles(2);
}

#[test]
fn a_body_that_stands_still_is_blamed_on_the_right_side() {
    let (finish, finished) = channel::<()>();
    let finished = Mutex::new(finished);
    let app = App::beside_bystanders(move |_, _| {
        let _ = finished.lock().unwrap().recv_timeout(PATIENCE);
        false
    });
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds = 1");
    let bystander = Bystander::start(&proxy);
    // The client stops.
    let mut client = proxy.connect();
    assert_eq!(client.ask(post("Content-Length: 10") + "abc").0, 408);

    // The application does not read, and the buffers are full.
    let client = proxy.connect();
    client.stream().set_write_timeout(Some(SECOND * 3)).unwrap();
    let mut reader = Wire::from(client.stream().try_clone().unwrap());
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut stream = client.stream();
            let _ = stream.write_all(post("Content-Length: 60000000").as_bytes());
            let _ = stream.write_all(&vec![b'a'; 60_000_000]);
        });
        assert_eq!(reader.response().unwrap().0, 504);
    });
    drop((client, reader));
    bystander.assert_served();
    // The application still hangs.
    proxy.assert_settles(1);
    drop(finish);
}

#[test]
fn a_connection_to_an_application_that_stops_reading_ends_with_the_request() {
    let (finish, finished) = channel::<()>();
    let finished = Mutex::new(finished);
    let app = App::start(move |wire, head| {
        if head.contains("/early") {
            wire.send("HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
        }
        let _ = finished.lock().unwrap().recv();
        false
    });
    let proxy = Proxy::with_limits(app.port, "stream_idle_seconds = 2");
    let upload = |path: &str| {
        let client = proxy.connect();
        let head = post("Content-Length: 60000000").replacen('/', path, 1);
        let mut stream = client.stream();
        stream.set_write_timeout(Some(SECOND)).unwrap();
        // More than all buffers on the way hold.
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&vec![b'a'; 60_000_000]);
        client
    };
    let given_back = |what: &str| {
        eventually(what, || proxy.load.upstreams.count() == 0);
        proxy.assert_settles(0);
    };
    // Nobody answers it.
    let mut client = upload("/never");
    assert_eq!(client.response().unwrap().0, 504);
    drop(client);
    given_back("the connection after the 504");
    // The client leaves first.
    drop(upload("/never"));
    given_back("the connection of a client that left");
    // The answer came before the application read the request.
    let mut client = upload("/early");
    assert_eq!(client.response().unwrap().0, 202);
    drop(client);
    given_back("the connection after an early answer");
    drop(finish);
}

#[test]
fn connections_above_the_cap_get_503_while_others_are_served() {
    let app = App::echo("");
    let proxy = proxy("max_connections = 3", app.port, "");
    // Both have to be accepted before the next one.
    let mut first = proxy.connect();
    assert_eq!(first.ask(get("/1")).0, 200);
    let mut second = proxy.connect();
    assert_eq!(second.ask(get("/2")).0, 200);
    let silent = proxy.connect();
    eventually("three connections", || proxy.load.connections.count() == 3);

    for _ in 0..50 {
        let mut client = proxy.connect();
        let head = client.head().unwrap();
        assert_eq!(status(&head), 503);
        assert_eq!(header(&head, "connection"), Some("close"));
        client.body(&head).unwrap();
        client.assert_closed();
        assert_eq!(first.ask(get("/1")).0, 200);
        assert_eq!(proxy.load.connections.count(), 3);
    }
    // One leaves, and the next one gets its place.
    drop(silent);
    eventually("a place is free", || proxy.load.connections.count() == 2);
    assert_eq!(proxy.connect().ask(get("/3")).0, 200);
    drop((first, second));
    proxy.assert_settles(3);
}

#[test]
fn a_lower_cap_applies_to_open_connections_after_a_reload() {
    let app = App::echo("");
    let proxy = proxy("max_connections = 2", app.port, "");
    let mut idle = proxy.connect();
    assert_eq!(idle.ask(get("/")).0, 200);
    let path = file("lower.toml");
    let lower = format!("[server]\nmax_connections = 1\n{}", site(app.port, ""));
    write_config(&path, &lower);
    proxy.live.reload(&path).unwrap();
    // The open connection stays, and nobody else gets in.
    assert_eq!(proxy.connect().head().map(|head| status(&head)), Some(503));
    assert_eq!(idle.ask(get("/")).0, 200);
    drop(idle);
    proxy.assert_settles(1);
}

#[test]
fn unused_connections_to_applications_stay_below_the_cap() {
    // Five sites, each with an application that keeps connections open.
    let apps: Vec<_> = (0..5).map(|_| App::echo("")).collect();
    let mut config = vec!["[server]\nmax_connections = 2\n".to_owned()];
    for (index, app) in apps.iter().enumerate() {
        let port = app.port;
        config.push(format!("[[sites]]\nhost = 'site{index}'\nport = {port}\n"));
    }
    let proxy = Proxy::serve(&config.concat(), PATIENCE);
    let mut client = proxy.connect();
    for round in 0..20 {
        let host = round % apps.len();
        let request = format!("GET / HTTP/1.1\r\nHost: site{host}\r\n\r\n");
        assert_eq!(client.ask(request).0, 200);
        eventually("the oldest is closed", || proxy.load.upstreams.count() <= 2);
    }
}

#[test]
fn every_way_to_end_gives_everything_back() {
    let app = App::beside_bystanders(|wire, head| {
        let path = head.split(' ').nth(1).unwrap();
        match path {
            "/never" => {
                wire.assert_closed();
                false
            }
            "/half" => {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
                false
            }
            "/endless" => {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
                wire.assert_closed();
                false
            }
            "/early" => {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                sleep(SECOND / 10);
                false
            }
            "/broken" => false,
            _ => {
                let _ = wire.body(head);
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                true
            }
        }
    });
    let server = "header_seconds = 1\nidle_seconds = 2";
    let limits = "response_seconds = 1, stream_idle_seconds = 1, body_mib = 1";
    let proxy = proxy(server, app.port, limits);
    let bystander = Bystander::start(&proxy);
    let to = |path: &str, headers: &str| {
        format!("POST {path} HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n\r\n")
    };
    let large = "Content-Length: 2000000";
    for round in 0..3 {
        for (request, reads) in [
            // The client leaves at every stage.
            (String::new(), false),
            ("GET / HT".into(), false),
            (get("/never"), false),
            (to("/", "Content-Length: 10") + "abc", false),
            (get("/endless"), false),
            (to("/early", "Content-Length: 10") + "abc", false),
            (get("/") + &get("/never"), false),
            // The client stays, and somebody else ends it.
            (get("/"), true),
            (get("/never"), true),
            (get("/half"), true),
            (get("/endless"), true),
            (get("/broken"), true),
            (to("/early", "Content-Length: 10") + "abc", true),
            (to("/", "Content-Length: 10") + "abc", true),
            (to("/", large), true),
            (to("/", "Transfer-Encoding: chunked") + "zz\r\n", true),
            ("nonsense\r\n\r\n".into(), true),
            ("GET / HTTP/1.1\r\nHost: other\r\n\r\n".into(), true),
            (
                "GET / HTTP/1.1\r\nHost: www.example.com\r\n\r\n".into(),
                true,
            ),
        ] {
            // Its upload has the grace of a slow client, so once is enough.
            if reads && round > 0 && request.starts_with("POST /early") {
                continue;
            }
            let mut client = proxy.connect();
            client.send(&request);
            if reads {
                let mut everything = Vec::new();
                let _ = client.stream().read_to_end(&mut everything);
                assert!(!everything.is_empty(), "no answer to {request:?}");
            } else if round > 0 {
                // Leave at once in the first round, and later in the others.
                sleep(SECOND / 20);
            }
        }
    }
    bystander.assert_served();
    // Requests without a complete answer never leave a connection behind.
    proxy.assert_settles(3);
    assert_eq!(proxy.stop().join().unwrap(), 0);
}
