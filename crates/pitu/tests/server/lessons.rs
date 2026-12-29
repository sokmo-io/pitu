//! Cases that other servers and HTTP libraries got wrong and repaired. The report is above
//! each test.

use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::frames::{Answer, DATA, END, GOAWAY, Http2, fields};
use crate::secure::{Certificates, Client};
use crate::support::{App, PATIENCE, Proxy, get, header, is_own, site, status};

const SECOND: Duration = Duration::from_secs(1);

/// On one core, where all requests share the connections to the application.
fn serve(test: &str, port: u16, limits: &str) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com"]);
    let config = site(port, limits);
    let proxy = Proxy::secured_on_cores(1, &config, certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

/// nginx/nginx 864, caddyserver/caddy 6293.
#[test]
fn the_head_of_an_event_stream_does_not_wait_for_an_event() {
    let (seen, next) = channel::<()>();
    let next = Mutex::new(next);
    let app = App::start(move |wire, _| {
        wire.send(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
             Transfer-Encoding: chunked\r\n\r\n",
        );
        next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wire.send("9\r\ndata: 1\n\n\r\n0\r\n\r\n");
        true
    });
    let (proxy, client, _certificates) = serve("lessons-events", app.port, "");
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    http1.send(get("/events"));
    let head = http1.head().unwrap();
    assert_eq!(header(&head, "content-type"), Some("text/event-stream"));
    seen.send(()).unwrap();
    assert_eq!(http1.body(&head).unwrap(), b"data: 1\n\n");

    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/events"));
    assert_eq!(http2.first_status(stream), Some(200));
    seen.send(()).unwrap();
    assert_eq!(http2.answer(stream).body, b"data: 1\n\n");
}

/// traefik/traefik 14308.
#[test]
fn early_hints_buy_no_time_for_the_answer() {
    let app = App::start(|wire, head| {
        // Again and again until Pitu gives up, or once and late.
        let (count, pause) = if head.contains("/often") {
            (40, SECOND / 2)
        } else {
            (1, SECOND * 4)
        };
        for _ in 0..count {
            sleep(pause);
            let hint = "HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\n\r\n";
            if wire.try_send(hint).is_err() {
                return false;
            }
        }
        wire.assert_closed();
        false
    });
    let (proxy, client, _certificates) = serve("lessons-hints", app.port, "response_seconds = 5");
    let paths = ["/once", "/often"];
    // The second 504 on a connection would only point to the first one.
    let mut http1 = paths.map(|_| client.connect(&proxy, "example.com").unwrap());
    let mut http2 = paths.map(|_| Http2::open(&client, &proxy));
    let start = Instant::now();
    for (wire, path) in http1.iter_mut().zip(paths) {
        wire.send(get(path));
    }
    let streams: Vec<_> = http2
        .iter_mut()
        .zip(paths)
        .map(|(http2, path)| http2.get(&fields("GET", path)))
        .collect();
    let end = |status: Option<u16>, path: &str| {
        let elapsed = start.elapsed();
        assert_eq!(status, Some(504), "{path}");
        // One more period after the late hint would end in the ninth second.
        assert!(
            (SECOND * 5..SECOND * 9).contains(&elapsed),
            "{path}: {elapsed:?}"
        );
    };
    for (wire, path) in http1.iter_mut().zip(paths) {
        end(wire.response().map(|(status, _)| status), path);
    }
    for ((http2, stream), path) in http2.iter_mut().zip(streams).zip(paths) {
        end(http2.answer(stream).status, path);
    }
}

/// traefik/traefik 4047.
#[test]
fn a_question_mark_without_a_query_reaches_the_application() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("lessons-query", app.port, "");
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    let paths = ["/search?", "/search", "/?", "/a?b?", "/a?b=", "/a??"];
    for path in paths {
        assert_eq!(http1.ask(get(path)).0, 200);
        assert_eq!(http2.status(&fields("GET", path)), Some(200));
    }
    let twice = |path| [format!("GET {path}"), format!("GET {path}")];
    let expected: Vec<_> = paths.into_iter().flat_map(twice).collect();
    assert_eq!(app.requests(), expected);
}

/// hyperium/hyper 4207 and 4246.
#[test]
fn half_an_answer_holds_no_other_request_up() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n12345");
        if head.starts_with("GET /half") {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("67890");
        true
    });
    let (proxy, client, _certificates) = serve("lessons-half", app.port, "");
    let mut slow = client.connect(&proxy, "example.com").unwrap();
    let mut fast = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 0..3 {
        slow.send(get("/half"));
        let head = slow.head().unwrap();
        assert_eq!(slow.exactly(5).unwrap(), b"12345", "{head}");
        assert_eq!(fast.ask(get("/")), (200, "1234567890".into()));
        release.send(()).unwrap();
        assert_eq!(slow.exactly(5).unwrap(), b"67890");

        let half = http2.get(&fields("GET", "/half"));
        while http2.answers.get(&half).is_none_or(|half| half.body.len() < 5) {
            http2.frame().unwrap();
        }
        let whole = http2.get(&fields("GET", "/"));
        assert_eq!(http2.answer(whole).body, b"1234567890");
        assert_eq!(http2.answers[&half].body, b"12345");
        release.send(()).unwrap();
        assert_eq!(http2.answer(half).body, b"1234567890");
    }
}

/// cloudflare/pingora 935.
#[test]
fn an_upload_that_ends_with_an_empty_frame_has_one_last_chunk() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("lessons-empty", app.port, "");
    let mut http2 = Http2::open(&client, &proxy);
    for parts in [&["abc", ""][..], &["", "abc", "", ""], &["abc"], &[""]] {
        let stream = http2.start(&fields("POST", "/upload"));
        for (index, part) in parts.iter().enumerate() {
            let is_last = index + 1 == parts.len();
            http2.send(DATA, if is_last { END } else { 0 }, stream, part);
        }
        let answer = http2.answer(stream);
        assert_eq!(answer.status, Some(200), "{parts:?}");
        assert_eq!(answer.body, parts.concat().as_bytes(), "{parts:?}");
    }
    // What stood behind a last chunk would be the start of another request. The application
    // reads this one after that.
    assert_eq!(http2.status(&fields("GET", "/last")), Some(200));
    let mut expected = vec!["POST /upload"; 4];
    expected.push("GET /last");
    assert_eq!(app.requests(), expected);
    if is_own() {
        // hyper gives a connection back a moment after the end of the answer.
        assert_eq!(app.connections(), 1);
    }
}

/// hyperium/hyper 4003.
#[test]
fn the_last_byte_of_the_window_is_for_whoever_needs_it() {
    // All but one byte of the first window of a connection.
    const MOST: usize = 65_534;
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /one") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n1");
            return true;
        }
        let length = MOST + 3;
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n"
        ));
        wire.send(vec![b'a'; MOST]);
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wire.send("end");
        true
    });
    let (proxy, client, _certificates) = serve("lessons-window", app.port, "");
    let mut http2 = Http2::open(&client, &proxy);
    let long = http2.get(&fields("GET", "/long"));
    while http2.answers.get(&long).is_none_or(|long| long.body.len() < MOST) {
        http2.frame().unwrap();
    }
    let one = http2.get(&fields("GET", "/one"));
    assert_eq!(http2.answer(one).body, b"1");
    release.send(()).unwrap();
    http2.allow(0, 100);
    http2.allow(long, 100);
    let answer = http2.answer(long);
    assert_eq!((answer.body.len(), answer.ended), (MOST + 3, true));
}

/// nginx/nginx 1830.
#[test]
fn a_websocket_goes_on_after_a_head_of_any_size() {
    if !is_own() {
        // hyper's side of Pitu has no WebSockets.
        return;
    }
    let app = App::start(|wire, head| {
        let path = head.split(' ').nth(1).unwrap();
        let length: usize = path[1..].parse().unwrap();
        let start = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                     Connection: Upgrade\r\nServer: app\r\nSec-WebSocket-Accept: abc\r\nX-Pad: ";
        let pad = "a".repeat(length - start.len() - 4);
        wire.send(format!("{start}{pad}\r\n\r\n"));
        // The first message comes when the visitor has the head.
        assert_eq!(wire.exactly(1).unwrap(), b"?");
        wire.send("late");
        false
    });
    let (proxy, client, _certificates) = serve("lessons-upgrade", app.port, "");
    for size in [1 << 10, 1 << 12, 1 << 13, 1 << 14, 1 << 15] {
        for length in [size - 1, size, size + 1] {
            let mut http1 = client.connect(&proxy, "example.com").unwrap();
            http1.send(format!(
                "GET /{length} HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\n\
                 Upgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                 Sec-WebSocket-Version: 13\r\n\r\n"
            ));
            let head = http1.head().unwrap();
            assert_eq!(status(&head), 101, "{length}");
            for name in [
                "server",
                "strict-transport-security",
                "x-frame-options",
                "x-content-type-options",
                "referrer-policy",
            ] {
                assert_eq!(header(&head, name), None, "{name}");
            }
            http1.send("?");
            assert_eq!(http1.exactly(4).unwrap(), b"late", "{length}");
        }
    }
}

/// cloudflare/pingora 865.
#[test]
fn a_request_on_its_way_during_the_goodbye_is_answered() {
    for has_another in [false, true] {
        // `a_clean_end` in `pitu-http` has the same with a clock of its own. Here a machine
        // that stops for a second would be a reason to miss the request, so it can try again.
        let is_answered = (0..5).any(|_| is_answered_during_the_goodbye(has_another));
        assert!(is_answered, "{has_another}");
    }
}

/// False if the request came too late. Pitu waits one second for it.
fn is_answered_during_the_goodbye(has_another: bool) -> bool {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /slow") {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let whole = |answer: &Answer| {
        let Answer {
            status,
            body,
            ended,
            reset,
            ..
        } = answer;
        (*status, &body[..], *ended, *reset) == (Some(200), b"ok", true, None)
    };
    let (proxy, client, _certificates) = serve("lessons-goodbye", app.port, "");
    let mut http2 = Http2::open(&client, &proxy);
    http2.settle();
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let slow = has_another.then(|| http2.get(&fields("GET", "/slow")));
    assert!(http2.is_answered_now());
    let start = Instant::now();
    let stopped = proxy.stop();
    while http2.frame().unwrap().kind != GOAWAY {}
    // It names no last request yet, because one can be on its way.
    assert_eq!((http2.leaving, http2.last), (Some(0), Some((1 << 31) - 1)));
    let late = http2.get(&fields("GET", "/late"));
    release.send(()).unwrap();
    let answer = http2.answer(late);
    let is_in_time = whole(&answer);
    if !is_in_time {
        assert!(start.elapsed() >= SECOND, "{answer:?}");
    }
    if let Some(slow) = slow {
        let answer = http2.answer(slow);
        assert!(whole(&answer), "{answer:?}");
    }
    http2.read_to_end();
    assert_eq!(stopped.join().unwrap(), 0);
    if is_in_time {
        assert_eq!(http2.last, Some(late));
    }
    is_in_time
}

/// caddyserver/caddy 8399 and 8106.
#[test]
fn an_answer_can_take_longer_than_a_pause_in_the_upload() {
    let app = App::start(|wire, head| {
        assert_eq!(wire.body(head).unwrap(), b"abc");
        sleep(SECOND * 5 / 2);
        // In one part, because a pause in the answer has the same limit as one in the upload.
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n12345");
        true
    });
    let limits = "stream_idle_seconds = 1, response_seconds = 20";
    let (proxy, client, _certificates) = serve("lessons-upload", app.port, limits);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    http1.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc");
    let stream = http2.start(&fields("POST", "/"));
    http2.send(DATA, END, stream, "abc");
    assert_eq!(http1.response(), Some((200, "12345".into())));
    let answer = http2.answer(stream);
    assert_eq!((answer.status, answer.ended), (Some(200), true));
    assert_eq!(answer.body, b"12345");
}
