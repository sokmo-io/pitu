//! The limits of a PHP site on both sides of a large exchange.

use std::fmt::Write;
use std::sync::Mutex;
use std::sync::mpsc::channel;

use crate::fpm::Fpm;
use crate::frames::{CANCEL, Http2, RESET, fields};
use crate::php::{Place, config, post};
use crate::secure::{Certificates, Client};
use crate::support::{PATIENCE, Proxy, get, header, status};

const MIB: usize = 1 << 20;

fn serve(place: &Place, fpm: &Fpm, limits: &str) -> (Proxy, Client, Certificates) {
    let certs = Certificates::new("php-streams");
    let client = certs.issue("example.com", &["example.com", "shop.example.com"]);
    let site = config(&place.0.join("public"), &fpm.socket, limits);
    let proxy = Proxy::secured(&site, certs.path(), PATIENCE);
    (proxy, client, certs)
}

/// The script waits for the visitor before writing any more. One write can span several frames.
fn read_until(http2: &mut Http2, stream: u32, bytes: usize) {
    while http2
        .answers
        .get(&stream)
        .is_none_or(|a| a.body.len() < bytes)
    {
        http2.frame().unwrap();
        if let Some(answer) = http2.answers.get(&stream) {
            assert!(!answer.ended && answer.reset.is_none());
        }
    }
    assert_eq!(http2.answers[&stream].status, Some(200));
}

#[test]
fn a_form_at_the_limit_can_have_a_larger_answer() {
    let place = Place::new();
    let (go, next) = channel();
    let next = Mutex::new(next);
    let body: Vec<_> = (0..=250_u8).cycle().take(MIB).collect();
    let expected = body.clone();
    let fpm = Fpm::start(1, move |asked| {
        assert_eq!(asked.names["CONTENT_LENGTH"], MIB.to_string());
        let mut at = 0;
        while let Some(part) = asked.part().unwrap() {
            assert!(expected[at..].starts_with(&part));
            at += part.len();
        }
        assert_eq!(at, MIB);
        assert!(asked.say(format!("Content-Length: {}\r\n\r\nstart", MIB + 5)));
        next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        assert!(asked.say(&expected));
        asked.end();
    });
    let (proxy, client, _certs) = serve(&place, &fpm, "body_mib = 1");

    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    http1.send(post(&format!("Content-Length: {MIB}\r\n"), ""));
    http1.send(&body);
    let head = http1.head().unwrap();
    assert_eq!(status(&head), 200);
    assert_eq!(
        header(&head, "content-length"),
        Some((MIB + 5).to_string().as_str())
    );
    assert_eq!(http1.exactly(5).unwrap(), b"start");
    go.send(()).unwrap();
    assert!(http1.exactly(MIB).unwrap() == body);
    drop(http1);

    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.start(&fields("POST", "/form"));
    http2.upload(stream, &body);
    http2.last_part(stream, &[]);
    read_until(&mut http2, stream, 5);
    assert_eq!(http2.answers[&stream].body, b"start");
    go.send(()).unwrap();
    for window in [0, stream] {
        http2.allow(window, u32::try_from(MIB).unwrap());
    }
    let answer = http2.answer(stream);
    assert!(answer.ended && answer.reset.is_none());
    assert!(answer.body[5..] == body);
    drop(http2);
    proxy.assert_settles(0);
}

#[test]
fn one_byte_over_the_limit_never_reaches_php_over_http2() {
    let place = Place::new();
    let fpm = Fpm::page(1, "unexpected");
    let (proxy, client, _certs) = serve(&place, &fpm, "body_mib = 1");
    for announced in [true, false] {
        let mut http2 = Http2::open(&client, &proxy);
        let length = (MIB + 1).to_string();
        let mut request = fields("POST", "/form");
        if announced {
            request.push(("content-length", &length));
        }
        let stream = http2.start(&request);
        if !announced {
            http2.upload(stream, &vec![b'x'; MIB]);
            http2.last_part(stream, b"x");
        }
        assert_eq!(http2.answer(stream).status, Some(413));
    }
    proxy.assert_settles(0);
    assert_eq!(fpm.connections(), 0);
}

#[test]
fn cancelling_an_event_stream_frees_php_on_the_same_http2_connection() {
    let place = Place::new();
    let (go, next) = channel();
    let next = Mutex::new(next);
    let (closed, gone) = channel();
    let fpm = Fpm::start(2, move |asked| {
        asked.body();
        if asked.names["REQUEST_URI"] == "/late" {
            asked.wait_for_close();
            return;
        }
        if asked.names["REQUEST_URI"] == "/" {
            asked.answer("\r\nfree");
            return;
        }
        asked.say("Content-Type: text/event-stream\r\n\r\n");
        for number in 0..3 {
            assert!(asked.say(format!("data: {number}\n\n")));
            next.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        asked.wait_for_close();
        closed.send(()).unwrap();
    });
    let (proxy, client, _certs) = serve(
        &place,
        &fpm,
        "response_seconds = 1, stream_idle_seconds = 10",
    );
    let mut http2 = Http2::open(&client, &proxy);
    let mut request = fields("GET", "/events");
    request.push(("accept-encoding", "gzip, zstd"));
    let stream = http2.get(&request);
    let mut events = String::new();
    for number in 0..3 {
        write!(events, "data: {number}\n\n").unwrap();
        read_until(&mut http2, stream, events.len());
        assert_eq!(http2.answers[&stream].body, events.as_bytes());
        if number == 0 {
            // Let a whole response timeout pass between two events.
            assert_eq!(http2.status(&fields("GET", "/late")), Some(504));
        }
        go.send(()).unwrap();
    }
    http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
    gone.recv_timeout(PATIENCE).unwrap();
    let other = http2.get(&fields("GET", "/"));
    assert_eq!(http2.answer(other).body, b"free");
    drop(http2);
    proxy.assert_settles(0);
}

#[test]
fn a_quiet_script_times_out_before_and_after_the_head() {
    let place = Place::new();
    let fpm = Fpm::start(2, |asked| {
        asked.body();
        if asked.names["REQUEST_URI"] == "/events" {
            asked.say("Content-Type: text/event-stream\r\n\r\ndata: one\n\n");
        }
        // Empty records keep the socket busy but send the visitor nothing.
        asked.wait_for_close();
    });
    let (proxy, client, _certs) = serve(
        &place,
        &fpm,
        "response_seconds = 1, stream_idle_seconds = 2",
    );
    let mut http2 = Http2::open(&client, &proxy);
    let events = http2.get(&fields("GET", "/events"));
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    http1.send(get("/events"));
    let head = http1.head().unwrap();
    assert_eq!(status(&head), 200);
    assert_eq!(header(&head, "transfer-encoding"), Some("chunked"));
    let event = b"data: one\n\n";
    let mut received = Vec::new();
    while received.len() < event.len() {
        let part = http1.chunk().unwrap();
        assert_ne!(part.len(), 0);
        received.extend(part);
    }
    assert_eq!(received, event);
    http1.assert_closed();
    let answer = http2.answer(events);
    assert_eq!(answer.status, Some(200));
    assert_eq!(answer.body, event);
    assert!(!answer.ended && answer.reset.is_some());
    assert!(http2.is_answered_now());
    let mut other = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(other.ask(get("/late")).0, 504);
    drop((http1, http2, other));
    proxy.assert_settles(0);
}

#[test]
fn a_stalled_upload_times_out_before_php_hears_of_it() {
    let place = Place::new();
    let fpm = Fpm::page(1, "unexpected");
    let (proxy, client, _certs) = serve(&place, &fpm, "stream_idle_seconds = 2");
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    let part = vec![b'x'; 128 * 1024];
    http1.send(post(&format!("Content-Length: {MIB}\r\n"), ""));
    http1.send(&part);
    let stream = http2.start(&fields("POST", "/form"));
    http2.upload(stream, &part);
    assert_eq!(http1.response().unwrap().0, 408);
    assert_eq!(http2.answer(stream).status, Some(408));
    drop((http1, http2));
    proxy.assert_settles(0);
    assert_eq!(fpm.connections(), 0);
}
