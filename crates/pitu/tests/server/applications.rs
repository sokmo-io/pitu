//! What goes to an application and when its connections close, with either client.
//!
//! The differences between the two are here, each with its reason.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::path::Path;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::frames::{DATA, END, Http2, fields};
use crate::secure::Certificates;
use crate::support::{
    App, Bystander, PATIENCE, Proxy, Wire, eventually, file, free_port, get, header, is_own,
    is_own_visitor, site, status, write_config,
};

const SECOND: Duration = Duration::from_secs(1);

const ASK: &str = "Connection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\n\
    Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n";

fn request(first: &str, headers: &str) -> String {
    format!("{first} HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n")
}

/// Agrees to a WebSocket, greets, and sends back what it gets. A `q` ends it.
fn agreeing() -> App {
    App::start(|wire, head| {
        if head.starts_with("GET /no") {
            wire.send("HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno");
            return true;
        }
        // The greeting is in the same packet as the answer.
        wire.send(
            "HTTP/1.1 101 Sure\r\nUpgrade: websocket\r\nConnection: Upgrade, x-private\r\n\
             X-Private: 1\r\nSec-WebSocket-Accept: abc\r\n\r\nhello",
        );
        while let Ok(byte) = wire.exactly(1) {
            if byte == b"q" {
                return false;
            }
            wire.send(byte);
        }
        false
    })
}

#[test]
fn a_write_without_a_body_says_so() {
    let app = App::echo("");
    let certificates = Certificates::new("length");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = site(app.port, "");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    for (method, length) in [
        ("POST", Some("0")),
        ("PUT", Some("0")),
        ("PATCH", Some("0")),
        ("GET", None),
        ("DELETE", None),
        ("OPTIONS", None),
    ] {
        let heads = app.heads().len();
        // Plain HTTP goes to HTTPS here, so this is HTTP/1.1 over TLS.
        let mut http1 = client.connect(&proxy, "example.com").unwrap();
        assert_eq!(http1.ask(request(&format!("{method} /"), "")).0, 200);
        assert_eq!(http2.status(&fields(method, "/")), Some(200));
        let heads = app.heads().split_off(heads);
        assert_eq!(heads.len(), 2);
        for head in heads {
            assert_eq!(header(&head, "content-length"), length, "{head}");
            assert_eq!(header(&head, "transfer-encoding"), None, "{head}");
        }
    }
}

#[test]
fn pitu_answers_an_expectation_and_the_application_never_sees_it() {
    let app = App::echo("");
    let certificates = Certificates::new("expect");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    for expect in ["100-continue", "100-Continue"] {
        let headers = format!("Content-Length: 3\r\nExpect: {expect}\r\n");
        http1.send(request("POST /", &headers));
        // Exactly one permission, and then the answer.
        assert_eq!(status(&http1.head().unwrap()), 100);
        assert_eq!(http1.ask("abc"), (200, "abc".into()));
    }
    // Without a body there is nothing to wait for.
    let empty = request("GET /", "Expect: 100-continue\r\n");
    assert_eq!(http1.ask(empty).0, 200);

    let mut http2 = Http2::open(&client, &proxy);
    let mut asked = fields("POST", "/");
    asked.push(("expect", "100-continue"));
    let stream = http2.start(&asked);
    // hyper gives no permission over HTTP/2. A client may not wait for it without end.
    let permissions = usize::from(is_own_visitor());
    if permissions == 1 {
        // The body waits for it, or it could arrive first and make it needless.
        assert_eq!(http2.first_status(stream), Some(100));
    }
    http2.send(DATA, END, stream, "abc");
    let answer = http2.answer(stream);
    assert_eq!((answer.status, &answer.body[..]), (Some(200), &b"abc"[..]));
    assert_eq!(answer.heads, permissions + 1, "one permission at most");

    let heads = app.heads();
    assert_eq!(heads.len(), 4);
    for head in heads {
        assert_eq!(header(&head, "expect"), None, "{head}");
    }
}

#[test]
fn an_answer_keeps_its_reason() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 404 Nobody Home\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/"));
    let head = client.head().unwrap();
    assert!(head.starts_with("HTTP/1.1 404 Nobody Home\r\n"), "{head}");
}

#[test]
fn an_interim_answer_stays_behind_and_the_final_one_arrives() {
    let app = App::start(|wire, head| {
        wire.send("HTTP/1.1 100 Continue\r\n\r\n");
        let body = wire.body(head).unwrap().len();
        wire.send("HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\n\r\n");
        // One arrives alone, and one in the same packet as the answer.
        sleep(Duration::from_millis(50));
        wire.send(format!(
            "HTTP/1.1 103 Early Hints\r\nLink: </b.css>; rel=preload\r\n\r\n\
             HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{body}"
        ));
        true
    });
    let certificates = Certificates::new("interim");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 0..2 {
        http1.send(request("POST /", "Content-Length: 3\r\n") + "abc");
        let head = http1.head().unwrap();
        assert_eq!((status(&head), header(&head, "link")), (200, None));
        assert_eq!(http1.body(&head).unwrap(), b"3");

        let stream = http2.start(&fields("POST", "/"));
        http2.send(DATA, END, stream, "abc");
        let answer = http2.answer(stream);
        assert_eq!((answer.status, answer.heads), (Some(200), 1));
        assert_eq!(answer.body, b"3");
    }
    // Interim answers do not speak against the connection.
    assert!(app.connections() <= 2, "{}", app.connections());
}

#[test]
fn every_method_can_have_a_body_in_chunks() {
    let app = App::start(|wire, head| {
        let body = String::from_utf8(wire.body(head).unwrap()).unwrap();
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nX-Got: {body}\r\nContent-Length: 0\r\n\r\n"
        ));
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    for method in ["GET", "HEAD", "POST", "DELETE", "OPTIONS"] {
        let head = request(&format!("{method} /"), "Transfer-Encoding: chunked\r\n");
        client.send(head + "3\r\nabc\r\n0\r\n\r\n");
        let answer = client.head().unwrap();
        assert_eq!(header(&answer, "x-got"), Some("abc"), "{method}");
    }
}

#[test]
fn an_answer_without_a_length_ends_with_its_connection() {
    let app = App::start(|wire, head| {
        let version = if head.starts_with("GET /old") {
            "HTTP/1.0"
        } else {
            "HTTP/1.1"
        };
        wire.send(format!("{version} 200 OK\r\nX-Kept: yes\r\n\r\nabc"));
        sleep(Duration::from_millis(20));
        wire.send("def");
        false
    });
    let certificates = Certificates::new("no-length");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    for (round, path) in ["/new", "/old"].into_iter().enumerate() {
        // The client learns where it ends, and its connection stays open.
        http1.send(get(path));
        let head = http1.head().unwrap();
        assert_eq!(header(&head, "transfer-encoding"), Some("chunked"));
        assert_eq!(header(&head, "x-kept"), Some("yes"));
        assert_eq!(http1.body(&head).unwrap(), b"abcdef");

        let stream = http2.get(&fields("GET", path));
        let answer = http2.answer(stream);
        assert_eq!((answer.status, answer.ended), (Some(200), true));
        assert_eq!(answer.body, b"abcdef");
        assert_eq!(app.connections(), 2 * (round + 1));
    }
}

#[test]
fn a_connection_is_used_again_unless_a_body_may_follow() {
    let app = App::start(|wire, head| {
        let path = head.split(' ').nth(1).unwrap();
        let status = match &path[1..4] {
            "204" => "204 No Content",
            "304" => "304 Not Modified",
            _ => "200 OK",
        };
        let length = match &path[4..] {
            "/open" => "",
            "/nothing" => "Content-Length: 0\r\n",
            "/zeros" => "Content-Length: 00\r\n",
            "/twice" => "Content-Length: 0\r\nContent-Length: 0\r\n",
            _ => "Content-Length: 3\r\n",
        };
        let has_body = head.starts_with("GET /200");
        let body = if has_body { "abc" } else { "" };
        wire.send(format!("HTTP/1.1 {status}\r\n{length}\r\n{body}"));
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    for (first, opened) in [
        ("GET /200", 1),
        ("HEAD /200/nothing", 1),
        ("HEAD /200/zeros", 1),
        ("HEAD /200/twice", 1),
        ("GET /204/open", 1),
        ("GET /304/open", 1),
        ("GET /304/nothing", 1),
        ("GET /304/zeros", 1),
        ("GET /304/twice", 1),
        // Some applications send the body of these answers all the same. Nobody gets
        // the chance to take it for the next answer.
        ("HEAD /200", 5),
        ("HEAD /200/open", 5),
        ("GET /204", 5),
        ("GET /304", 5),
    ] {
        // hyper leaves out the one of a 304.
        let states_length = first.starts_with("HEAD") && !first.ends_with("/open");
        let before = app.connections();
        for _ in 0..5 {
            client.send(request(first, ""));
            let head = client.head().unwrap();
            assert!(
                first.contains(&format!("/{}", status(&head))),
                "{first}: {head}"
            );
            let lengths = head.to_ascii_lowercase().matches("content-length:").count();
            assert!(lengths <= 1, "{first}: {head}");
            assert!(lengths == 1 || !states_length, "{first}: {head}");
            if first == "GET /200" {
                assert_eq!(client.body(&head).unwrap(), b"abc");
            }
        }
        let opened_now = app.connections() - before;
        // The first one of a row can still use the connection of the last row.
        assert!(
            (opened - 1..=opened).contains(&opened_now),
            "{first}: {opened_now}"
        );
    }
}

#[test]
fn both_directions_go_on_when_an_answer_comes_early() {
    // Far more than all buffers on the way.
    const SIZE: usize = 24 << 20;
    let app = App::start(|wire, _| {
        // Answers with a part, and with the rest only after the whole request.
        wire.send(format!("HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\n\r\n"));
        let mut writer = wire.stream().try_clone().unwrap();
        let answer = thread::spawn(move || writer.write_all(&vec![b'a'; SIZE]).is_ok());
        assert!(wire.exactly(SIZE).unwrap().iter().all(|&byte| byte == b'u'));
        answer.join().unwrap()
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    // The client reads nothing until it has sent everything.
    client.send(request("POST /", &format!("Content-Length: {SIZE}\r\n")));
    client.send(vec![b'u'; SIZE]);
    let head = client.head().unwrap();
    assert_eq!(status(&head), 200);
    let body = client.body(&head).unwrap();
    assert!(body.iter().all(|&byte| byte == b'a'));
    drop(client);
    proxy.assert_settles(1);
}

#[test]
fn an_application_gets_the_rest_of_a_request_that_it_answered_early() {
    const SIZE: usize = 4 << 20;
    for answer in ["", "no"] {
        let (done, rest) = channel();
        let app = App::start(move |wire, _| {
            wire.exactly(3).unwrap();
            let length = answer.len();
            wire.send(format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{answer}"
            ));
            done.send(wire.exactly(SIZE).is_ok()).unwrap();
            false
        });
        let proxy = Proxy::start(app.port);
        let mut client = proxy.connect();
        let headers = format!("Content-Length: {}\r\n", SIZE + 3);
        client.send(request("POST /", &headers) + "abc");
        assert_eq!(client.response(), Some((200, answer.into())));
        client.send(vec![b'u'; SIZE]);
        assert!(rest.recv_timeout(PATIENCE).unwrap(), "{answer:?}");
        drop(client);
        proxy.assert_settles(0);
    }
}

#[test]
fn a_websocket_passes_bytes_both_ways_and_only_through_the_own_client() {
    let app = agreeing();
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    // The connection had a request before, and a first message comes right behind.
    assert_eq!(client.ask(request("GET /no", ASK)), (403, "no".into()));
    client.send(request("GET /chat", ASK) + "early");
    let head = client.head().unwrap();
    let asked = app.heads().pop().unwrap();
    assert_eq!(header(&asked, "sec-websocket-version"), Some("13"));
    if !is_own() {
        // hyper's side of Pitu has no WebSockets yet, and refuses what nobody asked for.
        assert_eq!(header(&asked, "upgrade"), None);
        assert_eq!(status(&head), 502);
        return;
    }
    assert_eq!(header(&asked, "upgrade"), Some("websocket"));
    assert_eq!(header(&asked, "connection"), Some("upgrade"));
    assert!(head.starts_with("HTTP/1.1 101 Sure\r\n"), "{head}");
    assert_eq!(header(&head, "upgrade"), Some("websocket"));
    assert_eq!(header(&head, "connection"), Some("upgrade"));
    assert_eq!(header(&head, "sec-websocket-accept"), Some("abc"));
    for name in ["x-private", "content-length", "transfer-encoding"] {
        assert_eq!(header(&head, name), None, "{head}");
    }
    assert_eq!(client.exactly(10).unwrap(), b"helloearly");
    // Not a request any more, whatever it looks like.
    let text = get("/other").replace('q', "");
    client.send(&text);
    assert_eq!(client.exactly(text.len()).unwrap(), text.as_bytes());
    assert_eq!(app.requests(), ["GET /no", "GET /chat"]);
    // It is still the request that started it.
    assert_eq!(proxy.load.requests.count(), 1);
    client.send("q");
    client.assert_closed();
    drop(client);
    proxy.assert_settles(1);

    // What has a body, or asks for something else too, is a normal request.
    for headers in [
        format!("{ASK}Content-Length: 3\r\n"),
        format!("{ASK}Transfer-Encoding: chunked\r\n"),
        ASK.replace("WebSocket\r\n", "h2c\r\n"),
        ASK.replace("WebSocket\r\n", "websocket, h2c\r\n"),
        ASK.replace(", Upgrade", ""),
    ] {
        let mut client = proxy.connect();
        let body = if headers.contains("chunked") {
            "3\r\nabc\r\n0\r\n\r\n"
        } else {
            "abc"
        };
        client.send(request("GET /", &headers) + body);
        assert_eq!(client.response().unwrap().0, 502, "{headers}");
        let asked = app.heads().pop().unwrap();
        assert_eq!(header(&asked, "upgrade"), None, "{asked}");
        assert_eq!(header(&asked, "connection"), None, "{asked}");
    }

    // The client can leave too.
    let mut client = proxy.connect();
    client.send(request("GET /", ASK));
    client.head().unwrap();
    client.stream().shutdown(Shutdown::Write).unwrap();
    assert_eq!(client.exactly(5).unwrap(), b"hello");
    client.assert_closed();
    drop(client);
    proxy.assert_settles(1);
}

#[test]
fn a_large_message_passes_a_websocket_over_tls() {
    if !is_own() {
        return;
    }
    let app = agreeing();
    let certificates = Certificates::new("websocket");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    wire.send(request("GET /", ASK));
    assert_eq!(status(&wire.head().unwrap()), 101);
    assert_eq!(wire.exactly(5).unwrap(), b"hello");
    let message: Vec<u8> = (0..100_000_u32).map(|n| b'a' + (n % 16) as u8).collect();
    wire.send(&message);
    assert_eq!(wire.exactly(message.len()).unwrap(), message);
    wire.send("q");
    // With the goodbye of TLS, or this would be an error.
    assert_eq!(wire.socket_mut().read(&mut [0]).unwrap(), 0);
    drop(wire);
    proxy.assert_settles(0);
}

#[test]
fn only_a_silent_websocket_ends() {
    if !is_own() {
        return;
    }
    let app = agreeing();
    let config = format!(
        "[server]\nidle_seconds = 1\n{}",
        site(app.port, "stream_idle_seconds = 2")
    );
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut client = proxy.connect();
    client.send(request("GET /", ASK));
    client.head().unwrap();
    assert_eq!(client.exactly(5).unwrap(), b"hello");
    let start = Instant::now();
    for _ in 0..6 {
        sleep(SECOND / 2);
        client.send("a");
        assert_eq!(client.exactly(1).unwrap(), b"a");
    }
    let silent = Instant::now();
    client.assert_closed();
    let elapsed = silent.elapsed();
    assert!(start.elapsed() > SECOND * 4);
    assert!((SECOND..SECOND * 5).contains(&elapsed), "{elapsed:?}");
    proxy.assert_settles(0);
}

#[test]
fn a_stop_cuts_an_open_websocket_when_the_time_is_over() {
    if !is_own() {
        return;
    }
    let app = agreeing();
    let proxy = Proxy::with_drain(app.port, SECOND);
    let mut client = proxy.connect();
    client.send(request("GET /", ASK));
    client.head().unwrap();
    assert_eq!(client.exactly(5).unwrap(), b"hello");
    let stopped = proxy.stop();
    client.send("a");
    assert_eq!(client.exactly(1).unwrap(), b"a");
    assert_eq!(stopped.join().unwrap(), 1);
    client.assert_closed();
}

#[test]
fn unused_connections_close_when_nobody_wants_them() {
    let (stays, moves, leaves) = (App::echo(""), App::echo(""), App::echo(""));
    let named = |name: &str, port| format!("[[sites]]\nhost = '{name}'\nport = {port}\n");
    let config = named("stays", stays.port);
    let before = config.clone() + &named("moves", moves.port) + &named("leaves", leaves.port);
    let proxy = Proxy::serve(&before, PATIENCE);
    let ask = |client: &mut Wire, name: &str| {
        let request = format!("GET / HTTP/1.1\r\nHost: {name}\r\n\r\n");
        assert_eq!(client.ask(request).0, 200);
    };
    let mut client = proxy.connect();
    for name in ["moves", "leaves", "stays"] {
        ask(&mut client, name);
    }
    let start = Instant::now();
    let new = App::echo("");
    let path = file("wanted.toml");
    // Another site can get a port that is free now.
    let after = config + &named("moves", new.port) + &named("joins", leaves.port);
    write_config(&path, &after);
    proxy.live.reload(&path).unwrap();
    assert_eq!(proxy.load.upstreams.count(), 3);
    if is_own() {
        // Its own check looks at the configuration as well. hyper's connections to
        // an old release wait for the end of the idle time below.
        eventually("two are not wanted", || proxy.load.upstreams.count() == 1);
        assert!(start.elapsed() < SECOND * 15);
        ask(&mut client, "stays");
        assert_eq!(stays.connections(), 1);
    }
    let start = Instant::now();
    while proxy.load.upstreams.count() > 0 {
        assert!(start.elapsed() < SECOND * 45, "never closed");
        sleep(SECOND / 10);
    }
    assert!(start.elapsed() > SECOND * 20, "{:?}", start.elapsed());
    ask(&mut client, "stays");
    assert_eq!(stays.connections(), 2);
}

fn sites(ports: &[(&str, u16)]) -> String {
    let site = |(name, port)| format!("[[sites]]\nhost = '{name}'\nport = {port}\n");
    ports.iter().copied().map(site).collect()
}

fn ask_site(client: &mut Wire, name: &str) -> u16 {
    client
        .ask(request("GET /", "").replace("example.com", name))
        .0
}

#[test]
fn a_connection_stays_with_its_site_when_two_sites_change_ports() {
    // Which sites the requests on each connection were for.
    let seen = Arc::new(Mutex::new(HashMap::<_, Vec<String>>::new()));
    let (go_on, waits) = channel::<()>();
    let waits = Arc::new(Mutex::new(waits));
    let [first, second] = [(); 2].map(|()| {
        let (seen, waits) = (Arc::clone(&seen), Arc::clone(&waits));
        App::start(move |wire, head| {
            let stream = wire.stream();
            // Two connections to different ports can have the same port at the other end.
            let connection = (stream.local_addr().unwrap(), stream.peer_addr().unwrap());
            let name = header(head, "host").unwrap().to_owned();
            seen.lock()
                .unwrap()
                .entry(connection)
                .or_default()
                .push(name);
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no");
            if head.starts_with("GET /slow") {
                waits.lock().unwrap().recv_timeout(PATIENCE).unwrap();
            }
            wire.send("k");
            true
        })
    });
    let before = sites(&[("one", first.port), ("two", second.port)]);
    let proxy = Proxy::on_cores(1, &before, PATIENCE);
    let (mut client, mut slow) = (proxy.connect(), proxy.connect());
    for name in ["one", "two"] {
        assert_eq!(ask_site(&mut client, name), 200);
    }
    // This answer is on its way during the reload, and `one` needs a new connection.
    slow.send(request("GET /slow", "").replace("example.com", "one"));
    let head = slow.head().unwrap();
    assert_eq!(status(&head), 200);
    assert_eq!(ask_site(&mut client, "one"), 200);
    assert_eq!(first.connections(), 2);

    let path = file("changed.toml");
    write_config(&path, &sites(&[("two", first.port), ("one", second.port)]));
    proxy.live.reload(&path).unwrap();
    for name in ["one", "two"] {
        assert_eq!(ask_site(&mut client, name), 200);
    }
    go_on.send(()).unwrap();
    assert_eq!(slow.body(&head).unwrap(), b"ok");
    drop(slow);
    eventually("the slow answer ends", || {
        proxy.load.connections.count() == 1
    });
    for _ in 0..3 {
        for name in ["one", "two"] {
            assert_eq!(ask_site(&mut client, name), 200);
        }
    }
    for names in seen.lock().unwrap().values() {
        assert!(names.iter().all(|name| *name == names[0]), "{names:?}");
    }
    // Those from before the reload, and one for each site after it.
    assert_eq!((first.connections(), second.connections()), (3, 2));
}

#[test]
fn a_reload_that_changes_nothing_for_a_site_keeps_its_connection() {
    let (app, other) = (App::echo(""), App::echo(""));
    let proxy = Proxy::on_cores(1, &sites(&[("one", app.port)]), PATIENCE);
    let mut client = proxy.connect();
    let path = file("kept.toml");
    for revision in [
        sites(&[("one", app.port)]),
        // It is not the first one any more.
        sites(&[("two", other.port), ("one", app.port)]),
        sites(&[("one", app.port)]) + "aliases = ['alias']\nlimits = { connect_seconds = 1 }\n",
        // Its name changes, and it is the same site.
        sites(&[("new", app.port)]) + "id = 'one'\n",
    ] {
        let name = if revision.contains("'new'") {
            "new"
        } else {
            "one"
        };
        write_config(&path, &revision);
        proxy.live.reload(&path).unwrap();
        assert_eq!(ask_site(&mut client, name), 200);
        assert_eq!(app.connections(), 1);
    }
}

#[test]
fn a_request_that_waits_for_its_application_never_reaches_another_site() {
    // The other site can also keep its last release, because its new public folder is missing.
    for (is_given_away, keeps_release) in [(true, false), (true, true), (false, false)] {
        let port = free_port();
        let elsewhere = App::echo("");
        let last_release = App::echo("");
        let limits = "limits = { restart_wait_seconds = 10 }\n";
        let folder = file("release");
        std::fs::create_dir_all(&folder).unwrap();
        let public = |folder: &Path| {
            let line = keeps_release.then(|| format!("public = {folder:?}\n"));
            line.unwrap_or_default()
        };
        let one = sites(&[("one", port)]) + limits;
        let first = one + &sites(&[("two", last_release.port)]) + &public(&folder);
        let proxy = Proxy::on_cores(1, &first, PATIENCE);
        let mut client = proxy.connect();
        client.send(request("GET /", "").replace("example.com", "one"));
        eventually("the request waits", || proxy.load.waiting.count() == 1);

        // Its site moves, and another site can get the port.
        let next = if is_given_away { port } else { elsewhere.port };
        let path = file("given.toml");
        let next = sites(&[("one", elsewhere.port), ("two", next)]);
        write_config(&path, &(next + &public(&folder.join("missing"))));
        proxy.live.reload(&path).unwrap();
        let problems = proxy.live.current().folders().problems().len();
        assert_eq!(problems, usize::from(keeps_release));
        let app = App::echo_on(port, "");
        let (status, _) = client.response().unwrap();
        assert_eq!(
            (status, app.heads().len()),
            if is_given_away { (502, 0) } else { (200, 1) }
        );
        assert_eq!(ask_site(&mut client, "one"), 200);
        assert_eq!(elsewhere.heads().len(), 1);
    }
}

#[test]
fn a_late_body_is_never_the_answer_to_the_next_request() {
    // Sends the body of an answer that has none as soon as the next request comes.
    for (first, head) in [
        ("HEAD /", "200 OK\r\n"),
        ("HEAD /", "200 OK\r\nContent-Length: 40\r\n"),
        ("HEAD /", "200 OK\r\nTransfer-Encoding: chunked\r\n"),
        ("GET /empty", "304 Not Modified\r\nContent-Length: 40\r\n"),
        (
            "GET /empty",
            "304 Not Modified\r\nTransfer-Encoding: chunked\r\n",
        ),
        ("GET /empty", "204 No Content\r\nContent-Length: 40\r\n"),
    ] {
        let late = Arc::new(Mutex::new(HashSet::new()));
        let app = App::start(move |wire, asked| {
            let connection = wire.stream().peer_addr().unwrap();
            if late.lock().unwrap().remove(&connection) {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nlate");
            }
            if asked.starts_with("GET /next") {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnext");
            } else {
                late.lock().unwrap().insert(connection);
                wire.send(format!("HTTP/1.1 {head}\r\n"));
            }
            true
        });
        let proxy = Proxy::on_cores(1, &site(app.port, ""), PATIENCE);
        let mut client = proxy.connect();
        client.send(request(first, ""));
        let expected: u16 = head[..3].parse().unwrap();
        assert_eq!(status(&client.head().unwrap()), expected, "{first} {head}");
        let answer = client.ask(request("GET /next", ""));
        assert_eq!(answer, (200, "next".into()), "{first} {head}");
        assert_eq!(app.connections(), 2, "{first} {head}");
    }
}

#[test]
fn a_reload_changes_the_client_without_losing_a_request() {
    let app = App::beside_bystanders(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let proxy = Proxy::start(app.port);
    let bystander = Bystander::start(&proxy);
    let mut client = proxy.connect();
    let path = file("client.toml");
    // Only one of them passes a request for a WebSocket on.
    let is_used = |client: &mut Wire| {
        assert_eq!(client.ask(request("GET /", ASK)).0, 200);
        header(&app.heads().pop().unwrap(), "upgrade").is_some()
    };
    for round in 0..6 {
        let own = round % 2 == 0;
        let name = if own { "pitu-http" } else { "hyper" };
        let server = format!("[server]\napplication_client = '{name}'\n");
        std::fs::write(&path, server + &site(app.port, "")).unwrap();
        proxy.live.reload(&path).unwrap();
        assert_eq!(is_used(&mut client), own);
    }
    bystander.assert_served();
}

#[test]
fn a_get_can_have_a_body_between_two_empty_requests() {
    let app = App::echo("");
    let certificates = Certificates::new("get-body");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    for (headers, data, expected) in [
        ("", "", ""),
        ("Content-Length: 3\r\n", "abc", "abc"),
        ("Transfer-Encoding: chunked\r\n", "0\r\n\r\n", ""),
        ("", "", ""),
    ] {
        let get = request("GET /", headers);
        assert_eq!(http1.ask(get + data), (200, expected.into()));
    }
    let mut http2 = Http2::open(&client, &proxy);
    let get = fields("GET", "/");
    assert_eq!(http2.status(&get), Some(200));
    for data in ["abc", ""] {
        let stream = http2.start(&get);
        http2.send(DATA, END, stream, data);
        let answer = http2.answer(stream);
        assert_eq!(answer.status, Some(200));
        assert_eq!(answer.body, data.as_bytes());
    }
    assert_eq!(http2.status(&get), Some(200));
}
