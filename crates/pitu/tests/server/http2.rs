//! HTTP/2: the same requests are refused as over HTTP/1.1, and the same limits
//! hold.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::channel;
use std::thread::sleep;
use std::time::{Duration, Instant};

use pitu::streams::{BUFFER, MOST_CANCELLED, MOST_OPEN};

use crate::frames::{
    CANCEL, CONTINUATION, DATA, END, END_HEADERS, HEADERS, Http2, PING, PROTOCOL_ERROR,
    REFUSED_STREAM, RESET, WINDOW, block, fields, frame,
};
use crate::secure::{Certificates, Client};
use crate::support::{
    App, Bystander, PATIENCE, Proxy, Wire, eventually, free_port, header, is_closed, is_own_visitor, site,
    write_config,
};

mod pace;

const SECOND: Duration = Duration::from_secs(1);

fn serve(test: &str, config: &str) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(config, certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

fn ok(wire: &mut Wire) {
    wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
}

#[test]
fn requests_on_one_connection_are_answered_apart() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        let Ok(body) = wire.body(head) else {
            return false;
        };
        if head.starts_with("GET /slow") {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        let length = body.len();
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nConnection: keep-alive, x-private\r\nX-Private: 1\r\n\
             Content-Length: {length}\r\n\r\n"
        ));
        wire.send(body);
        true
    });
    let (proxy, client, _certificates) = serve("apart", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let slow = http2.get(&fields("GET", "/slow"));
    let post = http2.start(&fields("POST", "/a%20b?c=d"));
    http2.send(DATA, 0, post, "one, ");
    http2.send(DATA, END, post, "two");
    let answer = http2.answer(post);
    assert_eq!((answer.status, answer.ended), (Some(200), true));
    assert_eq!(answer.body, b"one, two");
    assert_eq!(http2.answers.get(&slow), None);
    release.send(()).unwrap();
    assert_eq!(http2.answer(slow).status, Some(200));

    let heads = app.heads();
    let head = heads.iter().find(|head| head.starts_with("POST")).unwrap();
    assert!(head.starts_with("POST /a%20b?c=d HTTP/1.1\r\n"), "{head}");
    let own = proxy.https.unwrap().port().to_string();
    for (name, value) in [
        ("host", Some("example.com")),
        ("x-forwarded-for", Some("127.0.0.1")),
        ("x-forwarded-host", Some("example.com")),
        ("x-forwarded-port", Some(&*own)),
        ("x-forwarded-proto", Some("https")),
        ("connection", None),
    ] {
        assert_eq!(header(head, name), value, "{name} in {head}");
    }
    // What the server promises to accept.
    assert_eq!(http2.settings[&3], MOST_OPEN);
    assert_eq!(http2.settings[&4], BUFFER);
    assert_eq!(http2.settings[&6], 32 << 10);
    drop(http2);
    proxy.assert_settles(2);
}

/// How a request ends: with a status, or with a reset or the end of the
/// connection before Pitu sees it.
#[derive(Debug, PartialEq, Eq)]
enum End {
    Status(u16),
    Broken,
}
use End::{Broken, Status};

#[test]
#[expect(clippy::too_many_lines, reason = "one table")]
fn hostile_requests_end_as_they_do_over_http1() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("hostile", &site(app.port, "body_mib = 1"));
    let method = (":method", "GET");
    let scheme = (":scheme", "https");
    let name = (":authority", "example.com");
    let path = (":path", "/");
    let whole = [method, scheme, name, path];
    let with = |more: &[(&'static str, &'static str)]| [&whole[..], more].concat();
    let many = |count: usize| [whole.to_vec(), vec![("a", "1"); count]].concat();
    for (what, fields, end) in [
        ("a plain request", whole.to_vec(), Status(200)),
        // The host.
        ("no host", vec![method, scheme, path], Status(400)),
        (
            "only a Host header",
            vec![method, scheme, path, ("host", "example.com")],
            Status(200),
        ),
        (
            "the same host twice",
            with(&[("host", "EXAMPLE.com.")]),
            Status(200),
        ),
        (
            "two different hosts",
            with(&[("host", "www.example.com")]),
            Status(400),
        ),
        (
            "two Host headers",
            with(&[("host", "example.com"), ("host", "example.com")]),
            Status(400),
        ),
        (
            "a host that is not ours",
            vec![method, scheme, (":authority", "example.net"), path],
            Status(421),
        ),
        (
            "a host with a user",
            vec![method, scheme, (":authority", "a@example.com"), path],
            Status(400),
        ),
        (
            "a host with a path",
            vec![method, scheme, path, ("host", "example.com/a")],
            Status(400),
        ),
        (
            "a redirect",
            vec![method, scheme, (":authority", "www.example.com"), path],
            Status(308),
        ),
        // The other pseudo-headers.
        (
            "another scheme",
            vec![method, (":scheme", "ftp"), name, path],
            Status(400),
        ),
        (
            "another scheme and only a Host header",
            vec![method, (":scheme", "ftp"), path, ("host", "example.com")],
            if is_own_visitor() {
                Broken
            } else {
                // The h2 crate drops the scheme before Pitu sees the request.
                Status(200)
            },
        ),
        (
            "a scheme without TLS",
            vec![method, (":scheme", "http"), name, path],
            Status(200),
        ),
        (
            "the whole server",
            vec![(":method", "OPTIONS"), scheme, name, (":path", "*")],
            Status(200),
        ),
        (
            "the whole server for GET",
            vec![method, scheme, name, (":path", "*")],
            // RFC 9113, section 8.1.1, wants a reset and allows an answer before it.
            if is_own_visitor() {
                Broken
            } else {
                Status(400)
            },
        ),
        (
            "a tunnel",
            vec![(":method", "CONNECT"), (":authority", "example.com:443")],
            Status(501),
        ),
        (
            "a WebSocket",
            vec![
                (":method", "CONNECT"),
                (":protocol", "websocket"),
                scheme,
                name,
                path,
            ],
            Broken,
        ),
        ("no method", vec![scheme, name, path], Broken),
        ("no scheme", vec![method, name, path], Broken),
        ("no path", vec![method, scheme, name], Broken),
        (
            "an empty path",
            vec![method, scheme, name, (":path", "")],
            Broken,
        ),
        ("two paths", with(&[(":path", "/a")]), Broken),
        ("two hosts", with(&[(":authority", "example.com")]), Broken),
        ("a status", with(&[(":status", "200")]), Broken),
        ("an unknown pseudo-header", with(&[(":a", "1")]), Broken),
        (
            "a pseudo-header after a header",
            vec![method, scheme, name, ("a", "1"), path],
            Broken,
        ),
        // Headers of a single connection.
        ("connection", with(&[("connection", "close")]), Broken),
        ("connection: host", with(&[("connection", "host")]), Broken),
        ("keep-alive", with(&[("keep-alive", "timeout=5")]), Broken),
        (
            "proxy-connection",
            with(&[("proxy-connection", "close")]),
            Broken,
        ),
        ("upgrade", with(&[("upgrade", "websocket")]), Broken),
        (
            "transfer-encoding",
            with(&[("transfer-encoding", "chunked")]),
            Broken,
        ),
        ("te: gzip", with(&[("te", "gzip")]), Broken),
        ("te: trailers", with(&[("te", "trailers")]), Status(200)),
        // Lengths. The request ends with its headers.
        (
            "a length without a body",
            with(&[("content-length", "5")]),
            Broken,
        ),
        (
            "two lengths",
            with(&[("content-length", "0"), ("content-length", "5")]),
            Broken,
        ),
        (
            "a length with a sign",
            with(&[("content-length", "+0")]),
            Broken,
        ),
        // Text that would mean something else in HTTP/1.1.
        ("an upper-case name", with(&[("A", "1")]), Broken),
        ("a name with a space", with(&[("a b", "1")]), Broken),
        ("a name with a colon", with(&[("a:b", "1")]), Broken),
        (
            "a line break in a value",
            with(&[("a", "1\r\nhost: example.net")]),
            Broken,
        ),
        ("a zero in a value", with(&[("a", "1\0")]), Broken),
        (
            "a line break in the path",
            vec![
                method,
                scheme,
                name,
                (":path", "/ HTTP/1.1\r\nhost: example.net\r\n\r\n"),
            ],
            Broken,
        ),
        // Size. Pitu counts the host, which HTTP/1.1 sends as a header.
        ("100 headers", many(100), Status(200)),
        ("101 headers", many(101), Status(431)),
    ] {
        let before = app.requests().len();
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.get(&fields);
        let answer = http2.answer(stream);
        match end {
            Status(status) => assert_eq!(answer.status, Some(status), "{what}"),
            Broken => {
                assert_eq!(answer.status, None, "{what}");
                let lost = answer.reset.is_none() && http2.leaving.is_some();
                let reset = answer.reset == Some(PROTOCOL_ERROR);
                assert!(reset || lost, "{what}: {answer:?}");
            }
        }
        // Only what was accepted reaches the application.
        let forwarded = app.requests().len() - before;
        assert_eq!(forwarded, usize::from(end == Status(200)), "{what}");
        if http2.leaving.is_none() {
            // A refusal is about one request. The connection goes on.
            assert_eq!(http2.answer(stream), answer);
            let next = http2.get(&whole);
            assert_eq!(http2.answer(next).status, Some(200), "after {what}");
        }
    }
    for head in app.heads() {
        for name in ["te", "a b", "connection", "transfer-encoding"] {
            assert_eq!(header(&head, name), None, "{head}");
        }
    }
    proxy.assert_settles(2);
}

#[test]
fn a_connection_serves_the_names_of_its_certificate_only() {
    let app = App::echo("");
    let certificates = Certificates::new("coalesced");
    // Browsers use one connection for every name in the certificate.
    let all = ["example.com", "www.example.com", "shop.example.com"];
    let client = certificates.issue("example.com", &all);
    let config = site(app.port, "")
        + &format!(
            "[[sites]]\nhost = 'shop.example.com'\nport = {}\n",
            app.port
        );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let ask = |name| {
        let mut http2 = Http2::open(&client, &proxy);
        let mut fields = fields("GET", "/");
        fields[2].1 = name;
        let status = http2.status(&fields);
        // The connection is still good for its own names.
        assert_eq!(http2.status(&self::fields("GET", "/")), Some(200));
        status
    };
    assert_eq!(ask("example.com"), Some(200));
    assert_eq!(ask("www.example.com"), Some(308));
    // 421 tells a browser to open another connection.
    assert_eq!(ask("shop.example.com"), Some(421));
}

#[test]
fn trailers_and_split_cookies_arrive_as_over_http1() {
    let app = App::start(|wire, head| {
        let _ = wire.body(head);
        wire.send(
            "HTTP/1.1 200 OK\r\nTrailer: x-late\r\nTransfer-Encoding: chunked\r\n\r\n\
             2\r\nok\r\n0\r\nX-Late: 1\r\n\r\n",
        );
        // The next request must not find the end of this one.
        true
    });
    let (proxy, client, _certificates) = serve("trailers", &site(app.port, ""));
    let mut request = fields("POST", "/");
    request.extend([("cookie", "a=1"), ("cookie", "b=2"), ("te", "trailers")]);
    for trailers in [
        &[("x-late", "1")][..],
        &[("host", "example.net"), ("content-length", "0")],
        &[("x-forwarded-for", "203.0.113.9"), ("cookie", "c=3")],
    ] {
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.start(&request);
        http2.send(DATA, 0, stream, "abc");
        http2.send(HEADERS, END_HEADERS | END, stream, block(trailers));
        let answer = http2.answer(stream);
        assert_eq!(answer.status, Some(200), "{trailers:?}");
        assert_eq!(answer.body, b"ok");
        assert_eq!(answer.heads, 1, "trailers reached the client");
        let head = app.heads().pop().unwrap();
        assert_eq!(header(&head, "host"), Some("example.com"));
        assert_eq!(header(&head, "cookie"), Some("a=1; b=2"));
        assert_eq!(header(&head, "x-forwarded-for"), Some("127.0.0.1"));
        assert_eq!(header(&head, "x-late"), None);
        assert_eq!(header(&head, "te"), None);
    }
    // Pseudo-headers have no place there.
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.start(&request);
    let late = block(&[(":path", "/other")]);
    http2.send(HEADERS, END_HEADERS | END, stream, late);
    let answer = http2.answer(stream);
    assert!(answer.status.is_none() || !app.requests().contains(&"POST /other".into()));
}

#[test]
fn lengths_and_sizes_of_bodies_hold() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("bodies", &site(app.port, "body_mib = 1"));
    let post = |length: Option<&str>, parts: usize| {
        let mut http2 = Http2::open(&client, &proxy);
        let mut request = fields("POST", "/");
        request.extend(length.map(|length| ("content-length", length)));
        let stream = http2.start(&request);
        http2.upload(stream, &vec![b'a'; parts << 14]);
        if parts > 0 && !http2.answers.contains_key(&stream) {
            let _ = http2.try_send(DATA, END, stream, "");
        }
        http2.answer(stream)
    };
    let answer = post(Some("32768"), 2);
    assert_eq!((answer.status, answer.body.len()), (Some(200), 32768));
    // Refused at once, without the body.
    assert_eq!(post(Some("1048577"), 0).status, Some(413));
    assert_eq!(app.requests().len(), 1);
    // Without a length, the bytes count.
    assert_eq!(post(None, 65).status, Some(413));
    // A length that is not true.
    for (length, parts) in [("5", 1), ("100000", 1)] {
        let answer = post(Some(length), parts);
        assert_ne!(answer.status, Some(200), "{length}: {answer:?}");
    }
    proxy.assert_settles(2);
}

#[test]
fn a_body_above_the_limit_never_looks_complete() {
    let (tell, told) = channel();
    let tell = Mutex::new(tell);
    let app = App::start(move |wire, head| {
        // `None` stands for a body that ended too early.
        let length = wire.body(head).ok().map(|body| body.len());
        tell.lock().unwrap().send(length).unwrap();
        if length.is_some() {
            ok(wire);
        }
        length.is_some()
    });
    let (proxy, client, _certificates) = serve("cut-short", &site(app.port, "body_mib = 1"));
    let mut found = Vec::new();
    for together in [true, false] {
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.start(&fields("POST", "/"));
        http2.upload(stream, &vec![b'a'; (1 << 20) - 1_000]);
        // The application has all of that, so the windows are open again.
        sleep(SECOND / 2);
        // The first one reaches the limit, and the second one is a byte too much.
        let last = frame(DATA, 0, stream, &[b'a'; 1_000]);
        let over = frame(DATA, END, stream, b"a");
        if together {
            http2.wire.send([last, over].concat());
        } else {
            http2.wire.send(last);
            sleep(SECOND / 2);
            http2.wire.send(over);
        }
        let status = http2.answer(stream).status;
        // The visitor can have the answer before the application notices the end.
        found.push((together, status, told.recv_timeout(PATIENCE).unwrap()));
    }
    // The status, and the length of a body that the application took for complete.
    let expected = [(true, Some(413), None), (false, Some(413), None)];
    assert_eq!(found, expected);
}

#[test]
fn a_connection_has_a_limited_number_of_open_requests() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        let _ = released.lock().unwrap().recv_timeout(PATIENCE);
        ok(wire);
        true
    });
    let (proxy, client, _certificates) = serve("open", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let most = usize::try_from(MOST_OPEN).unwrap();
    let streams: Vec<_> = (0..=most).map(|_| http2.get(&fields("GET", "/"))).collect();
    let extra = http2.answer(streams[most]);
    assert_eq!(extra.reset, Some(REFUSED_STREAM));
    eventually("the others are open", || {
        proxy.load.requests.count() == most
    });
    (0..most).for_each(|_| release.send(()).unwrap());
    for &stream in &streams[..most] {
        assert_eq!(http2.answer(stream).status, Some(200));
    }
    drop(http2);
    proxy.assert_settles(most);
}

#[test]
fn requests_of_all_connections_share_one_cap() {
    let app = App::start(|wire, _| {
        wire.assert_closed();
        false
    });
    let config = format!("[server]\nmax_connections = 3\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("shared-cap", &config);
    let mut first = Http2::open(&client, &proxy);
    let mut second = Http2::open(&client, &proxy);
    let open: Vec<_> = (0..3).map(|_| first.get(&fields("GET", "/"))).collect();
    eventually("three are open", || proxy.load.requests.count() == 3);
    assert_eq!(second.status(&fields("GET", "/")), Some(503));
    proxy.assert_log(&[
        "No room for another connection or request: max_connections is 3",
    ]);
    // One that the client gives up makes room, and ends for the application.
    first.send(RESET, 0, open[0], CANCEL.to_be_bytes());
    eventually("one is given back", || {
        proxy.load.requests.count() == 2 && proxy.load.upstreams.count() == 2
    });
    drop((first, second));
    proxy.assert_settles(0);
}

#[test]
fn an_answer_keeps_its_place_until_the_visitor_took_it() {
    let app = App::start(|wire, head| {
        let size = head.split(' ').nth(1).unwrap()[1..].parse().unwrap();
        let start = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n");
        wire.send([start.into_bytes(), vec![b'a'; size]].concat());
        true
    });
    let config = format!("[server]\nmax_connections = 2\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("places", &config);
    // Pitu has all of the small ones long before the visitor takes them.
    for path in ["/2", "/2000", "/16000", "/60000"] {
        for end in ["is taken", "is reset", "loses its connection"] {
            let what = format!("{path} {end}");
            // The visitor allows one byte of each answer.
            let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1)]);
            http2.settle();
            http2.allow(0, 1 << 20);
            let open = [(); 2].map(|()| {
                let stream = http2.get(&fields("GET", path));
                assert_eq!(http2.first_status(stream), Some(200), "{what}");
                stream
            });
            // Enough for Pitu to read all that it wants.
            sleep(SECOND / 5);
            assert_eq!(proxy.load.requests.count(), 2, "{what}");
            let refused = http2.get(&fields("GET", path));
            assert_eq!(http2.first_status(refused), Some(503), "{what}");
            http2.allow(refused, 1_000);
            assert!(http2.answer(refused).ended, "{what}");
            let size = path[1..].parse().unwrap();
            match end {
                "is taken" => {
                    for stream in open {
                        http2.allow(stream, 1 << 20);
                        let answer = http2.answer(stream);
                        assert_eq!((answer.body.len(), answer.ended), (size, true), "{what}");
                    }
                }
                "is reset" => {
                    for stream in open {
                        http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
                    }
                }
                _ => {
                    drop(http2);
                    eventually(&what, || proxy.load.requests.count() == 0);
                    continue;
                }
            }
            eventually(&what, || proxy.load.requests.count() == 0);
            // The connection goes on, and both places are free again.
            for _ in 0..2 {
                let stream = http2.get(&fields("GET", path));
                assert_eq!(http2.first_status(stream), Some(200), "after {what}");
            }
            // The next round needs both places.
            drop(http2);
            eventually(&what, || proxy.load.requests.count() == 0);
        }
    }
    proxy.assert_settles(2);
}

#[test]
fn an_answer_that_waits_for_its_visitor_holds_no_connection_to_the_application() {
    let app = App::echo("a small page");
    let (proxy, client, _certificates) = serve("passed-on", &site(app.port, ""));
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1)]);
    for count in 1..=5 {
        let stream = http2.get(&fields("GET", "/"));
        assert_eq!(http2.first_status(stream), Some(200));
        sleep(SECOND / 5);
        assert_eq!(proxy.load.requests.count(), count);
        assert_eq!(app.connections(), 1);
    }
    drop(http2);
    proxy.assert_settles(1);
}

/// Whether the visitor takes it at once, or late, or never.
#[test]
fn an_answer_that_breaks_off_has_one_line() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
        false
    });
    let line = format!(
        "Site example.com: an answer of the application on port {} broke off in the middle",
        app.port
    );
    for (window, takes) in [(1 << 16, true), (1, true), (1, false)] {
        let (proxy, client, _certificates) = serve("breaks-off", &site(app.port, ""));
        let mut http2 = Http2::with_settings(&client, &proxy, &[(4, window)]);
        let stream = http2.get(&fields("GET", "/"));
        assert_eq!(http2.first_status(stream), Some(200));
        // Pitu may read the rest only when some of it left.
        http2.allow(stream, 1);
        sleep(SECOND / 5);
        if takes {
            http2.allow(stream, 100);
            assert!(!http2.answer(stream).ended);
        }
        drop(http2);
        proxy.assert_settles(0);
        let log = proxy.log_after_the_end();
        assert!(log.len() <= 1 && log.iter().all(|found| *found == line), "{log:?}");
        assert!(!takes || log.len() == 1, "{window}");
    }
}

#[test]
fn requests_one_after_the_other_need_one_place() {
    let app = App::echo("");
    let config = format!("[server]\nmax_connections = 1\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("one-place", &config);
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 0..200 {
        assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    }
    drop(http2);
    proxy.assert_settles(1);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    for _ in 0..200 {
        assert_eq!(wire.ask("GET / HTTP/1.1\r\nHost: example.com\r\n\r\n").0, 200);
    }
}

#[test]
fn heads_that_are_too_large_or_too_slow_are_refused() {
    let app = App::echo("");
    let config = format!(
        "[server]\nheader_kib = 8\nheader_seconds = 1\n{}",
        site(app.port, "")
    );
    let (proxy, client, _certificates) = serve("heads", &config);
    let ask = |size: usize| {
        let filler = "a".repeat(size);
        let mut request = fields("GET", "/");
        request.push(("x-large", &filler));
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.get(&request);
        http2.answer(stream).status
    };
    assert_eq!(ask(7_800), Some(200));
    assert_eq!(ask(8_300), Some(431));
    assert_eq!(app.requests().len(), 1);

    // A head without an end costs neither memory nor time. For a moment, Pitu
    // reads and ignores the rest, so that the client can see why.
    let start = Instant::now();
    let mut http2 = Http2::open(&client, &proxy);
    http2.settle();
    http2.send(HEADERS, 0, 1, block(&fields("GET", "/")));
    let more = block(&[("x-more", &"a".repeat(1_000))]);
    while http2.try_send(CONTINUATION, 0, 1, &more).is_ok() {
        assert!(start.elapsed() < SECOND * 15, "still reading");
        sleep(Duration::from_millis(1));
    }
    assert_eq!(app.requests().len(), 1);

    for used in [false, true] {
        let mut http2 = Http2::open(&client, &proxy);
        http2.settle();
        if used {
            assert_eq!(http2.status(&fields("GET", "/")), Some(200));
        }
        let start = Instant::now();
        let stream = if used { 3 } else { 1 };
        http2.send(HEADERS, 0, stream, block(&fields("GET", "/slow")));
        http2.read_to_end();
        let elapsed = start.elapsed();
        assert!((SECOND / 2..SECOND * 10).contains(&elapsed), "{elapsed:?}");
        assert!(http2.leaving.is_some());
    }
    assert!(!app.requests().contains(&"GET /slow".into()));
    proxy.assert_settles(2);
}

#[test]
fn a_connection_without_an_open_request_is_closed() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        ok(wire);
        true
    });
    let config = format!("[server]\nidle_seconds = 1\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("unused", &config);
    // Before the time of Pitu begins, so that a pause of the machine only makes it longer.
    let start = Instant::now();
    let mut unused = Http2::open(&client, &proxy);
    let mut busy = Http2::open(&client, &proxy);
    let stream = busy.get(&fields("GET", "/"));
    // Frames without a request do not count as use.
    while unused.leaving.is_none() {
        assert!(start.elapsed() < SECOND * 15, "still open");
        unused.send(PING, 0, 0, [0; 8]);
        assert!(unused.is_answered());
        sleep(SECOND / 10);
    }
    unused.read_to_end();
    let elapsed = start.elapsed();
    assert!(elapsed > SECOND / 2, "{elapsed:?}");
    assert_eq!(unused.leaving, Some(0));
    // Pitu gives the client a moment to close its side too.
    let start = Instant::now();
    while proxy.load.connections.count() > 1 {
        assert!(start.elapsed() < SECOND * 4, "still counted");
        sleep(SECOND / 50);
    }
    // An open request keeps its connection, however long it takes.
    assert_eq!(proxy.load.connections.count(), 1);
    let start = Instant::now();
    release.send(()).unwrap();
    assert_eq!(busy.answer(stream).status, Some(200));
    busy.read_to_end();
    assert!((SECOND / 2..SECOND * 10).contains(&start.elapsed()));
    proxy.assert_settles(2);
}

#[test]
fn a_silent_response_is_cut_off_and_the_others_go_on() {
    let app = App::start(|wire, head| {
        if head.starts_with("GET /silent") {
            wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n");
            wire.assert_closed();
            return false;
        }
        if head.starts_with("GET /broken") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        for _ in 0..8 {
            sleep(SECOND / 2);
            wire.send("3\r\nabc\r\n");
        }
        wire.send("0\r\n\r\n");
        true
    });
    let (proxy, client, _certificates) =
        serve("silent", &site(app.port, "stream_idle_seconds = 2"));
    let mut http2 = Http2::open(&client, &proxy);
    let events = http2.get(&fields("GET", "/events"));
    let silent = http2.get(&fields("GET", "/silent"));
    let broken = http2.get(&fields("GET", "/broken"));
    // The parts of a response arrive, and it never looks complete.
    for stream in [broken, silent] {
        let answer = http2.answer(stream);
        assert_eq!((answer.status, answer.ended), (Some(200), false));
        assert_eq!(answer.body, b"abc");
        assert!(answer.reset.is_some());
    }
    let answer = http2.answer(events);
    assert_eq!((answer.body.len(), answer.ended), (24, true));
    drop(http2);
    proxy.assert_settles(1);
}

#[test]
fn a_silent_upload_is_cut_off_and_the_others_go_on() {
    // The rate is not a setting, so this test takes as long as the grace.
    let app = App::echo("");
    let config = format!("[server]\nidle_seconds = 1\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("upload", &config);
    let mut http2 = Http2::open(&client, &proxy);
    http2.wire = http2.wire.patient(SECOND * 60);
    let start = Instant::now();
    let silent = http2.start(&fields("POST", "/"));
    http2.send(DATA, 0, silent, "abc");
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let answer = http2.answer(silent);
    assert_eq!(answer.status, Some(408));
    let elapsed = start.elapsed();
    assert!((SECOND * 19..SECOND * 40).contains(&elapsed), "{elapsed:?}");
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    drop(http2);
    proxy.assert_settles(2);
}

#[test]
fn a_connection_to_an_application_that_stops_reading_ends_with_the_stream() {
    let (finish, finished) = channel::<()>();
    let finished = Mutex::new(finished);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET") {
            ok(wire);
            return true;
        }
        let _ = finished.lock().unwrap().recv();
        false
    });
    let (proxy, client, _certificates) = serve("stuck", &site(app.port, "stream_idle_seconds = 2"));
    let body = vec![b'a'; 60 << 20];
    let mut http2 = Http2::open(&client, &proxy);
    let stuck = http2.start(&fields("POST", "/"));
    http2.upload(stuck, &body);
    assert_eq!(http2.answer(stuck).status, Some(504));
    // The client is still there, and so is its connection.
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    eventually("only the connection that answered is left", || {
        proxy.load.upstreams.count() == 1
    });
    drop(http2);
    proxy.assert_settles(1);
    drop(finish);
}

#[test]
fn a_client_that_does_not_read_stops_the_application() {
    const LARGE: usize = 256 << 20;
    let app = App::start(|wire, head| {
        if head.starts_with("GET /small") {
            ok(wire);
            return true;
        }
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {LARGE}\r\n\r\n"
        ));
        wire.stream().set_write_timeout(Some(SECOND)).unwrap();
        let block = vec![b'a'; 1 << 20];
        let sent = (0..LARGE >> 20).take_while(|_| wire.stream().write_all(&block).is_ok());
        // Socket buffers take some megabytes. Pitu must not take the rest.
        assert!(sent.count() < 64, "a response went into memory");
        false
    });
    let (proxy, client, _certificates) = serve("unread", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let large = http2.get(&fields("GET", "/large"));
    while http2.answers.entry(large).or_default().body.len() < 65_535 {
        http2.frame().unwrap();
    }
    // Its window is empty. A request with another window still works.
    http2.allow(0, 1 << 20);
    assert_eq!(http2.status(&fields("GET", "/small")), Some(200));
    let answer = http2.answer(large);
    assert_eq!((answer.body.len(), answer.ended), (65_535, false));
}

#[test]
fn a_client_that_takes_nothing_is_cut_off_and_the_others_go_on() {
    let app = App::start(|wire, head| {
        if head.starts_with("GET /small") {
            ok(wire);
            return true;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10000000\r\n\r\n");
        // It ends with an error when Pitu closes the connection.
        while wire.stream().write_all(&[b'a'; 10_000]).is_ok() {}
        false
    });
    let (proxy, client, _certificates) =
        serve("untaken", &site(app.port, "stream_idle_seconds = 2"));
    let mut http2 = Http2::open(&client, &proxy);
    let start = Instant::now();
    let large = http2.get(&fields("GET", "/large"));
    let answer = http2.answer(large);
    assert_eq!((answer.body.len(), answer.ended), (65_535, false));
    assert_eq!(answer.reset, Some(CANCEL));
    let elapsed = start.elapsed();
    assert!((SECOND..SECOND * 10).contains(&elapsed), "{elapsed:?}");
    assert_eq!(http2.status(&fields("GET", "/small")), Some(200));
    drop(http2);
    proxy.assert_settles(1);
}

#[test]
fn large_bodies_arrive_unchanged_in_both_directions() {
    // 251 is prime, so a lost or repeated block changes what follows.
    let body: Vec<u8> = (0..=250).cycle().take(8 << 20).collect();
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("large", &site(app.port, ""));
    // The client gives a large window at once.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1 << 30)]);
    http2.allow(0, 1 << 30);
    let stream = http2.start(&fields("POST", "/"));
    http2.upload(stream, &body);
    http2.send(DATA, END, stream, "");
    let answer = http2.answer(stream);
    assert!(answer.ended);
    assert!(answer.body == body);
}

/// The limit on the head of an answer does not depend on how much Pitu reads at once.
/// `Keep-Alive` stays with Pitu, so the client gets a small head.
#[test]
fn an_application_may_send_a_large_head() {
    let app = App::start(|wire, head| {
        let size = if head.starts_with("GET /larger") { 140_000 } else { 40_000 };
        // Pitu refuses the larger one before it is complete. hyper compares only what it
        // has with the limit of 64 KiB, and one read can bring the rest of a head that is a
        // little larger.
        wire.try_send(format!(
            "HTTP/1.1 200 OK\r\nKeep-Alive: {}\r\nContent-Length: 5\r\n\r\nhello",
            "a".repeat(size)
        ))
        .is_ok()
    });
    let (proxy, client, _certificates) = serve("large-head", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/large"));
    let answer = http2.answer(stream);
    assert_eq!(answer.status, Some(200));
    assert!(answer.ended);
    assert_eq!(answer.body, b"hello");
    assert_eq!(http2.status(&fields("GET", "/larger")), Some(502));
}

#[test]
fn a_client_that_opens_and_drops_requests_is_sent_away() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("dropped", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let mut other = Http2::open(&client, &proxy);
    let mut dropped = 0;
    while dropped < MOST_CANCELLED * 20 {
        // Even numbers of streams belong to the server.
        let stream = dropped * 2 + if dropped < MOST_CANCELLED / 2 { 1 } else { 3 };
        let head = block(&fields("POST", "/"));
        let opened = http2.try_send(HEADERS, END_HEADERS, stream, head);
        let dropping = http2.try_send(RESET, 0, stream, CANCEL.to_be_bytes());
        // The answer means that Pitu has seen this one. A lower limit is for
        // those that wait together.
        let asked = http2.try_send(PING, 0, 0, [0; 8]);
        if opened.and(dropping).and(asked).is_err() || !http2.is_answered() {
            break;
        }
        dropped += 1;
        if dropped == MOST_CANCELLED / 2 {
            // As many as when someone leaves a page do no harm.
            let head = block(&fields("GET", "/"));
            http2.send(HEADERS, END_HEADERS | END, stream + 2, head);
            assert_eq!(http2.answer(stream + 2).status, Some(200));
        }
    }
    assert!(dropped >= MOST_CANCELLED, "{dropped}");
    assert!(dropped < MOST_CANCELLED * 20, "still open");
    assert_eq!(other.status(&fields("GET", "/")), Some(200));
    drop((http2, other));
    proxy.assert_settles(MOST_OPEN as usize);
}

/// Open a request that cannot be complete, and drop it when it is under way. The others of
/// the connection stay. Nothing about this one is open after that.
fn drop_one(http2: &mut Http2, proxy: &Proxy) {
    let others = proxy.load.requests.count();
    let mut upload = fields("POST", "/dropped");
    upload.push(("content-length", "5"));
    let stream = http2.start(&upload);
    eventually("the request is open", || {
        proxy.load.requests.count() == others + 1
    });
    http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
    // The last one that a connection can afford takes the others with it.
    eventually("the request is over", || {
        proxy.load.requests.count() <= others
    });
}

/// Read until Pitu says that it leaves.
fn is_sent_away(http2: &mut Http2) {
    while http2.leaving.is_none() {
        http2.frame().expect("nobody said goodbye");
    }
}

#[test]
fn nothing_is_passed_on_for_a_client_that_dropped_too_much() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("dropped-late", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    // While it says nothing about the end that Pitu announces, it could send more.
    http2.ignores_pings = true;
    for _ in 1..MOST_CANCELLED {
        drop_one(&mut http2, &proxy);
    }
    assert!(http2.is_answered_now());
    drop_one(&mut http2, &proxy);
    is_sent_away(&mut http2);
    let mut late = Vec::new();
    for number in 0..50 {
        let stream = 2 * (MOST_CANCELLED + number) + 1;
        let head = block(&fields("GET", "/late"));
        if http2.try_send(HEADERS, END_HEADERS | END, stream, head).is_err() {
            break;
        }
        late.push(stream);
    }
    assert_ne!(late.len(), 0, "nothing was sent");
    while http2.frame().is_ok() {}
    // The client has to know that it can send them again. Either the last request that
    // Pitu names comes before them, or each one is refused.
    let last = http2.last.unwrap();
    for &stream in &late {
        let answer = http2.answers.get(&stream).cloned().unwrap_or_default();
        let expected = (stream <= last).then_some(REFUSED_STREAM);
        assert_eq!((answer.status, answer.reset), (None, expected), "{stream} {last}");
    }
    let late = app.requests().into_iter().filter(|line| line == "GET /late");
    assert_eq!(late.count(), 0);
    proxy.assert_settles(MOST_OPEN as usize);
}

#[test]
fn only_answers_of_an_application_make_up_for_dropped_requests() {
    let (sender, uploads) = channel();
    let sender = Mutex::new(sender);
    let app = App::start(move |wire, head| {
        if head.starts_with("POST /early") {
            // Before the body is there, and without one of its own.
            wire.send("HTTP/1.1 204 No Content\r\n\r\n");
            let body = wire.body(head);
            let is_whole = body.is_ok();
            sender.lock().unwrap().send(body.unwrap_or_default()).unwrap();
            return is_whole;
        }
        // One that is dropped is never complete.
        if wire.body(head).is_err() {
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let (proxy, client, _certificates) = serve("dropped-refused", &site(app.port, ""));
    for (method, path, host, status, counts) in [
        ("GET", "/", "example.com", 200, true),
        ("POST", "/early", "example.com", 204, true),
        ("GET", "/", "example.org", 421, false),
    ] {
        // Without a memory for fields, so that each status can be read.
        let mut http2 = Http2::with_settings(&client, &proxy, &[(1, 0)]);
        for _ in 1..MOST_CANCELLED {
            drop_one(&mut http2, &proxy);
        }
        // One more would be too many now.
        let mut fields = fields(method, path);
        fields.iter_mut().find(|(name, _)| *name == ":authority").unwrap().1 = host;
        let is_upload = method == "POST";
        let stream = if is_upload { http2.start(&fields) } else { http2.get(&fields) };
        let answer = http2.answer(stream);
        assert_eq!((answer.status, answer.ended), (Some(status), true));
        eventually("only an upload goes on", || {
            proxy.load.requests.count() == usize::from(is_upload)
        });
        assert!(http2.is_answered_now(), "{path} {host}");
        drop_one(&mut http2, &proxy);
        if counts {
            assert!(http2.is_answered_now(), "{path} {host}");
            if is_upload {
                http2.send(DATA, END, stream, b"abc");
                assert_eq!(uploads.recv_timeout(PATIENCE).unwrap(), b"abc");
                eventually("the upload is over", || proxy.load.requests.count() == 0);
                // It counted before, and does not count again.
                assert!(http2.is_answered_now(), "{path} {host}");
            }
            drop_one(&mut http2, &proxy);
        }
        is_sent_away(&mut http2);
    }
    proxy.assert_settles(MOST_OPEN as usize);
}

#[test]
fn an_event_stream_without_news_does_not_count_as_dropped() {
    let app = App::start(|wire, head| {
        if head.starts_with("GET /events") {
            wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            wire.assert_closed();
            return false;
        }
        if wire.body(head).is_err() {
            return false;
        }
        ok(wire);
        true
    });
    let (proxy, client, _certificates) =
        serve("dropped-events", &site(app.port, "stream_idle_seconds = 1"));
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 1..MOST_CANCELLED {
        drop_one(&mut http2, &proxy);
    }
    // One more would be too many now.
    let stream = http2.get(&fields("GET", "/events"));
    let answer = http2.answer(stream);
    assert_eq!((answer.status, answer.ended), (Some(200), false));
    assert!(answer.reset.is_some());
    assert!(http2.is_answered_now());
    drop_one(&mut http2, &proxy);
    is_sent_away(&mut http2);
    drop(http2);
    proxy.assert_settles(MOST_OPEN as usize);
}

/// Its connection stays, and one more drop is too many.
fn has_one_drop_left(mut http2: Http2, proxy: &Proxy) {
    assert!(http2.is_answered_now());
    drop_one(&mut http2, proxy);
    is_sent_away(&mut http2);
}

#[test]
fn an_upload_that_its_application_does_not_read_does_not_count_as_dropped() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("POST /dropped") {
            return wire.body(head).is_ok();
        }
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        false
    });
    let (proxy, client, _certificates) =
        serve("dropped-unread", &site(app.port, "stream_idle_seconds = 1"));
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 1..MOST_CANCELLED {
        drop_one(&mut http2, &proxy);
    }
    let stream = http2.start(&fields("POST", "/unread"));
    assert_eq!(http2.first_status(stream), Some(200));
    // Slowly, so that Pitu passes each part on and waits for the next one. The visitor goes on
    // for as long as it may.
    http2.wire = http2.wire.patient(SECOND / 50);
    let start = Instant::now();
    while http2.answers[&stream].reset.is_none() {
        assert!(start.elapsed() < PATIENCE, "it goes on");
        http2.try_part(stream, &[b'a'; 1 << 14]).unwrap();
        let _ = http2.frame();
    }
    release.send(()).unwrap();
    http2.wire = http2.wire.patient(PATIENCE);
    has_one_drop_left(http2, &proxy);
    proxy.assert_settles(MOST_OPEN as usize);
}

#[test]
fn an_upload_that_gets_no_window_does_not_count_as_dropped() {
    let app = App::start(|wire, head| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        let _ = wire.body(head);
        wire.assert_closed();
        false
    });
    // Uploads that wait for an application stay in Pitu, so nothing opens the window.
    let waits = site(free_port(), "restart_wait_seconds = 60");
    let (proxy, client, certificates) = serve("dropped-no-window", &waits);
    let mut uploads = Uploads::start(&proxy, &client, Use::All);
    eventually("all of them wait", || proxy.load.waiting.count() == 90);
    for _ in 1..MOST_CANCELLED {
        drop_one(&mut uploads.http2, &proxy);
    }
    uploads.use_up();
    // The others keep the application and the limits that they began with.
    let next = certificates.path().join("next.toml");
    write_config(&next, &site(app.port, "stream_idle_seconds = 1"));
    proxy.live.reload(&next).unwrap();
    let mut http2 = uploads.http2;
    http2.wire = http2.wire.patient(PATIENCE);
    let stream = http2.start(&fields("POST", "/"));
    assert_eq!(http2.first_status(stream), Some(200));
    assert!(http2.answer(stream).reset.is_some());
    has_one_drop_left(http2, &proxy);
    proxy.assert_settles(MOST_OPEN as usize);
}

#[test]
fn an_answer_that_only_its_visitor_can_continue_counts_as_dropped() {
    let app = App::start(|wire, head| {
        if head.starts_with("POST /dropped") {
            return wire.body(head).is_ok();
        }
        let part = if head.starts_with("GET /part") { "3\r\nabc\r\n" } else { "" };
        wire.send(format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{part}"));
        let _ = wire.body(head);
        wire.assert_closed();
        false
    });
    let (proxy, client, _certificates) =
        serve("dropped-waits", &site(app.port, "stream_idle_seconds = 1"));
    for (what, window, method, path, drops) in [
        ("it allows nothing", 0, "GET", "/part", false),
        ("it takes only a part", 1, "GET", "/part", false),
        ("it does not send its upload", 1_000, "POST", "/upload", false),
        ("it drops a quiet stream", 1_000, "GET", "/events", true),
    ] {
        let mut http2 = Http2::with_settings(&client, &proxy, &[(4, window)]);
        for _ in 1..MOST_CANCELLED {
            drop_one(&mut http2, &proxy);
        }
        assert!(http2.is_answered_now(), "{what}");
        let mut asked = fields(method, path);
        let stream = if method == "POST" {
            asked.push(("content-length", "5"));
            http2.start(&asked)
        } else {
            http2.get(&asked)
        };
        assert_eq!(http2.first_status(stream), Some(200), "{what}");
        if drops {
            http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
        } else {
            assert!(http2.answer(stream).reset.is_some(), "{what}");
        }
        // It was the last one that the connection could afford.
        is_sent_away(&mut http2);
        drop(http2);
        proxy.assert_settles(MOST_OPEN as usize);
    }
}

#[test]
fn a_reload_changes_open_connections_without_closing_them() {
    let (old, new) = (App::echo(""), App::echo(""));
    let (proxy, client, certificates) = serve("h2-reload", &site(old.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields("GET", "/old")), Some(200));
    let file = certificates.path().join("next.toml");
    write_config(&file, &site(new.port, ""));
    certificates.issue("example.com", &["example.com"]);
    proxy.live.reload(&file).unwrap();
    assert_eq!(http2.status(&fields("GET", "/new")), Some(200));
    assert_eq!(old.requests(), ["GET /old"]);
    assert_eq!(new.requests(), ["GET /new"]);
}

#[test]
fn a_reload_changes_the_engine_for_new_connections() {
    let app = App::echo("");
    let (proxy, client, certificates) = serve("h2-engine", &site(app.port, ""));
    let file = certificates.path().join("next.toml");
    // Pitu answers it itself, if the engine lets it pass.
    let odd = fields("GET", "*");
    let is_own = |http2: &mut Http2| {
        let own = http2.status(&odd).is_none();
        assert_eq!(http2.status(&fields("GET", "/")), Some(200));
        own
    };
    let mut open = Http2::open(&client, &proxy);
    assert_eq!(is_own(&mut open), is_own_visitor());
    for engine in ["pitu-http", "hyper", "pitu-http"] {
        let server = format!("[server]\nvisitor_engine = '{engine}'\n");
        fs::write(&file, server + &site(app.port, "")).unwrap();
        proxy.live.reload(&file).unwrap();
        let mut new = Http2::open(&client, &proxy);
        assert_eq!(is_own(&mut new), engine == "pitu-http");
        // It keeps the engine that it started with.
        assert_eq!(is_own(&mut open), is_own_visitor());
    }
}

#[test]
fn stopping_finishes_open_requests_and_closes_unused_connections() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        ok(wire);
        true
    });
    let (proxy, client, _certificates) = serve("h2-stop", &site(app.port, ""));
    let mut busy = Http2::open(&client, &proxy);
    let mut unused = Http2::open(&client, &proxy);
    let stream = busy.get(&fields("GET", "/"));
    app.wait_for_request();
    let start = Instant::now();
    let stopped = proxy.stop();
    unused.read_to_end();
    assert_eq!(unused.leaving, Some(0));
    release.send(()).unwrap();
    assert_eq!(busy.answer(stream).status, Some(200));
    busy.read_to_end();
    assert_eq!(stopped.join().unwrap(), 0);
    assert!(start.elapsed() < SECOND * 4, "{:?}", start.elapsed());
}

#[test]
fn damaged_frames_reach_no_other_site_and_leave_nothing_behind() {
    let app = App::echo("");
    // The bystander uses plain HTTP, so its site has no certificate.
    let other = format!("[[sites]]\nhost = 'other'\nport = {}\n", app.port);
    let config = site(app.port, "") + &other;
    let (proxy, client, _certificates) = serve("damaged", &config);
    let bystander = Bystander::asking(&proxy, "other");
    // Marsaglia's xorshift64. A failure repeats on every machine.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut below = |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state >> 33).unwrap() % limit
    };
    let mut request = fields("POST", "/");
    request.extend([("content-length", "3"), ("x-a", "1"), ("cookie", "a=1")]);
    let [mut answered, mut refused] = [0, 0];
    for _ in 0..200 {
        let mut http2 = Http2::open(&client, &proxy);
        let mut bytes: Vec<u8> = [1, 3]
            .into_iter()
            .flat_map(|stream| {
                let head = frame(HEADERS, END_HEADERS, stream, &block(&request));
                [head, frame(DATA, END, stream, b"abc")].concat()
            })
            .collect();
        for _ in 0..=below(3) {
            let at = below(bytes.len());
            match below(4) {
                0 => bytes.insert(at, u8::try_from(below(256)).unwrap()),
                1 => drop(bytes.remove(at)),
                2 => bytes[at] ^= 1 << below(8),
                _ => bytes.truncate(at.max(1)),
            }
        }
        http2.wire.send(bytes);
        // Some damage only means that more should follow. Nothing does.
        let pause = Some(SECOND / 10);
        http2.wire.stream().set_read_timeout(pause).unwrap();
        let done = |http2: &Http2| {
            let answers = [1, 3].map(|stream| http2.answers.get(&stream));
            answers.iter().all(|answer| answer.is_some_and(|a| a.ended))
        };
        while !done(&http2) && http2.frame().is_ok() {}
        for stream in [1, 3] {
            let answer = http2.answers.get(&stream);
            match answer.and_then(|answer| answer.status) {
                Some(200) => answered += 1,
                _ => refused += 1,
            }
        }
    }
    // Both happen a lot, or the damage is of the wrong size.
    assert!(answered > 20 && refused > 20, "{answered} and {refused}");
    for head in app.heads() {
        assert_eq!(header(&head, "host"), Some("example.com"));
        assert_eq!(header(&head, "x-forwarded-for"), Some("127.0.0.1"));
        // Damage to the name of the length leaves a body of unknown length. It
        // never has two lengths.
        let length = header(&head, "content-length");
        match header(&head, "transfer-encoding") {
            Some(coding) => assert_eq!((coding, length), ("chunked", None)),
            None => assert_eq!(length, Some("3"), "{head}"),
        }
    }
    bystander.assert_served();
    proxy.assert_settles(3);
}

/// How a client uses the window that all its uploads share.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Use {
    /// It sends every byte that it may.
    All,
    /// It never sends the last one.
    AllButOne,
    /// It announces the last one, and sends that only when there is room for more.
    AnnouncesOne,
}

/// A client with 90 uploads on one connection. The buffers of the applications take the
/// first parts of many of them.
struct Uploads {
    http2: Http2,
    of_window: Use,
    streams: Vec<u32>,
    /// What the client may send, on each stream and with 0 on all together.
    windows: HashMap<u32, usize>,
    /// The streams that could send nothing yet.
    held_back: Vec<u32>,
    /// The last byte of a frame is missing.
    owes: bool,
}

impl Uploads {
    const FIRST_WINDOW: usize = 65_535;

    fn start(proxy: &Proxy, client: &Client, of_window: Use) -> Self {
        // Without a memory for fields, so that every status arrives in full.
        let mut http2 = Http2::with_settings(client, proxy, &[(1, 0)]);
        http2.settle();
        http2.wire = http2.wire.patient(SECOND / 5);
        let request = fields("POST", "/");
        let streams: Vec<_> = (0..90).map(|_| http2.start(&request)).collect();
        let windows = std::iter::once(&0).chain(&streams);
        let windows = windows.map(|&id| (id, Self::FIRST_WINDOW)).collect();
        Self {
            http2,
            of_window,
            held_back: streams.clone(),
            streams,
            windows,
            owes: false,
        }
    }

    fn send(&mut self) {
        let windows = &mut self.windows;
        let spare = usize::from(self.of_window == Use::AllButOne);
        if self.owes && windows[&0] > 0 {
            self.http2.wire.send("a");
            self.owes = false;
        }
        for stream in &self.streams {
            loop {
                let room = windows[&0] - spare.min(windows[&0]);
                let size = room.min(windows[stream]).min(1 << 14);
                // Nothing fits between the parts of a frame.
                if size == 0 || self.owes {
                    break;
                }
                *windows.get_mut(&0).unwrap() -= size;
                *windows.get_mut(stream).unwrap() -= size;
                self.held_back.retain(|id| id != stream);
                let mut data = frame(DATA, 0, *stream, &vec![b'a'; size]);
                if self.of_window == Use::AnnouncesOne && windows[&0] == 0 {
                    data.pop();
                    self.owes = true;
                }
                self.http2.wire.send(data);
            }
        }
    }

    /// Read one frame, if there is one soon. The connection has to stay.
    fn read(&mut self) {
        match self.http2.frame() {
            Ok(frame) if frame.kind == WINDOW => {
                let more = u32::from_be_bytes(frame.payload[..4].try_into().unwrap());
                *self.windows.get_mut(&frame.stream).unwrap() += usize::try_from(more).unwrap();
            }
            Ok(_) => {}
            Err(error) => assert!(!is_closed(&error), "{:?} {error}", self.of_window),
        }
        assert_eq!(self.http2.leaving, None);
    }

    /// Send as much as all of them together may, while nothing opens the window again.
    fn use_up(&mut self) {
        // 64 KiB of each fit into the 1 MiB for the connection. Pitu announces most of that
        // later, so a window without room can still be the first one.
        while self.windows[&0] > 0 || self.held_back.len() > 90 - 16 {
            self.send();
            self.read();
        }
    }

    /// Whether any upload has an answer or was reset.
    fn is_over(&self) -> bool {
        let mut answers = self.http2.answers.values();
        answers.any(|answer| answer.heads > 0 || answer.reset.is_some())
    }

    /// Go on until the first upload is over.
    fn wait(&mut self, patience: Duration) {
        let start = Instant::now();
        while !self.is_over() && start.elapsed() < patience {
            self.send();
            self.read();
        }
    }

    fn statuses(&self) -> Vec<u16> {
        let answers = self.streams.iter().map(|id| self.http2.answers.get(id));
        answers.filter_map(|answer| answer?.status).collect()
    }

    /// Finish an upload that had to wait for the others. Returns its status.
    fn finish_last(mut self) -> Option<u16> {
        let last = *self.held_back.last().unwrap();
        // The others could take every window that opens.
        self.streams = vec![last];
        let start = Instant::now();
        while self.held_back.contains(&last) {
            assert!(start.elapsed() < PATIENCE, "no window");
            self.read();
            self.send();
        }
        self.http2.send(DATA, END, last, "");
        self.http2.wire = self.http2.wire.patient(PATIENCE);
        self.http2.answer(last).status
    }
}

/// Send the uploads to an application that reads nothing at first.
fn upload_to_busy_application(name: &str, of_window: Use) {
    let goes_on = Arc::new(AtomicBool::new(false));
    let told = Arc::clone(&goes_on);
    let app = App::start(move |wire, head| {
        let start = Instant::now();
        // Longer than the grace of a slow upload.
        while !told.load(Ordering::Relaxed) && start.elapsed() < SECOND * 50 {
            sleep(SECOND / 50);
        }
        if wire.body(head).is_ok() {
            ok(wire);
        }
        false
    });
    let (proxy, client, _certificates) = serve(name, &site(app.port, ""));
    let mut uploads = Uploads::start(&proxy, &client, of_window);
    if of_window == Use::All {
        uploads.wait(SECOND * 25);
        assert!(!uploads.is_over(), "{:?}", uploads.http2.answers);
        goes_on.store(true, Ordering::Relaxed);
        assert_eq!(uploads.finish_last(), Some(200));
    } else {
        // Whoever could send and does not is as slow as any other client.
        uploads.wait(SECOND * 45);
        assert_eq!(uploads.statuses(), [408], "{of_window:?}");
    }
}

#[test]
fn an_upload_that_gets_no_window_is_not_too_slow() {
    // Each client has its own application. More connections at once than the system lets
    // wait for one would be reset.
    std::thread::scope(|scope| {
        scope.spawn(|| upload_to_busy_application("no-window", Use::All));
        scope.spawn(|| upload_to_busy_application("one-left", Use::AllButOne));
        scope.spawn(|| upload_to_busy_application("one-announced", Use::AnnouncesOne));
    });
}

/// The time without a byte still ends an upload, but nobody blames the visitor for it.
#[test]
fn an_upload_that_was_held_up_is_the_fault_of_the_application() {
    let app = App::start(|_, _| {
        sleep(SECOND * 12);
        false
    });
    let limits = site(app.port, "stream_idle_seconds = 6");
    let (proxy, client, _certificates) = serve("held-up", &limits);
    let mut uploads = Uploads::start(&proxy, &client, Use::All);
    let start = Instant::now();
    uploads.wait(SECOND * 10);
    assert!(start.elapsed() > SECOND * 5);
    let held = *uploads.held_back.last().unwrap();
    while !uploads.http2.answers.contains_key(&held) {
        assert!(start.elapsed() < SECOND * 10, "no answer");
        uploads.read();
    }
    assert_eq!(uploads.http2.answers[&held].status, Some(504));
    let statuses = uploads.statuses();
    assert!(statuses.iter().all(|&status| status == 504), "{statuses:?}");
}

/// Also with the smallest limit, and when the window opens again shortly before the end.
///
/// A visitor counts as held up after more than a second of it, or after more than half of a
/// shorter time. So the window stays closed for all of the short limit and for much more than a
/// second of the long one, and a pause of a busy machine changes nothing. The table in
/// `watch.rs` has the times between.
#[test]
fn an_upload_that_was_held_up_most_of_the_time_is_not_too_slow() {
    // Uploads that wait for an application stay in Pitu, so nothing opens the window.
    let app = App::start(|_, _| {
        sleep(SECOND * 12);
        false
    });
    let waits = site(free_port(), "restart_wait_seconds = 60");
    for (limit, opens) in [(1, false), (4, true)] {
        let (proxy, client, certificates) = serve("held-up-briefly", &waits);
        let mut uploads = Uploads::start(&proxy, &client, Use::All);
        uploads.use_up();
        eventually("all of them wait", || proxy.load.waiting.count() == 90);
        // The others keep the application and the limits that they began with.
        let next = certificates.path().join("next.toml");
        let limits = format!("stream_idle_seconds = {limit}");
        write_config(&next, &site(app.port, &limits));
        proxy.live.reload(&next).unwrap();
        let start = Instant::now();
        let held = uploads.http2.start(&fields("POST", "/"));
        if opens {
            sleep(SECOND * 3);
            for stream in &uploads.streams {
                uploads.http2.send(RESET, 0, *stream, 8_u32.to_be_bytes());
            }
        }
        uploads.http2.wire = uploads.http2.wire.patient(PATIENCE);
        assert_eq!(uploads.http2.answer(held).status, Some(504), "{limit} s");
        assert!(start.elapsed() > SECOND * limit * 9 / 10);
    }
}

/// Give a running server another value for one key of its table.
fn reload(proxy: &Proxy, certificates: &Certificates, port: u16, key: &str, seconds: u64) {
    let next = certificates.path().join("next.toml");
    let server = format!("[server]\n{key} = {seconds}\n");
    write_config(&next, &(server + &site(port, "")));
    proxy.live.reload(&next).unwrap();
}

#[test]
fn a_new_limit_for_heads_counts_from_the_next_one() {
    let app = App::echo("");
    let mut found = Vec::new();
    for (old, new, begun) in [(1, 10, false), (10, 1, false), (2, 10, true), (10, 1, true)] {
        let config = format!("[server]\nheader_seconds = {old}\n{}", site(app.port, ""));
        let (proxy, client, certificates) = serve("new-heads", &config);
        let mut http2 = Http2::open(&client, &proxy);
        http2.settle();
        assert_eq!(http2.status(&fields("GET", "/old")), Some(200));
        let stream = 3;
        let head = frame(HEADERS, END, stream, &block(&fields("GET", "/slow")));
        let (start, rest) = head.split_at(if begun { 12 } else { 0 });
        if begun {
            http2.wire.send(start);
            sleep(SECOND / 2);
        }
        reload(&proxy, &certificates, app.port, "header_seconds", new);
        http2.wire.send(rest);
        sleep(SECOND * 3);
        let _ = http2.try_send(CONTINUATION, END_HEADERS, stream, []);
        let answered = loop {
            match http2.frame() {
                Ok(frame) if frame.stream == stream && frame.kind == HEADERS => break true,
                Ok(_) => {}
                Err(_) => break false,
            }
        };
        // After its limit Pitu says goodbye, and can still answer for a moment.
        found.push((old, new, begun, answered && http2.leaving.is_none()));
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
fn a_new_idle_limit_counts_from_the_next_request() {
    let app = App::echo("");
    let mut found = Vec::new();
    for (old, new) in [(1, 10), (10, 1)] {
        let config = format!("[server]\nidle_seconds = {old}\n{}", site(app.port, ""));
        let (proxy, client, certificates) = serve("new-idle", &config);
        let mut http2 = Http2::open(&client, &proxy);
        assert_eq!(http2.status(&fields("GET", "/old")), Some(200));
        reload(&proxy, &certificates, app.port, "idle_seconds", new);
        assert_eq!(http2.status(&fields("GET", "/new")), Some(200));
        sleep(SECOND * 3);
        found.push((old, new, is_in_use(&mut http2)));
    }
    // The old limit, the new one, and whether the connection is still in use.
    assert_eq!(found, [(1, 10, true), (10, 1, false)]);
}

/// Whether the server still answers on a connection, and did not say that it is leaving.
fn is_in_use(http2: &mut Http2) -> bool {
    let sent = http2.try_send(PING, 0, 0, [0; 8]).is_ok();
    sent && http2.is_answered() && http2.leaving.is_none()
}

#[test]
fn a_request_from_before_a_reload_does_not_bring_its_idle_limit_back() {
    let (arrived, arrivals) = channel();
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /slow ") {
            arrived.send(()).unwrap();
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        ok(wire);
        true
    });
    let mut found = Vec::new();
    for (old, new) in [(1, 10), (10, 1)] {
        let config = format!("[server]\nidle_seconds = {old}\n{}", site(app.port, ""));
        let (proxy, client, certificates) = serve("late-answer", &config);
        let mut http2 = Http2::open(&client, &proxy);
        let slow = http2.get(&fields("GET", "/slow"));
        arrivals.recv_timeout(PATIENCE).unwrap();
        reload(&proxy, &certificates, app.port, "idle_seconds", new);
        assert_eq!(http2.status(&fields("GET", "/new")), Some(200));
        release.send(()).unwrap();
        assert_eq!(http2.answer(slow).status, Some(200));
        sleep(SECOND * 3);
        found.push((old, new, is_in_use(&mut http2)));
    }
    assert_eq!(found, [(1, 10, true), (10, 1, false)]);
}

#[test]
fn a_head_that_has_begun_outlasts_the_idle_limit() {
    let app = App::echo("");
    let config = format!("[server]\nidle_seconds = 1\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("begun-heads", &config);
    let fields = fields("GET", "/slow");
    let block = block(&fields);
    let (first, last) = block.split_at(block.len() / 2);
    let head = [
        frame(HEADERS, END, 1, first),
        frame(CONTINUATION, END_HEADERS, 1, last),
    ]
    .concat();
    let second = 9 + first.len();
    // In the start of a frame, its content, between two and in the start of the last.
    let cuts = [3, 4, 8, 9, 12, second, second + 1, second + 9, head.len() - 1];
    let connections = cuts.map(|cut| {
        let mut http2 = Http2::open(&client, &proxy);
        http2.settle();
        http2.wire.send(&head[..cut]);
        (cut, http2)
    });
    sleep(SECOND * 3);
    let served = connections.map(|(cut, mut http2)| {
        let _ = http2.wire.try_send(&head[cut..]);
        let status = http2.answer(1).status;
        (cut, status == Some(200) && http2.leaving.is_none())
    });
    // Three bytes are only a length, and what follows is unknown.
    assert_eq!(served, cuts.map(|cut| (cut, cut > 3)));
}

#[test]
fn a_frame_does_not_take_over_the_time_of_the_one_before() {
    let app = App::echo("");
    let config = format!("[server]\nheader_seconds = 3\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("frames", &config);
    let mut http2 = Http2::open(&client, &proxy);
    http2.settle();
    let ping = frame(PING, 0, 0, &[0; 8]);
    let (start, end) = ping.split_at(10);
    // Each frame takes 2 of its 3 seconds.
    http2.wire.send(start);
    sleep(SECOND * 2);
    http2.wire.send([end, start].concat());
    sleep(SECOND * 2);
    let _ = http2.wire.try_send(end);
    let answered = [http2.is_answered(), http2.is_answered()];
    assert_eq!((answered, http2.leaving), ([true, true], None));
}
