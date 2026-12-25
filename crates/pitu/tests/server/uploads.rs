//! Uploads that go on after the application has answered.

use std::io::Write;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::frames::{DATA, END, Http2, fields};
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, get, header, is_own_visitor, site,
};

const SECOND: Duration = Duration::from_secs(1);
/// More than all buffers on the way.
const LARGE: usize = 24 << 20;
const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

/// An application that answers every request at once. It reads nothing of an upload, and
/// closes the connection when it is told to.
fn hasty() -> (App, Sender<()>) {
    let (close, told) = channel();
    let told = Mutex::new(told);
    let app = App::start(move |wire, head| {
        wire.send(DONE);
        if head.starts_with("POST") {
            let _ = told.lock().unwrap().recv();
        }
        head.starts_with("GET")
    });
    (app, close)
}

/// Send the head of an upload, and wait for its answer.
fn answered(proxy: &Proxy, bytes: usize) -> Wire {
    let mut client = proxy.connect();
    client.send(format!(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {bytes}\r\n\r\n"
    ));
    assert_eq!(client.response(), Some((200, String::new())));
    client
}

/// Send the body from another thread until it is there or nobody wants it.
fn send_body(client: &Wire, bytes: usize) -> thread::JoinHandle<bool> {
    let mut socket = client.stream().try_clone().unwrap();
    thread::spawn(move || socket.write_all(&vec![b'u'; bytes]).is_ok())
}

#[test]
fn an_upload_has_its_place_until_it_is_over() {
    let (app, close) = hasty();
    let certificates = Certificates::new("upload-place");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = "[server]\nmax_connections = 2\n".to_owned() + &site(app.port, "");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let streams = [0; 2].map(|_| http2.start(&fields("POST", "/")));
    for stream in streams {
        assert_eq!(http2.answer(stream).status, Some(200));
    }
    assert_eq!(proxy.load.requests.count(), 2);
    assert_eq!(http2.status(&fields("GET", "/")), Some(503));
    // The place of one is free again. The application still has its connection.
    http2.send(DATA, END, streams[0], "abc");
    eventually("one upload is over", || proxy.load.requests.count() == 1);
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    http2.send(DATA, END, streams[1], "abc");
    eventually("both are over", || proxy.load.requests.count() == 0);
    drop((http2, close));
    proxy.assert_settles(1);
}

#[test]
fn an_answer_has_its_place_until_it_is_over() {
    let (go_on, told) = channel();
    let told = Mutex::new(told);
    let app = App::start(move |wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc");
        let _ = told.lock().unwrap().recv();
        wire.send("def");
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 3\r\n\r\nabc");
    let head = client.head().unwrap();
    assert_eq!(client.exactly(3).unwrap(), b"abc", "{head}");
    sleep(SECOND / 5);
    assert_eq!(proxy.load.requests.count(), 1);
    go_on.send(()).unwrap();
    assert_eq!(client.exactly(3).unwrap(), b"def");
    eventually("the answer is over", || proxy.load.requests.count() == 0);
}

/// The last bytes can be on their way when Pitu has read the whole upload.
#[test]
fn an_application_that_has_answered_gets_the_last_bytes_too() {
    let (done, whole) = channel();
    let app = App::start(move |wire, head| {
        wire.send(DONE);
        sleep(SECOND);
        let length: usize = header(head, "content-length").unwrap().parse().unwrap();
        done.send((length, wire.exactly(length).is_ok())).unwrap();
        false
    });
    let proxy = Proxy::start(app.port);
    let clients: Vec<_> = (1..=40)
        .map(|step| {
            let bytes = step * (64 << 10);
            let client = answered(&proxy, bytes);
            (send_body(&client, bytes), client)
        })
        .collect();
    let all: Vec<_> = clients.iter().map(|_| whole.recv_timeout(PATIENCE).unwrap()).collect();
    let cut: Vec<_> = all.iter().filter(|(_, is_whole)| !is_whole).collect();
    assert!(cut.is_empty(), "{cut:?}");
    for (sending, _) in clients {
        assert!(sending.join().unwrap());
    }
}

#[test]
fn an_application_that_has_answered_must_go_on_reading() {
    for limits in [
        "response_seconds = 3, stream_idle_seconds = 60",
        "response_seconds = 60, stream_idle_seconds = 3",
    ] {
        let (app, _close) = hasty();
        let proxy = Proxy::with_limits(app.port, limits);
        let client = answered(&proxy, LARGE);
        let start = Instant::now();
        let sending = send_body(&client, LARGE);
        eventually("the upload ends", || proxy.load.requests.count() == 0);
        let after = start.elapsed();
        assert!(after > SECOND * 5 / 2 && after < SECOND * 12, "{after:?}");
        // Pitu reads what is left, so the client can have sent everything.
        sending.join().unwrap();
        drop(client);
        proxy.assert_settles(0);
    }
}

#[test]
fn an_application_that_reads_slowly_gets_the_whole_upload() {
    const PART: usize = 256 << 10;
    let (done, whole) = channel();
    let app = App::start(move |wire, _| {
        wire.send(DONE);
        let parts = (0..LARGE / PART).take_while(|_| {
            sleep(SECOND / 12);
            wire.exactly(PART).is_ok()
        });
        done.send(parts.count()).unwrap();
        false
    });
    // The whole upload takes longer than the limit, and no pause comes near it.
    let proxy = Proxy::with_limits(app.port, "response_seconds = 4, stream_idle_seconds = 4");
    let start = Instant::now();
    let client = answered(&proxy, LARGE);
    let sending = send_body(&client, LARGE);
    let parts = whole.recv_timeout(PATIENCE * 3).unwrap();
    let after = start.elapsed();
    assert_eq!(parts, LARGE / PART, "after {after:?}");
    assert!(after > SECOND * 6, "{after:?}");
    assert!(sending.join().unwrap());
    drop(client);
    proxy.assert_settles(0);
}

#[test]
fn a_slow_client_can_finish_an_upload_that_was_answered() {
    let (done, whole) = channel();
    let app = App::start(move |wire, _| {
        wire.send(DONE);
        done.send(wire.exactly(9).is_ok()).unwrap();
        false
    });
    let proxy = Proxy::with_limits(app.port, "response_seconds = 2, stream_idle_seconds = 2");
    let mut client = answered(&proxy, 9);
    for _ in 0..3 {
        // The limits of the application do not count for it.
        sleep(SECOND * 3);
        client.send("abc");
    }
    assert!(whole.recv_timeout(PATIENCE).unwrap());
    drop(client);
    proxy.assert_settles(0);
}

#[test]
fn every_end_of_an_upload_gives_its_place_back_once() {
    // The client leaves, the application leaves, or Pitu stops.
    for end in 0..3 {
        let (app, close) = hasty();
        let config = site(app.port, "response_seconds = 4");
        let proxy = Proxy::serve(&config, SECOND);
        let load = Arc::clone(&proxy.load);
        let client = answered(&proxy, LARGE);
        let sending = send_body(&client, LARGE);
        sleep(SECOND / 2);
        assert_eq!(load.requests.count(), 1, "{end}");
        match end {
            0 => client.stream().shutdown(std::net::Shutdown::Both).unwrap(),
            1 => close.send(()).unwrap(),
            _ => drop(proxy.stop().join().unwrap()),
        }
        eventually(&format!("the place is free after end {end}"), || load.requests.count() == 0);
        sending.join().unwrap();
        drop((client, close));
        // Given back twice, it would be a very large number.
        sleep(SECOND / 5);
        assert_eq!(load.requests.count(), 0, "{end}");
    }
}

#[test]
fn a_connection_can_go_on_after_a_hundred_early_answers() {
    let (app, close) = hasty();
    let certificates = Certificates::new("upload-many");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let streams: Vec<_> = (0..100)
        .map(|_| {
            let stream = http2.start(&fields("POST", "/"));
            assert_eq!(http2.answer(stream).status, Some(200), "{stream}");
            stream
        })
        .collect();
    assert_eq!(proxy.load.requests.count(), 100);
    for stream in streams {
        http2.send(DATA, END, stream, "abc");
    }
    eventually("the uploads are over", || proxy.load.requests.count() == 0);
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    drop((http2, close));
}

/// An application that answers every request at once. Of an upload it reads `bytes`, and
/// then it says whether all of them came, and after which time.
fn reading(bytes: usize) -> (App, Receiver<(bool, Duration)>) {
    let (done, whole) = channel();
    let app = App::start(move |wire, head| {
        wire.send(DONE);
        if head.starts_with("GET") {
            return true;
        }
        wire.stream().set_read_timeout(Some(SECOND * 60)).unwrap();
        let start = Instant::now();
        let is_whole = wire.exactly(bytes).is_ok();
        done.send((is_whole, start.elapsed())).unwrap();
        false
    });
    (app, whole)
}

/// The time for the head of the next request begins after the upload.
#[test]
fn an_upload_after_its_answer_can_take_longer_than_a_head() {
    let (app, whole) = reading(7);
    let config = "[server]\nheader_seconds = 1\nidle_seconds = 4\n".to_owned();
    let proxy = Proxy::serve(&(config + &site(app.port, "")), PATIENCE);
    let mut client = answered(&proxy, 7);
    for _ in 0..7 {
        sleep(SECOND * 3 / 4);
        // It fails when Pitu has closed the connection, and then the upload is not whole.
        let _ = client.try_send("a");
    }
    assert!(whole.recv_timeout(PATIENCE).unwrap().0);
    // Now it is a connection without a request, and has the time of one.
    sleep(SECOND * 3 / 2);
    assert_eq!(client.ask(get("/")), (200, String::new()));
    let start = Instant::now();
    client.assert_closed();
    let quiet = start.elapsed();
    assert!((SECOND * 3..SECOND * 12).contains(&quiet), "{quiet:?}");
    proxy.assert_settles(1);
}

/// Nothing but the end of the upload tells the connection that it is unused now.
#[test]
fn a_connection_is_unused_after_an_upload_that_ended_last() {
    let (app, whole) = reading(3);
    let config = "[server]\nheader_seconds = 1\nidle_seconds = 2\n".to_owned();
    let proxy = Proxy::serve(&(config + &site(app.port, "")), PATIENCE);
    let mut client = answered(&proxy, 3);
    sleep(SECOND * 3);
    client.send("abc");
    let start = Instant::now();
    assert!(whole.recv_timeout(PATIENCE).unwrap().0);
    client.assert_closed();
    let quiet = start.elapsed();
    assert!((SECOND..SECOND * 12).contains(&quiet), "{quiet:?}");
    proxy.assert_settles(0);
}

#[test]
fn the_end_of_an_upload_says_nothing_about_the_next_one() {
    let (app, whole) = reading(6);
    let config = "[server]\nheader_seconds = 1\nidle_seconds = 1\n".to_owned();
    let proxy = Proxy::serve(&(config + &site(app.port, "")), PATIENCE);
    let mut client = answered(&proxy, 6);
    client.send("abcde");
    sleep(SECOND / 10);
    // The end of the first one and the next head in one packet.
    client.send("fPOST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 6\r\n\r\n");
    assert_eq!(client.response(), Some((200, String::new())));
    for _ in 0..6 {
        sleep(SECOND * 3 / 4);
        let _ = client.try_send("a");
    }
    for _ in 0..2 {
        assert!(whole.recv_timeout(PATIENCE).unwrap().0);
    }
}

#[test]
fn a_head_that_begins_with_the_end_of_an_upload_has_its_time() {
    if !is_own_visitor() {
        // hyper does not say that it has a part of the next head already.
        return;
    }
    let (app, whole) = reading(1);
    let config = "[server]\nheader_seconds = 10\nidle_seconds = 1\n".to_owned();
    let proxy = Proxy::serve(&(config + &site(app.port, "")), PATIENCE);
    let mut client = answered(&proxy, 1);
    client.send("aGET / HT");
    sleep(SECOND * 2);
    client.send("TP/1.1\r\nHost: example.com\r\n\r\n");
    assert_eq!(client.response(), Some((200, String::new())));
    assert!(whole.recv_timeout(PATIENCE).unwrap().0);
}

/// Neither the time without a request counts for it, nor the one of the answer.
#[test]
fn an_upload_over_http2_can_go_on_after_its_answer() {
    let (app, whole) = reading(9);
    let certificates = Certificates::new("upload-later");
    let client = certificates.issue("example.com", &["example.com"]);
    let limits = "response_seconds = 2, stream_idle_seconds = 2";
    let config = "[server]\nidle_seconds = 2\n".to_owned() + &site(app.port, limits);
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let mut head = fields("POST", "/");
    head.push(("content-length", "9"));
    let stream = http2.start(&head);
    assert_eq!(http2.answer(stream).status, Some(200));
    for part in ["abc", "def", "ghi"] {
        // Longer than a connection has that Pitu asked to go.
        sleep(SECOND * 3);
        let end = if part == "ghi" { END } else { 0 };
        let _ = http2.try_send(DATA, end, stream, part);
    }
    assert!(whole.recv_timeout(PATIENCE).unwrap().0);
    let start = Instant::now();
    http2.read_to_end();
    let quiet = start.elapsed();
    assert!(quiet < SECOND * 15, "{quiet:?}");
    drop(http2);
    proxy.assert_settles(0);
}

#[test]
fn a_client_that_stops_after_its_answer_is_too_slow() {
    // The rate is not a setting, so this test takes as long as the grace.
    let (app, whole) = reading(9);
    let certificates = Certificates::new("upload-stops");
    let client = certificates.issue("example.com", &["example.com"]);
    let server = "[server]\nheader_seconds = 3\nidle_seconds = 3\n".to_owned();
    let config = server + &site(app.port, "");
    let plain = Proxy::serve(&config, PATIENCE);
    let secured = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http1 = answered(&plain, 9);
    http1.send("abc");
    let mut http2 = Http2::open(&client, &secured);
    let mut head = fields("POST", "/");
    head.push(("content-length", "9"));
    let stream = http2.start(&head);
    assert_eq!(http2.answer(stream).status, Some(200));
    http2.send(DATA, 0, stream, "abc");
    for _ in 0..2 {
        let (is_whole, after) = whole.recv_timeout(SECOND * 60).unwrap();
        assert!(!is_whole);
        assert!((SECOND * 19..SECOND * 40).contains(&after), "{after:?}");
    }
    http1.assert_closed();
    // Pitu ends this one too, and does not wait for its client.
    let start = Instant::now();
    http2.read_to_end();
    let quiet = start.elapsed();
    assert!(quiet < SECOND * 15, "{quiet:?}");
    plain.assert_settles(0);
    secured.assert_settles(0);
}
