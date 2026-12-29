//! What reaches a visitor when the writer or reader pauses or disappears.

use std::sync::Mutex;
use std::sync::mpsc::channel;

use zlib_rs::{Inflate, InflateFlush, Status};

use crate::fpm::Fpm;
use crate::frames::{CANCEL, Http2, RESET, WINDOW, fields};
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, eventually, header, site, status};

fn request(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: example.com\r\nAccept-Encoding: gzip\r\n\r\n")
}

fn get(path: &str) -> Vec<(&str, &str)> {
    let mut request = fields("GET", path);
    request.push(("accept-encoding", "gzip"));
    request
}

fn decoded(bytes: &[u8], size: usize, complete: bool) -> Vec<u8> {
    if bytes.is_empty() && !complete {
        return Vec::new();
    }
    let mut decoder = Inflate::new(true, 31);
    let mut output = vec![0; size + 1];
    let status = decoder
        .decompress(bytes, &mut output, InflateFlush::NoFlush)
        .unwrap();
    assert_eq!(status == Status::StreamEnd, complete);
    assert_eq!(decoder.total_in(), bytes.len() as u64);
    output.truncate(usize::try_from(decoder.total_out()).unwrap());
    output
}

#[test]
fn files_php_and_applications_round_trip_on_both_protocols() {
    let place = Place::new();
    let page = "hello, visitor! ".repeat(32);
    place.write("public/page.txt", &page);
    let long = page.repeat(300);
    place.write("public/book.txt", &long);
    let php = long.clone();
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        asked.say("Content-Type: text/plain\r\n\r\n");
        asked.say(&php);
        asked.end();
    });
    let application = long.clone();
    let app = App::start(move |wire, _| {
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
            application.len()
        ));
        wire.send(&application);
        true
    });
    let certs = Certificates::new("gzip");
    let client = certs.issue("example.com", &["example.com"]);
    let config = place.config(&fpm.socket)
        + &format!("[[sites.paths]]\nprefix = '/app'\nport = {}\n", app.port);
    let proxy = Proxy::secured(&config, certs.path(), PATIENCE);
    let mut h2 = Http2::open(&client, &proxy);
    for (path, expected) in [
        ("/page.txt", &page),
        ("/book.txt", &long),
        ("/php", &long),
        ("/app", &long),
    ] {
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        wire.send(request(path));
        let head = wire.head().unwrap();
        assert_eq!(status(&head), 200, "{path}");
        assert_eq!(header(&head, "content-encoding"), Some("gzip"));
        assert_eq!(header(&head, "vary"), Some("Accept-Encoding"));
        let bytes = wire.body(&head).unwrap();
        if path == "/page.txt" {
            assert_eq!(
                header(&head, "content-length")
                    .unwrap()
                    .parse::<usize>()
                    .unwrap(),
                bytes.len()
            );
            wire.send(request(path).replacen("GET", "HEAD", 1));
            let headers = wire.head().unwrap();
            assert_eq!(header(&headers, "content-length"), None);
            assert_eq!(header(&headers, "content-encoding"), None);
            assert_eq!(header(&headers, "etag"), header(&head, "etag"));
        } else {
            assert_eq!(header(&head, "content-length"), None);
        }
        assert_eq!(decoded(&bytes, expected.len(), true), expected.as_bytes());
        let stream = h2.get(&get(path));
        let answer = h2.answer(stream);
        assert!(answer.ended && answer.reset.is_none(), "{path}");
        assert_eq!(
            decoded(&answer.body, expected.len(), true),
            expected.as_bytes()
        );
    }
}

fn slow_application() -> (App, std::sync::mpsc::Sender<()>) {
    let (received, next) = channel();
    let next = Mutex::new(next);
    let app = App::start(move |wire, head| {
        let events = head.starts_with("GET /events ");
        let kind = if events {
            "text/event-stream"
        } else {
            "text/html"
        };
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n"
        ));
        let wait = || next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wait();
        for _ in 0..3 {
            wire.send("3\r\nabc\r\n");
            wait();
        }
        if head.starts_with("GET /cut ") {
            return false;
        }
        wire.send("0\r\n\r\n");
        true
    });
    (app, received)
}

#[test]
fn each_piece_is_readable_before_the_next_and_a_cut_never_ends_well() {
    let (app, received) = slow_application();
    let (php_received, php_next) = channel();
    let php_next = Mutex::new(php_next);
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        let cut = asked.names["REQUEST_URI"] == "/cut";
        let length = if cut { "Content-Length: 512\r\n" } else { "" };
        asked.say(format!("Content-Type: text/html\r\n{length}\r\n"));
        let wait = || php_next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wait();
        for _ in 0..3 {
            asked.say("abc");
            wait();
        }
        asked.end();
    });
    let place = Place::new();
    let certs = Certificates::new("pieces");
    let client = certs.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certs.path(), PATIENCE);
    let php = Proxy::secured(&place.config(&fpm.socket), certs.path(), PATIENCE);
    for (proxy, received, path) in [
        (&proxy, &received, "/page"),
        (&proxy, &received, "/events"),
        (&proxy, &received, "/cut"),
        (&php, &php_received, "/page"),
        (&php, &php_received, "/cut"),
    ] {
        let plain = path == "/events";
        let read = |bytes: &[u8]| {
            if plain {
                bytes.to_vec()
            } else {
                decoded(bytes, 9, false)
            }
        };
        let mut wire = client.connect(proxy, "example.com").unwrap();
        wire.send(request(path));
        let head = wire.head().unwrap();
        assert_eq!(
            header(&head, "content-encoding"),
            (!plain).then_some("gzip")
        );
        let mut bytes = Vec::new();
        for n in 1..=3 {
            received.send(()).unwrap();
            while read(&bytes).len() < n * 3 {
                let part = wire.chunk().unwrap();
                assert_ne!(part, b"");
                bytes.extend(part);
            }
            assert_eq!(read(&bytes), b"abc".repeat(n));
        }
        received.send(()).unwrap();
        if path == "/cut" {
            assert!(wire.body(&head).is_err());
        } else {
            bytes.extend(wire.body(&head).unwrap());
            if !plain {
                assert_eq!(decoded(&bytes, 9, true), b"abcabcabc");
            }
        }
        let mut h2 = Http2::open(&client, proxy);
        let stream = h2.get(&get(path));
        assert_eq!(h2.first_status(stream), Some(200));
        for n in 1..=3 {
            received.send(()).unwrap();
            while read(&h2.answers[&stream].body).len() < n * 3 {
                h2.frame().unwrap();
                assert!(!h2.answers[&stream].ended);
            }
            assert_eq!(read(&h2.answers[&stream].body), b"abc".repeat(n));
        }
        received.send(()).unwrap();
        let answer = h2.answer(stream);
        assert_eq!(answer.ended, path != "/cut");
        assert_eq!(answer.reset.is_some(), path == "/cut");
        if path == "/page" {
            assert_eq!(decoded(&answer.body, 9, true), b"abcabcabc");
        }
    }
}

#[test]
fn slow_streams_share_the_limit_and_cancel_returns_a_compressor() {
    let place = Place::new();
    let page = "hello".repeat(200);
    place.write("public/small.txt", &page);
    // More compressed bytes than the engine may queue for a stream with a closed window.
    let mut seed = 1_u32;
    let large: String = (0..262_144)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            char::from(b' ' + seed.to_le_bytes()[0] % 90)
        })
        .collect();
    place.write("public/large.txt", &large);
    place.write("public/changed.txt", &large);
    let fpm = Fpm::page(1, "missing");
    let certs = Certificates::new("slow");
    let client = certs.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certs.path(), PATIENCE);
    let mut h2 = Http2::with_settings(&client, &proxy, &[(4, 1)]);
    let mut slow = Vec::new();
    for _ in 0..64 {
        let stream = h2.get(&get("/large.txt"));
        assert_eq!(h2.first_status(stream), Some(200));
        slow.push(stream);
    }
    let visit = || {
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        wire.send(request("/small.txt"));
        let head = wire.head().unwrap();
        let bytes = wire.body(&head).unwrap();
        (head, bytes)
    };
    let (plain, body) = visit();
    assert_eq!(header(&plain, "content-encoding"), None);
    assert_eq!(body, page.as_bytes());
    h2.send(RESET, 0, slow.pop().unwrap(), CANCEL.to_be_bytes());
    eventually("the cancelled request left", || {
        proxy.load.requests.count() == 63
    });
    let (gzip, bytes) = visit();
    assert_eq!(header(&gzip, "content-encoding"), Some("gzip"));
    assert_eq!(decoded(&bytes, page.len(), true), page.as_bytes());
    for name in ["etag", "vary"] {
        assert_eq!(header(&plain, name), header(&gzip, name));
    }
    let last = slow.pop().unwrap();
    for stream in slow {
        h2.send(RESET, 0, stream, CANCEL.to_be_bytes());
    }
    for stream in [0, last] {
        h2.send(WINDOW, 0, stream, 524_288_u32.to_be_bytes());
    }
    let answer = h2.answer(last);
    assert!(answer.ended);
    assert_eq!(decoded(&answer.body, large.len(), true), large.as_bytes());

    // Only one byte of stream credit. The file cannot be read to the end yet.
    let changed = h2.get(&get("/changed.txt"));
    assert_eq!(h2.first_status(changed), Some(200));
    place.write("public/changed.txt", "");
    h2.send(WINDOW, 0, changed, 524_288_u32.to_be_bytes());
    let cut = h2.answer(changed);
    assert!(!cut.ended && cut.reset.is_some());
    assert!(
        large
            .as_bytes()
            .starts_with(&decoded(&cut.body, large.len(), false))
    );
}
