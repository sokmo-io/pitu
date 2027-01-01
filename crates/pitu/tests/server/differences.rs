//! Requests that the two engines for visitors answer in another way, with both answers
//! beside each other. `docs/configuration.md` has the same differences in words.

use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::thread::sleep;
use std::time::Duration;

use pitu::config::{Config, VisitorEngine};
use pitu_http::fields::Limits;
use pitu_http::http2::frame::Setting;
use pitu_http::http2::hpack::Decoder;

use crate::fpm::Fpm;
use crate::frames::{self, CANCEL, DATA, END, HEADERS, Http2, fields, frame};
use crate::php::Place;
use crate::secure::{Certificates, Client};
use crate::support::{
    App, CORES, PATIENCE, Proxy, eventually, file, get, header, is_own_visitor, measure, site,
    status, visitor_engine, write_config,
};

/// What a visitor gets, and what Pitu counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen<'a> {
    /// The first line. Over HTTP/2 the status, or nothing after a reset.
    line: &'a str,
    /// The `Connection` header, which HTTP/2 does not have.
    connection: &'a str,
    length: &'a str,
    kind: &'a str,
    has_date: bool,
    body: &'a str,
    /// By how much `pitu_refused_without_site_total` grew.
    refused: u64,
}

const TEXT: &str = "text/plain; charset=utf-8";
const RESET: Seen<'_> = Seen {
    line: "",
    connection: "",
    length: "",
    kind: "",
    has_date: false,
    body: "",
    refused: 0,
};
const BAD: Seen<'_> = text("HTTP/1.1 400 Bad Request", "16", "400 Bad Request\n");
const NOT_IMPLEMENTED: Seen<'_> = text(
    "HTTP/1.1 501 Not Implemented",
    "20",
    "501 Not Implemented\n",
);

/// A refusal with its short text, before a site was known.
const fn text<'a>(line: &'a str, length: &'a str, body: &'a str) -> Seen<'a> {
    Seen {
        line,
        connection: "close",
        length,
        kind: TEXT,
        has_date: true,
        body,
        refused: 1,
    }
}

/// The same over HTTP/2.
const fn text2<'a>(status: &'a str, length: &'a str, body: &'a str) -> Seen<'a> {
    Seen {
        connection: "",
        ..text(status, length, body)
    }
}

/// An answer of the application.
const fn served<'a>(line: &'a str, connection: &'a str, length: &'a str) -> Seen<'a> {
    Seen {
        line,
        connection,
        length,
        body: "ok",
        has_date: true,
        ..RESET
    }
}

const fn counted(seen: Seen<'_>, refused: u64) -> Seen<'_> {
    Seen { refused, ..seen }
}

fn refused(proxy: &Proxy) -> u64 {
    let totals = proxy.live.server_metrics(&proxy.load, None);
    totals.unwrap().refused_without_site
}

/// Answers `ok`. `/599` has a status without a reason, `/open` has no length, and `/304` has
/// the length of what it leaves out.
fn application() -> App {
    App::start(|wire, head| {
        if wire.body(head).is_err() {
            return false;
        }
        let path = head.split_whitespace().nth(1).unwrap();
        if path == "/304" {
            wire.send("HTTP/1.1 304 Not Modified\r\nContent-Length: 2\r\n\r\n");
            return true;
        }
        let (status, length) = match path {
            "/599" => ("599 ", "Content-Length: 2\r\n"),
            "/open" => ("200 OK", "Connection: close\r\n"),
            _ => ("200 OK", "Content-Length: 2\r\n"),
        };
        wire.send(format!("HTTP/1.1 {status}\r\n{length}\r\nok"));
        path != "/open"
    })
}

/// Returns what is not as expected, so that one row does not hide the next.
fn over_http1(proxy: &Proxy, request: &str, expected: Seen<'_>) -> Option<String> {
    let before = refused(proxy);
    let mut visitor = proxy.connect();
    visitor.send(request);
    let head = visitor.head().unwrap();
    let of = |name| header(&head, name).unwrap_or_default();
    let body = if request.starts_with("HEAD ") || status(&head) == 304 {
        Vec::new()
    } else if of("content-length").is_empty() && expected.length.is_empty() {
        visitor.exactly(2).unwrap()
    } else {
        visitor.body(&head).unwrap()
    };
    if of("connection").contains("close") {
        visitor.assert_closed();
    }
    let seen = Seen {
        line: head.split("\r\n").next().unwrap(),
        connection: of("connection"),
        length: of("content-length"),
        kind: of("content-type"),
        has_date: header(&head, "date").is_some(),
        body: std::str::from_utf8(&body).unwrap(),
        refused: refused(proxy) - before,
    };
    (seen != expected).then(|| format!("{request:.90?}\n{seen:?}\n{expected:?}\n"))
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table")]
fn over_http1_each_engine_answers_as_the_table_says() {
    let app = application();
    measure();
    let proxy = Proxy::start(app.port);
    let host = "Host: example.com\r\n";
    let post = format!("POST / HTTP/1.1\r\n{host}");
    let bare = |line| Seen {
        kind: "",
        ..text(line, "0", "")
    };
    let old = served("HTTP/1.0 200 OK", "", "2");
    let misdirected = text(
        "HTTP/1.1 421 Misdirected Request",
        "24",
        "421 Misdirected Request\n",
    );
    let mut wrong = String::new();
    // The request, then what it gets with hyper and with `pitu-http`.
    for (request, hyper, own) in [
        // Refused before a site is known, by Pitu with hyper and by the other engine itself.
        ("GET / HTTP/1.1\r\n\r\n".to_owned(), BAD, BAD),
        (format!("GET / HTTP/1.1\r\n{host}{host}\r\n"), BAD, BAD),
        (format!("GET * HTTP/1.1\r\n{host}\r\n"), BAD, BAD),
        (
            format!("CONNECT / HTTP/1.1\r\n{host}\r\n"),
            NOT_IMPLEMENTED,
            BAD,
        ),
        (
            "GET example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n".to_owned(),
            BAD,
            BAD,
        ),
        (
            "HEAD / HTTP/1.1\r\n\r\n".to_owned(),
            Seen { body: "", ..BAD },
            Seen { body: "", ..BAD },
        ),
        (
            format!("{post}Transfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"),
            NOT_IMPLEMENTED,
            NOT_IMPLEMENTED,
        ),
        // Pitu refuses these with both, so they count once.
        (
            "GET / HTTP/1.1\r\nHost: example.com/\r\n\r\n".to_owned(),
            BAD,
            BAD,
        ),
        (
            "GET / HTTP/1.1\r\nHost: example.net\r\n\r\n".to_owned(),
            misdirected,
            misdirected,
        ),
        // The visitor waits for 100 Continue. The first answer is also the last.
        (
            "POST / HTTP/1.1\r\nHost: example.net\r\nExpect: 100-continue\r\n\
             Content-Length: 3\r\n\r\n"
                .to_owned(),
            misdirected,
            misdirected,
        ),
        // hyper refuses these itself, and Pitu does not hear about it.
        (
            format!("{post}Content-Length: 1\r\nContent-Length: 2\r\n\r\nab"),
            counted(bare("HTTP/1.1 400 Bad Request"), 0),
            BAD,
        ),
        (
            format!("GET / HTTP/1.1\r\n{host}{}\r\n", "a: 1\r\n".repeat(100)),
            counted(bare("HTTP/1.1 431 Request Header Fields Too Large"), 0),
            text(
                "HTTP/1.1 431 Request Header Fields Too Large",
                "36",
                "431 Request Header Fields Too Large\n",
            ),
        ),
        // The version and the `Connection` header for HTTP/1.0.
        (
            format!("GET / HTTP/1.0\r\n{host}\r\n"),
            old,
            served("HTTP/1.1 200 OK", "close", "2"),
        ),
        (
            format!("GET / HTTP/1.0\r\n{host}Connection: keep-alive\r\n\r\n"),
            Seen {
                connection: "keep-alive",
                ..old
            },
            served("HTTP/1.1 200 OK", "keep-alive", "2"),
        ),
        (
            "GET / HTTP/1.0\r\nHost: example.net\r\nConnection: keep-alive\r\n\r\n".to_owned(),
            Seen {
                line: "HTTP/1.0 421 Misdirected Request",
                connection: "close, keep-alive",
                ..misdirected
            },
            misdirected,
        ),
        (
            format!("GET /open HTTP/1.0\r\n{host}Connection: keep-alive\r\n\r\n"),
            served("HTTP/1.0 200 OK", "keep-alive", ""),
            served("HTTP/1.1 200 OK", "close", ""),
        ),
        // The empty reason of the application stays. PHP can give none, see below.
        (
            get("/599"),
            served("HTTP/1.1 599 ", "", "2"),
            served("HTTP/1.1 599 ", "", "2"),
        ),
        // The length of what a 304 leaves out.
        (
            get("/304"),
            Seen { body: "", ..served("HTTP/1.1 304 Not Modified", "", "") },
            Seen { body: "", ..served("HTTP/1.1 304 Not Modified", "", "2") },
        ),
        (
            format!("{post}Content-Length: 9223372036854775808\r\n\r\n"),
            counted(
                text(
                    "HTTP/1.1 413 Payload Too Large",
                    "22",
                    "413 Payload Too Large\n",
                ),
                0,
            ),
            BAD,
        ),
        (
            format!("{post}Content-Length: 18446744073709551615\r\n\r\n"),
            counted(bare("HTTP/1.1 431 Request Header Fields Too Large"), 0),
            BAD,
        ),
        (
            format!("{post}Transfer-Encoding: chunked, chunked\r\n\r\n0\r\n\r\n"),
            NOT_IMPLEMENTED,
            BAD,
        ),
    ] {
        let expected = if is_own_visitor() { own } else { hyper };
        wrong.extend(over_http1(&proxy, &request, expected));
    }
    assert!(wrong.is_empty(), "{wrong}");
    // Nothing about bytes that are no request.
    let before = refused(&proxy);
    let mut visitor = proxy.connect();
    visitor.send("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    visitor.assert_closed();
    assert_eq!(refused(&proxy), before);
}

#[test]
fn a_request_behind_a_small_upload_survives_an_early_answer() {
    let app = App::start(|wire, head| {
        if head.starts_with("POST ") {
            wire.send("HTTP/1.1 413 Content Too Large\r\nContent-Length: 0\r\n\r\n");
            return wire.body(head).is_ok();
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut visitor = proxy.connect();
    let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc";
    visitor.send(format!("{post}{}", get("/next")));
    assert_eq!(visitor.response(), Some((413, String::new())));
    assert_eq!(visitor.response(), Some((200, "ok".into())));
    assert_eq!(app.requests(), ["POST /", "GET /next"]);
}

#[test]
fn a_new_head_limit_during_an_answer_on_a_busy_http1_connection() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no");
        if head.starts_with("GET /slow ") {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("k");
        true
    });
    let config = |kib| format!("[server]\nheader_kib = {kib}\n{}", site(app.port, ""));
    let proxy = Proxy::serve(&config(16), PATIENCE);
    let mut visitor = proxy.connect();
    visitor.send(get("/slow"));
    assert_eq!(status(&visitor.head().unwrap()), 200);
    assert_eq!(visitor.exactly(1).unwrap(), b"o");

    let path = file("next.toml");
    write_config(&path, &config(8));
    proxy.live.reload(&path).unwrap();
    // Queue the next request before hyper can give its buffers back.
    let long = "a".repeat(9 << 10);
    let next = format!("GET /next HTTP/1.1\r\nHost: example.com\r\nX-Long: {long}\r\n\r\n");
    visitor.send(&next);
    release.send(()).unwrap();
    assert_eq!(visitor.exactly(1).unwrap(), b"k");
    let expected = if is_own_visitor() { 431 } else { 200 };
    assert_eq!(visitor.response().unwrap().0, expected);
    assert_eq!(proxy.connect().ask(next).0, 431);
}

#[test]
fn only_one_engine_skips_several_empty_lines_before_a_request() {
    let app = application();
    let proxy = Proxy::start(app.port);
    let request = format!("\r\n\r\n{}", get("/"));
    let expected = if is_own_visitor() { 400 } else { 200 };
    assert_eq!(proxy.connect().ask(request).0, expected);
}

fn long_method_status(engine: VisitorEngine) -> u16 {
    match engine {
        VisitorEngine::Hyper => 200,
        VisitorEngine::PituHttp => 501,
    }
}

fn request_with_method(method: &str) -> String {
    format!("{method} / HTTP/1.1\r\nHost: example.com\r\n\r\n")
}

#[test]
fn only_one_engine_passes_a_method_longer_than_32_bytes_over_http1() {
    let app = application();
    let proxy = Proxy::start(app.port);
    let method = "A".repeat(33);
    let expected = long_method_status(visitor_engine());
    let request = request_with_method(&method);
    assert_eq!(proxy.connect().ask(request).0, expected);
    if is_own_visitor() {
        assert_eq!(app.requests(), [""; 0]);
    } else {
        assert_eq!(app.requests(), [format!("{method} /")]);
    }
}

#[test]
fn without_a_setting_both_protocols_use_the_default_visitor_engine() {
    let app = application();
    let certificates = Certificates::new("default");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = Config::parse(&site(app.port, "")).unwrap();
    let proxy = Proxy::secured_config(CORES, config, certificates.path(), PATIENCE);
    let expected = long_method_status(VisitorEngine::default());
    let method = "A".repeat(33);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(http1.ask(request_with_method(&method)).0, expected);
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields(&method, "/")), Some(expected));
}

fn serve(test: &str, config: &str) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(config, certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

#[test]
fn only_one_engine_turns_off_old_priorities_in_its_first_http2_settings() {
    const NO_RFC7540_PRIORITIES: u16 = 9;
    let app = application();
    let config = format!("[server]\nheader_kib = 8\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("settings", &config);
    let mut http2 = Http2::open(&client, &proxy);
    let first = http2.frame().unwrap();
    assert_eq!(
        (first.kind, first.flags, first.stream),
        (frames::SETTINGS, 0, 0)
    );
    assert_eq!(http2.settings[&3], 100);
    assert_eq!(http2.settings[&4], 64 << 10);
    assert_eq!(http2.settings[&6], 8 << 10);
    assert_eq!(
        http2.settings.get(&NO_RFC7540_PRIORITIES).copied(),
        is_own_visitor().then_some(1)
    );
    // The acknowledgement of our settings can come before the connection window.
    let mut update = http2.frame().unwrap();
    if update.kind == frames::SETTINGS {
        update = http2.frame().unwrap();
    }
    assert_eq!((update.kind, update.stream), (frames::WINDOW, 0));
    assert_eq!(http2.window[&0], 1 << 20);
}

#[test]
fn the_order_and_end_of_http2_answers_when_both_windows_open_together() {
    let (proxy, client, _certificates) = serve("priority", &site(8001, ""));
    // A challenge is already in memory. Neither answer can wait for the disk or an application.
    let page = "x".repeat(24 << 10);
    let _waiting = proxy
        .live
        .challenges()
        .wait("example.com", "page", &page)
        .unwrap();
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1)]);
    let [slow, urgent] = ["u=7", "u=0"].map(|priority| {
        let mut request = fields("GET", "/.well-known/acme-challenge/page");
        request.push(("priority", priority));
        let stream = http2.get(&request);
        assert_eq!(http2.first_status(stream), Some(200));
        while http2.answers[&stream].body.is_empty() {
            http2.frame().unwrap();
        }
        assert_eq!(http2.answers[&stream].body, b"x");
        stream
    });

    // Each engine has taken both bodies. One SETTINGS gives both streams room for the rest.
    let window = Setting::InitialWindowSize(32 << 10);
    http2.send(frames::SETTINGS, 0, 0, window.to_bytes());
    let mut turns = Vec::new();
    while !http2.answers[&slow].ended || !http2.answers[&urgent].ended {
        let frame = http2.frame().unwrap();
        if frame.stream == 0 {
            continue;
        }
        assert_eq!(frame.kind, DATA);
        if !frame.payload.is_empty() {
            turns.push(frame.stream);
        }
        if frame.flags & END != 0 {
            // hyper took the whole part when only one byte fit, so its end comes separately.
            assert_eq!(frame.payload.is_empty(), !is_own_visitor());
        }
    }
    for stream in [slow, urgent] {
        assert_eq!(http2.answers[&stream].body, page.as_bytes());
    }
    // Two heads and two first bytes cost four turns. The next two precede the eighth
    // turn for the oldest stream. Which stream hyper starts with does not matter.
    if is_own_visitor() {
        assert_eq!(turns[..2], [urgent, urgent]);
    } else {
        assert_ne!(turns[0], turns[1]);
    }
}

fn over_http2(
    (proxy, http2): (&Proxy, &mut Http2),
    what: &str,
    request: &[(&str, &str)],
    expected: Seen<'_>,
) -> Option<String> {
    let before = refused(proxy);
    let stream = http2.get(request);
    let mut head = Vec::new();
    loop {
        let answer = http2.answers.entry(stream).or_default();
        if answer.ended || answer.reset.is_some() {
            break;
        }
        // A lost connection is no reset.
        let frame = http2.frame().expect(what);
        if (frame.kind, frame.stream) == (HEADERS, stream) {
            let limits = Limits {
                bytes: 1 << 20,
                fields: 100,
            };
            let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
            Decoder::default()
                .read(&frame.payload, &limits, &mut Vec::new(), |field| {
                    head.push((text(field.name), text(field.value)));
                })
                .unwrap();
        }
    }
    let of = |name: &str| {
        let found = head.iter().find(|(known, _)| known == name);
        found.map_or("", |(_, value)| value)
    };
    let seen = Seen {
        line: of(":status"),
        connection: of("connection"),
        length: of("content-length"),
        kind: of("content-type"),
        has_date: !of("date").is_empty(),
        body: std::str::from_utf8(&http2.answers[&stream].body).unwrap(),
        refused: refused(proxy) - before,
    };
    (seen != expected).then(|| format!("{what}\n{seen:?}\n{expected:?}\n"))
}

const LARGE: Seen<'_> = text2("431", "36", "431 Request Header Fields Too Large\n");
const BARE_LARGE: Seen<'_> = Seen {
    line: "431",
    ..RESET
};

#[test]
fn over_http2_each_engine_answers_as_the_table_says() {
    let app = application();
    measure();
    let (proxy, client, _certificates) = serve(
        "differences",
        &format!("[server]\nheader_kib = 8\n{}", site(app.port, "")),
    );
    let plain = fields("GET", "/");
    let with = |more: &[(&'static str, &'static str)]| [&plain[..], more].concat();
    let many = |method| [fields(method, "/"), vec![("a", "1"); 101]].concat();
    let long = "x".repeat(9_000);
    let long = [&plain[..], &[("a", long.as_str())]].concat();
    let ok = served("200", "", "2");
    let bad = text2("400", "16", "400 Bad Request\n");
    let broken = counted(RESET, 1);
    let method = "A".repeat(33);
    let mut wrong = String::new();
    for (what, request, hyper, own) in [
        (
            "no host",
            plain
                .iter()
                .copied()
                .filter(|field| field.0 != ":authority")
                .collect(),
            bad,
            bad,
        ),
        ("101 headers", many("GET"), LARGE, LARGE),
        (
            "101 headers and HEAD",
            many("HEAD"),
            Seen { body: "", ..LARGE },
            Seen { body: "", ..LARGE },
        ),
        ("a head that is too large", long, BARE_LARGE, LARGE),
        ("another target", fields("GET", "*"), bad, broken),
        ("a fragment", fields("GET", "/a#b"), ok, broken),
        (
            "the same length twice",
            with(&[("content-length", "0"), ("content-length", "0")]),
            bad,
            ok,
        ),
        (
            "two lengths",
            with(&[("content-length", "0"), ("content-length", "5")]),
            RESET,
            broken,
        ),
        (
            "a long method",
            fields(&method, "/"),
            ok,
            text2("501", "20", "501 Not Implemented\n"),
        ),
    ] {
        let expected = if is_own_visitor() { own } else { hyper };
        let mut http2 = Http2::open(&client, &proxy);
        wrong.extend(over_http2((&proxy, &mut http2), what, &request, expected));
    }
    assert!(wrong.is_empty(), "{wrong}");
    // Without the end of the request, or its length would be wrong for another reason.
    for (length, hyper) in [
        ("9223372036854775808", Some(413)),
        ("10000000000000000000", None),
    ] {
        let before = refused(&proxy);
        let mut http2 = Http2::open(&client, &proxy);
        let mut request = fields("POST", "/");
        request.push(("content-length", length));
        let stream = http2.start(&request);
        let answer = http2.answer(stream);
        let expected = if is_own_visitor() {
            (None, 1)
        } else {
            (hyper, 0)
        };
        assert_eq!(
            (answer.status, refused(&proxy) - before),
            expected,
            "{length}"
        );
        if answer.status.is_none() {
            assert_eq!(answer.reset, Some(frames::PROTOCOL_ERROR), "{length}");
        }
    }
}

#[test]
fn a_space_at_either_end_of_an_http2_value() {
    let app = application();
    let (proxy, client, _certificates) = serve("spaces", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    for value in [" left", "right "] {
        let before = app.heads().len();
        let mut request = fields("GET", "/");
        request.push(("x-test", value));
        let stream = http2.get(&request);
        let answer = http2.answer(stream);
        let heads = app.heads();
        if is_own_visitor() {
            assert_eq!(answer.status, None);
            assert_eq!(answer.reset, Some(frames::PROTOCOL_ERROR));
            assert_eq!(heads.len(), before);
        } else {
            assert_eq!(answer.status, Some(200));
            assert_eq!(heads.len(), before + 1);
            // header() trims the very spaces we want to see on the wire.
            assert!(heads[before].contains(&format!("\r\nx-test: {value}\r\n")));
        }
        assert_eq!(http2.status(&fields("GET", "/next")), Some(200));
    }
}

#[test]
fn a_cookie_in_many_parts_over_http2() {
    let app = application();
    let (proxy, client, _certificates) = serve("cookies", &site(app.port, ""));
    // The four pseudo-headers also count towards the 300 fields of pitu-http.
    for (parts, hyper, own) in [
        (296, 200, 200),
        (297, 200, 431),
        (300, 200, 431),
        (301, 200, 431),
    ] {
        let cookies: Vec<_> = (0..parts).map(|i| format!("c{i}=1")).collect();
        let mut request = fields("GET", "/");
        request.extend(cookies.iter().map(|part| ("cookie", part.as_str())));
        let before = app.heads().len();
        let mut http2 = Http2::open(&client, &proxy);
        let expected = if is_own_visitor() { own } else { hyper };
        assert_eq!(http2.status(&request), Some(expected), "{parts} parts");
        let heads = app.heads();
        if expected == 200 {
            assert_eq!(heads.len(), before + 1);
            assert_eq!(
                header(&heads[before], "cookie"),
                Some(cookies.join("; ").as_str())
            );
        } else {
            assert_eq!(heads.len(), before);
        }
    }
}

#[test]
fn a_head_one_byte_over_the_http2_limit_ends_only_its_request() {
    let app = application();
    measure();
    let config = format!("[server]\nheader_kib = 8\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("head-limit", &config);
    // Each call to over_http2 reads the answer with a fresh header table.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(1, 0)]);
    let plain = fields("GET", "/");
    // RFC 9113, section 6.5.2 counts 32 bytes per field, including pseudo-headers.
    let used: usize = plain
        .iter()
        .map(|(name, value)| 32 + name.len() + value.len())
        .sum();
    let room = 8 * 1024 - used - 32 - "x-fill".len();
    let ok = served("200", "", "2");
    let large = if is_own_visitor() { LARGE } else { BARE_LARGE };
    for (what, size, expected) in [
        ("one byte under", room - 1, ok),
        ("one byte over", room + 1, large),
        ("after the refusal", 0, ok),
    ] {
        let filler = "x".repeat(size);
        let mut request = plain.clone();
        request.push(("x-fill", &filler));
        if let Some(wrong) = over_http2((&proxy, &mut http2), what, &request, expected) {
            panic!("{wrong}");
        }
    }
    assert_eq!(app.requests(), ["GET /", "GET /"]);
}

#[test]
fn cancelling_one_http2_upload_leaves_the_other_open() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("cancel", &site(app.port, ""));
    let mut http2 = Http2::open(&client, &proxy);
    let cancel = http2.start(&fields("POST", "/cancel"));
    let keep = http2.start(&fields("POST", "/keep"));
    http2.send(DATA, 0, cancel, "one");
    http2.send(DATA, 0, keep, "two");
    eventually("both uploads are open", || proxy.load.requests.count() == 2);

    http2.send(frames::RESET, 0, cancel, CANCEL.to_be_bytes());
    eventually("one upload is left", || proxy.load.requests.count() == 1);
    http2.send(DATA, END, keep, " more");
    let answer = http2.answer(keep);
    assert_eq!((answer.status, answer.ended), (Some(200), true));
    assert_eq!(answer.body, b"two more");
    eventually("both uploads are over", || proxy.load.requests.count() == 0);
    drop(http2);
    proxy.assert_settles(1);
}

/// RFC 9110, section 8.6: refuse it, or send it on once.
#[test]
fn a_length_that_is_repeated_never_reaches_the_application_twice() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("repeated", &site(app.port, ""));
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let length = "Content-Length: 3\r\n";
    let request = format!("POST / HTTP/1.1\r\nHost: example.com\r\n{length}{length}\r\nabc");
    assert_eq!(http1.ask(request), (200, "abc".into()));

    let mut http2 = Http2::open(&client, &proxy);
    let mut request = fields("POST", "/");
    request.extend([("content-length", "3"); 2]);
    let stream = http2.start(&request);
    http2.send(DATA, END, stream, "abc");
    let answer = http2.answer(stream);
    let status = if is_own_visitor() { 200 } else { 400 };
    assert_eq!(answer.status, Some(status));

    let heads = app.heads();
    assert_eq!(heads.len(), if is_own_visitor() { 2 } else { 1 });
    for head in heads {
        let lines = head.to_ascii_lowercase();
        assert_eq!(lines.matches("content-length:").count(), 1, "{head}");
        assert_eq!(header(&head, "content-length"), Some("3"));
    }
}

#[test]
fn a_status_of_php_without_a_reason_has_two_forms() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        asked.answer("Status: 599\r\n\r\nok");
    });
    let proxy = place.serve(&fpm);
    let mut visitor = proxy.connect();
    visitor.send(get("/"));
    let head = visitor.head().unwrap();
    let expected = if is_own_visitor() {
        "HTTP/1.1 599 "
    } else {
        "HTTP/1.1 599 <none>"
    };
    assert_eq!(head.split("\r\n").next(), Some(expected));
}

/// Only a whole value counts with hyper, and only the last line.
#[test]
fn an_expectation_among_others_gets_its_word_from_one_engine() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    for expect in [
        "Expect: 100-continue, other\r\n",
        "Expect: 100-continue\r\nExpect: other\r\n",
    ] {
        let mut visitor = proxy.connect();
        visitor.send(format!(
            "POST / HTTP/1.1\r\nHost: example.com\r\n{expect}Content-Length: 3\r\n\r\n"
        ));
        if is_own_visitor() {
            assert_eq!(status(&visitor.head().unwrap()), 100, "{expect}");
        } else {
            // A word that came by now would be in front of the answer.
            sleep(Duration::from_millis(300));
        }
        visitor.send("abc");
        assert_eq!(visitor.response(), Some((200, "abc".into())), "{expect}");
    }
}

/// A head that never ends takes the other requests with it, because nothing else can
/// arrive on that connection. hyper has no limit while a request is open.
#[test]
fn half_a_head_beside_an_open_request_ends_the_connection_with_one_engine() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        true
    });
    let config = format!("[server]\nheader_seconds = 1\n{}", site(app.port, ""));
    let (proxy, client, _certificates) = serve("half", &config);
    let mut http2 = Http2::open(&client, &proxy);
    let slow = http2.get(&fields("GET", "/"));
    app.wait_for_request();
    http2.wire.send(&frame(HEADERS, 0, slow + 2, &[0; 50])[..20]);
    if is_own_visitor() {
        let answer = http2.answer(slow);
        assert_eq!((answer.status, http2.leaving.is_some()), (None, true));
        release.send(()).unwrap();
        return;
    }
    sleep(Duration::from_secs(3));
    release.send(()).unwrap();
    assert_eq!(http2.answer(slow).status, Some(200));
}
