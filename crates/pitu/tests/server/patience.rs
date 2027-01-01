//! How long bytes wait for a visitor who does not take them, with every engine.

use std::future::{Future, poll_fn};
use std::io::{ErrorKind, Read, Write};
use std::pin::pin;
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use pitu::config;
use pitu::records::Records;
use pitu::streams::BODIES;
use pitu::watch::{Alarm, Watch, Watched};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConnection, RootCertStore, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use crate::frames::{CANCEL, DATA, END, HEADERS, Http2, SETTINGS, WINDOW, fields};
use crate::issue::{KINDS, issue};
use crate::secure::{Certificates, Client};
use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, get, header, is_own, is_own_visitor, shorten_patience, shorten_patience_apart,
    site, status,
};

const MS: Duration = Duration::from_millis(1);
/// What a visitor gets here in place of a minute. It has to take 30,000 bytes in it.
const SHORT: Duration = Duration::from_secs(2);
/// Longer than that, with the time in which Pitu reads on.
const LONGER: Duration = Duration::from_secs(5);

const FIRST_WINDOW: u16 = 4;
/// Below the first window of a stream, and more than one record.
const PAGE: usize = 60_000;

/// The head of an answer with `length` bytes.
fn head(length: u64) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n")
}

/// Answers pages, a download without an end, slow answers, quiet events and uploads.
fn app() -> App {
    App::start(|wire: &mut Wire, request: &str| {
        let path = request.split(' ').nth(1).unwrap();
        match path {
            "/page" => {
                // The visitor can give it up.
                let _ = wire.try_send([head(60_000).into_bytes(), vec![b'a'; PAGE]].concat());
            }
            // A page that comes when the socket is full.
            "/late" => {
                sleep(MS * 300);
                let _ = wire.try_send([head(60_000).into_bytes(), vec![b'a'; PAGE]].concat());
            }
            "/slow" => {
                sleep(LONGER);
                wire.send(head(4) + "slow");
            }
            "/events" => {
                wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
                wire.send("5\r\nfirst\r\n");
                sleep(LONGER);
                wire.send("4\r\nlast\r\n0\r\n\r\n");
            }
            "/upload" => {
                let length = header(request, "content-length").unwrap().parse();
                let _ = wire.exactly(length.unwrap());
                return false;
            }
            "/early" => {
                wire.send(head(2_000) + &"b".repeat(2_000));
                let length = header(request, "content-length").unwrap().parse();
                let _ = wire.exactly(length.unwrap());
                return false;
            }
            // Without a length, and with a date that stays the same. Pitu has to know that
            // the connection closes, or it sends the next request on it.
            "/200" | "/204" | "/304" => {
                let status = &path[1..];
                wire.send(format!(
                    "HTTP/1.1 {status} Fine\r\nConnection: close\r\n\
                     Date: Fri, 25 Dec 2026 00:00:00 GMT\r\n\r\n"
                ));
                return false;
            }
            "/small" => wire.send(head(2_000) + &"b".repeat(2_000)),
            _ => {
                wire.send(head(1 << 40));
                while wire.stream().write_all(&[b'a'; 1 << 14]).is_ok() {}
                return false;
            }
        }
        true
    })
}

fn serve(test: &str, port: u16) -> (Proxy, Client, Certificates) {
    serve_apart(test, port, SHORT)
}

fn serve_apart(test: &str, port: u16, socket: Duration) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com"]);
    shorten_patience_apart(SHORT, socket);
    let proxy = Proxy::secured(&site(port, ""), certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

/// Take `bytes` every 100 ms for as long as Pitu keeps the only request open. Returns how
/// long that was, and at most three times as long as it waits.
///
/// Only Pitu knows when it gives up. The visitor still has bytes in its system then.
fn take<S: Read>(proxy: &Proxy, socket: &mut S, bytes: usize) -> Duration {
    eventually("the request is open", || proxy.load.requests.count() == 1);
    let start = Instant::now();
    let mut some = vec![0; bytes];
    while start.elapsed() < SHORT * 3 && proxy.load.requests.count() > 0 {
        sleep(MS * 100);
        if socket.read_exact(&mut some).is_err() {
            break;
        }
    }
    start.elapsed()
}

#[test]
fn an_answer_that_nobody_takes_ends_alone_and_gives_its_place_back() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-alone", app.port);
    // The visitor allows nothing until it says so for a stream.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 0)]);
    let waiting: Vec<_> = (0..5)
        .map(|_| http2.get(&fields("GET", "/page")))
        .collect();
    eventually("the requests are open", || proxy.load.requests.count() == 5);
    let start = Instant::now();
    for &stream in &waiting {
        let answer = http2.answer(stream);
        assert_eq!((answer.status, answer.reset), (Some(200), Some(CANCEL)));
        assert_eq!(answer.body, b"");
    }
    let elapsed = start.elapsed();
    assert!((SHORT / 2..LONGER).contains(&elapsed), "{elapsed:?}");
    eventually("the places are free", || {
        proxy.load.requests.count() == 0
    });
    // The connection stays, and an answer that is taken arrives whole.
    let taken = http2.get(&fields("GET", "/page"));
    http2.allow(taken, 1 << 20);
    let answer = http2.answer(taken);
    assert_eq!((answer.body.len(), answer.ended), (PAGE, true));
    assert_eq!(http2.leaving, None);
    drop(http2);
    proxy.assert_settles(4);
}

#[test]
fn a_part_of_an_answer_keeps_its_place_until_it_left() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-places", app.port);
    let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 1)]);
    let streams: Vec<_> = (0..50)
        .map(|_| http2.get(&fields("GET", "/page")))
        .collect();
    for &stream in &streams {
        http2.first_status(stream);
    }
    let start = Instant::now();
    // The application is done with them long before that.
    sleep(SHORT / 2);
    if start.elapsed() < SHORT * 3 / 4 {
        assert_eq!(proxy.load.requests.count(), 50);
    }
    // One is taken as a whole, and the others are given up.
    http2.allow(streams[7], 1 << 20);
    for &stream in &streams {
        let answer = http2.answer(stream);
        let (size, reset) = if stream == streams[7] {
            (PAGE, None)
        } else {
            (1, Some(CANCEL))
        };
        assert_eq!((answer.body.len(), answer.reset), (size, reset), "{stream}");
    }
    assert_eq!(proxy.load.connections.count(), 1);
    drop(http2);
    // Unused connections to the application stay for a while.
    proxy.assert_settles(streams.len());
}

#[test]
fn a_window_that_becomes_smaller_later_holds_nothing_up_for_ever() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-smaller", app.port);
    let mut http2 = Http2::open(&client, &proxy);
    let first = http2.get(&fields("GET", "/page"));
    assert_eq!(http2.answer(first).body.len(), PAGE);
    // The window of the connection has room for the start of this one.
    let second = http2.get(&fields("GET", "/page"));
    while http2.answers.get(&second).map_or(0, |one| one.body.len()) < 65_535 - PAGE {
        http2.frame().unwrap();
    }
    http2.send(SETTINGS, 0, 0, [0, 4, 0, 0, 0, 0]);
    http2.allow(0, 1 << 20);
    // Another one is quiet, and goes on after that.
    let events = http2.get(&fields("GET", "/events"));
    http2.allow(events, 100);
    let answer = http2.answer(second);
    assert_eq!((answer.body.len(), answer.reset), (65_535 - PAGE, Some(CANCEL)));
    assert_eq!(http2.answer(events).body, b"firstlast");
    assert_eq!(http2.leaving, None);
    drop(http2);
    proxy.assert_settles(4);
}

#[test]
fn uploads_end_beside_an_answer_that_fills_the_socket() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-uploads", app.port);
    let settings = [(FIRST_WINDOW, (1 << 31) - 1)];
    let mut http2 = Http2::with_settings(&client, &proxy, &settings);
    http2.settle();
    http2.allow(0, 1 << 30);
    http2.get(&fields("GET", "/download"));
    let mut upload = fields("POST", "/upload");
    upload.push(("content-length", "1000000"));
    for _ in 0..4 {
        let stream = http2.start(&upload);
        // All of them fit in the first window of the connection.
        http2.send(DATA, 0, stream, vec![b'a'; 16_000]);
    }
    eventually("the requests are open", || proxy.load.requests.count() == 5);
    let start = Instant::now();
    eventually("the visitor is gone", || {
        proxy.load.requests.count() == 0 && proxy.load.connections.count() == 0
    });
    let elapsed = start.elapsed();
    assert!(elapsed < LONGER * 2 + SHORT, "{elapsed:?}");
}

/// The time of an upload stands still while Pitu lets nobody send. A visitor who does not read
/// never hears that this is over, and gets no more time from that.
#[test]
fn uploads_without_a_window_end_when_their_visitor_does_not_read() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-no-window", app.port);
    // Beside a full socket, the system can need seconds for the uploads. Then Pitu is done with
    // the visitor before all of them are there, and that says nothing.
    let visitor = (0..5).find_map(|_| fill_the_window(&proxy, &client));
    let _visitor = visitor.expect("the uploads are always too late");
    let start = Instant::now();
    eventually("the visitor is gone", || {
        proxy.load.requests.count() == 0 && proxy.load.connections.count() == 0
    });
    let elapsed = start.elapsed();
    assert!(elapsed < LONGER * 2 + SHORT, "{elapsed:?}");
}

/// A visitor who reads nothing of a download, and whose uploads use up their window. None if
/// Pitu closed the connection before they were there.
fn fill_the_window(proxy: &Proxy, client: &Client) -> Option<Http2> {
    let settings = [(FIRST_WINDOW, (1 << 31) - 1)];
    let mut http2 = Http2::with_settings(client, proxy, &settings);
    http2.settle();
    http2.allow(0, 1 << 30);
    // All of the window for its uploads. The answer to a `PING` can come before it.
    while http2.window[&0] < BODIES as usize {
        http2.frame().unwrap();
    }
    http2.get(&fields("GET", "/download"));
    // The socket is full after that.
    sleep(SHORT / 4);
    let mut upload = fields("POST", "/upload");
    upload.push(("content-length", "1000000"));
    let mut sent = 0;
    for _ in 0..20 {
        let stream = http2.try_start(&upload).ok()?;
        for size in [1 << 14, 1 << 10, 1 << 5, 1] {
            while http2.try_part(stream, &vec![b'a'; size]).ok()? {
                sent += size;
            }
        }
    }
    assert_eq!(sent, BODIES as usize, "the window is used up");
    let mut are_open = false;
    eventually("the requests are open or the visitor is gone", || {
        are_open = proxy.load.requests.count() == 21;
        are_open || proxy.load.connections.count() == 0
    });
    are_open.then_some(http2)
}

#[test]
fn a_download_over_http1_ends_unless_enough_of_it_is_taken() {
    let app = app();
    let (secured, client, _certificates) = serve("patience-download", app.port);
    shorten_patience(SHORT);
    let plain = Proxy::start(app.port);
    // Bytes in 100 ms, and whether that is enough. The system reports room in larger steps,
    // so neither is close to the limit of 1,500.
    for (bytes, stays) in [(0, false), (100, false), (200_000, true)] {
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut wire = plain.connect();
                wire.send(get("/download"));
                let open = take(&plain, wire.socket_mut(), bytes);
                assert_eq!(open >= SHORT * 3, stays, "{bytes} plain: {open:?}");
            });
            scope.spawn(|| {
                let mut wire = client.connect(&secured, "example.com").unwrap();
                wire.send(get("/download"));
                let open = take(&secured, wire.socket_mut(), bytes);
                assert_eq!(open >= SHORT * 3, stays, "{bytes} secured: {open:?}");
            });
        });
        plain.assert_settles(0);
        secured.assert_settles(0);
    }
}

#[test]
fn quiet_events_and_a_slow_application_have_their_time() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-quiet", app.port);
    shorten_patience(SHORT);
    let plain = Proxy::start(app.port);
    thread::scope(|scope| {
        for path in ["/events", "/slow"] {
            let plain = &plain;
            scope.spawn(move || {
                let mut wire = plain.connect();
                wire.send(get(path));
                let head = wire.head().unwrap();
                assert_eq!(status(&head), 200);
                let body = if path == "/slow" {
                    wire.body(&head).unwrap()
                } else {
                    [wire.chunk().unwrap(), wire.chunk().unwrap()].concat()
                };
                let expected = if path == "/slow" { "slow" } else { "firstlast" };
                assert_eq!(body, expected.as_bytes());
            });
        }
        // Both at once, with windows that have just room for them.
        let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 9)]);
        let events = http2.get(&fields("GET", "/events"));
        let slow = http2.get(&fields("GET", "/slow"));
        assert_eq!(http2.answer(slow).body, b"slow");
        assert_eq!(http2.answer(events).body, b"firstlast");
        assert_eq!(http2.leaving, None);
    });
}

#[test]
fn an_answer_that_nobody_takes_ends_alone_beside_its_upload() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-early", app.port);
    let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 1)]);
    let events = http2.get(&fields("GET", "/events"));
    http2.allow(events, 100);
    let mut upload = fields("POST", "/early");
    upload.push(("content-length", "1000000"));
    let early = http2.start(&upload);
    http2.send(DATA, 0, early, [b'u'; 1_000]);
    assert_eq!(http2.first_status(early), Some(200));
    // The upload is not at fault, and it goes on.
    for _ in 0..15 {
        sleep(SHORT / 20);
        http2.send(DATA, 0, early, [b'u'; 1_000]);
    }
    let answer = http2.answer(early);
    assert_eq!((answer.body.len(), answer.reset), (1, Some(CANCEL)));
    // The application hears that nothing follows.
    eventually("only the events are open", || proxy.load.requests.count() == 1);
    assert_eq!(http2.answer(events).body, b"firstlast");
    assert_eq!(http2.leaving, None);
    drop(http2);
    proxy.assert_settles(4);
}

#[test]
fn an_answer_without_a_body_ends_with_its_head_beside_a_download() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-bodyless", app.port);
    // Without a memory for fields, so that equal heads have equal bytes.
    let settings = [(1, 0), (FIRST_WINDOW, 1 << 20)];
    let mut http2 = Http2::with_settings(&client, &proxy, &settings);
    let cases = [("HEAD", "/200"), ("GET", "/204"), ("GET", "/304")];
    let heads = |http2: &mut Http2| {
        cases.map(|(method, path)| {
            let stream = http2.get(&fields(method, path));
            loop {
                let frame = http2.frame().unwrap();
                if (frame.kind, frame.stream) == (HEADERS, stream) {
                    let status = http2.answers[&stream].status;
                    assert_eq!(frame.flags & END, END, "{method} {path}: {status:?}");
                    return frame.payload;
                }
            }
        })
    };
    // The first head also says that nothing is remembered.
    heads(&mut http2);
    let alone = heads(&mut http2);
    let download = http2.get(&fields("GET", "/download"));
    // The window of the connection is used up, and the engine has more than that.
    while http2.answers.get(&download).map_or(0, |one| one.body.len()) < 65_535 {
        http2.frame().unwrap();
    }
    assert_eq!(heads(&mut http2), alone);
}

#[test]
fn answers_that_wait_behind_others_have_time_while_these_are_taken() {
    const COUNT: usize = 100;
    let app = app();
    let (proxy, client, _certificates) = serve("patience-behind", app.port);
    let mut http2 = Http2::open(&client, &proxy);
    // Use up the first window of the connection.
    let page = http2.get(&fields("GET", "/page"));
    assert_eq!(http2.answer(page).body.len(), PAGE);
    let streams: Vec<_> = (0..COUNT)
        .map(|_| http2.get(&fields("GET", "/small")))
        .collect();
    let start = Instant::now();
    let mut allowed = 65_535 - PAGE;
    while http2.answers.values().filter(|one| one.ended).count() <= COUNT {
        let taken: usize = http2.answers.values().map(|one| one.body.len()).sum();
        if taken - PAGE == allowed {
            // 40,000 bytes each second, where 15,000 are enough.
            sleep(MS * 100);
            http2.allow(0, 4_000);
            allowed += 4_000;
        }
        http2.frame().unwrap();
    }
    assert!(start.elapsed() > SHORT * 2);
    for stream in streams {
        let answer = &http2.answers[&stream];
        assert_eq!((answer.body.len(), answer.reset), (2_000, None));
    }
    assert_eq!(http2.leaving, None);
}

#[test]
fn answers_that_nobody_takes_end_beside_a_slow_download() {
    const COUNT: usize = 99;
    let app = app();
    // The download fills the socket, and here only the time of the others counts.
    let (proxy, client, _certificates) = serve_apart("patience-beside", app.port, SHORT * 30);
    let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 0)]);
    http2.settle();
    http2.allow(0, 1 << 30);
    let download = http2.get(&fields("GET", "/download"));
    http2.allow(download, 1 << 30);
    for _ in 0..COUNT {
        http2.get(&fields("GET", "/page"));
    }
    eventually("the requests are open", || {
        proxy.load.requests.count() == COUNT + 1
    });
    // The download is always a little behind, so the socket is full nearly all of the time.
    let mut taken = 0;
    let mut take = |http2: &mut Http2| {
        sleep(MS * 2);
        let frame = http2.frame().expect("the download goes on");
        if (frame.kind, frame.stream) == (DATA, download) {
            taken += frame.payload.len();
            http2.answers.remove(&download);
        }
        if taken >= 1 << 20 {
            let more = u32::try_from(taken).unwrap();
            http2.allow(0, more);
            http2.allow(download, more);
            taken = 0;
        }
    };
    let start = Instant::now();
    while proxy.load.requests.count() > 1 {
        // Their time runs at a tenth of its speed.
        assert!(start.elapsed() < SHORT * 10 + LONGER, "they keep their places");
        take(&mut http2);
    }
    let elapsed = start.elapsed();
    assert!(elapsed > SHORT, "{elapsed:?}");
    for _ in 0..500 {
        take(&mut http2);
    }
    let given_up = |http2: &Http2| {
        let answers = http2.answers.values();
        answers.filter(|one| one.reset == Some(CANCEL)).count()
    };
    // The news about them stands behind the part of the download that the system holds. That
    // can be more than 500 frames.
    for _ in 0..5000 {
        if given_up(&http2) == COUNT {
            break;
        }
        take(&mut http2);
    }
    assert_eq!(given_up(&http2), COUNT);
    assert_eq!(proxy.load.requests.count(), 1);
    assert_eq!(http2.leaving, None);
}

#[test]
fn a_window_that_becomes_smaller_keeps_no_places_beside_a_download() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-shrinks", app.port);
    let settings = [(FIRST_WINDOW, 1 << 20)];
    let mut http2 = Http2::with_settings(&client, &proxy, &settings);
    http2.settle();
    http2.allow(0, 1 << 30);
    for _ in 0..5 {
        http2.get(&fields("GET", "/late"));
    }
    let download = http2.get(&fields("GET", "/download"));
    http2.allow(download, 1 << 30);
    // The visitor reads nothing for a moment, so the pages wait behind the socket.
    sleep(MS * 600);
    http2.send(SETTINGS, 0, 0, [0, 4, 0, 0, 0, 0]);
    // It only takes the download from now on, as fast as it can.
    let start = Instant::now();
    let mut taken = 0;
    while proxy.load.requests.count() > 1 {
        // With hyper only the connection watches them, and it says goodbye first.
        assert!(start.elapsed() < LONGER * 2, "the pages keep their places");
        let Ok(frame) = http2.frame() else { break };
        if (frame.kind, frame.stream) == (DATA, download) {
            taken += 1 << 14;
            http2.answers.remove(&download);
        }
        if taken >= 1 << 20 {
            let more = u32::to_be_bytes(taken);
            let allowed = [0, download].map(|stream| http2.try_send(WINDOW, 0, stream, more));
            if allowed.iter().any(Result::is_err) {
                break;
            }
            taken = 0;
        }
    }
}

#[test]
fn a_visitor_that_holds_up_all_answers_has_to_go() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-all", app.port);
    let mut http2 = Http2::open(&client, &proxy);
    for _ in 0..4 {
        http2.get(&fields("GET", "/page"));
    }
    let start = Instant::now();
    // It reads all that it gets, and never allows more.
    while http2.frame().is_ok() {}
    let elapsed = start.elapsed();
    assert!((SHORT / 2..LONGER * 2 + SHORT).contains(&elapsed), "{elapsed:?}");
    assert!(http2.leaving.is_some(), "nobody said goodbye");
    let taken: usize = http2.answers.values().map(|one| one.body.len()).sum();
    assert_eq!(taken, 65_535);
    proxy.assert_settles(4);
}

#[test]
fn a_large_answer_without_a_length_arrives_whole() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        for size in [1, 70_000, 9, 65_535, 300_000] {
            wire.send(format!("{size:x}\r\n{}\r\n", "c".repeat(size)));
        }
        wire.send("0\r\n\r\n");
        true
    });
    let (proxy, client, _certificates) = serve("patience-whole", app.port);
    for window in [1, 1_000, 65_535, 1 << 20] {
        let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, window)]);
        http2.allow(0, 1 << 30);
        let before = app.connections();
        for _ in 0..3 {
            let stream = http2.get(&fields("GET", "/"));
            http2.first_status(stream);
            http2.allow(stream, 1 << 20);
            let answer = http2.answer(stream);
            assert_eq!((answer.body.len(), answer.reset), (435_545, None), "{window}");
            assert!(answer.body.iter().all(|&byte| byte == b'c'));
        }
        // One connection to the application serves all three, so each came back in time. The
        // next visitor can be on another core, which has its own.
        assert!(app.connections() <= before + 1);
        assert_eq!(http2.leaving, None);
    }
}

#[test]
fn a_websocket_whose_visitor_does_not_read_stays() {
    if !is_own() {
        return;
    }
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 101 Sure\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n");
        let _ = wire.stream().write_all(&vec![b'a'; 20 << 20]);
        false
    });
    shorten_patience(SHORT);
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(
        "GET / HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
    );
    assert_eq!(status(&client.head().unwrap()), 101);
    sleep(LONGER);
    assert_eq!(client.exactly(20 << 20).unwrap().len(), 20 << 20);
    client.assert_closed();
}

#[test]
fn a_request_behind_a_download_that_nobody_takes_buys_no_time() {
    let app = app();
    shorten_patience(SHORT);
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send(get("/download"));
    client.head().unwrap();
    let start = Instant::now();
    while proxy.load.requests.count() > 0 {
        assert!(start.elapsed() < LONGER, "it is still open");
        // One more, a byte at a time.
        if let Err(error) = client.try_send("G") {
            let closed = [ErrorKind::BrokenPipe, ErrorKind::ConnectionReset];
            assert!(closed.contains(&error.kind()), "{error}");
            break;
        }
        sleep(MS * 50);
    }
    proxy.assert_settles(0);
}

#[test]
fn the_end_of_an_answer_comes_with_its_last_part_if_the_window_has_room() {
    let app = app();
    let (proxy, client, _certificates) = serve("patience-end", app.port);
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/small"));
    let last = loop {
        let frame = http2.frame().unwrap();
        if frame.stream == stream && frame.flags & END != 0 {
            break frame;
        }
    };
    assert_eq!(http2.answers[&stream].status, Some(200));
    assert_eq!(http2.answers[&stream].body, [b'b'; 2_000]);
    assert_eq!((last.kind, last.payload.is_empty()), (DATA, false));
}

/// Like [`serve`], with these limits and all of the time that a visitor has.
fn serve_with(test: &str, port: u16, server: &str, limits: &str) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com"]);
    let config = format!("[server]\n{server}\n{}", site(port, limits));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

#[test]
fn a_part_that_leaves_slowly_is_not_a_quiet_answer() {
    let app = app();
    let (proxy, client, _certificates) =
        serve_with("patience-part", app.port, "", "stream_idle_seconds = 1");
    let mut http2 = Http2::with_settings(&client, &proxy, &[(FIRST_WINDOW, 1_000)]);
    let stream = http2.get(&fields("GET", "/page"));
    http2.first_status(stream);
    let start = Instant::now();
    for _ in 0..15 {
        sleep(MS * 200);
        http2.allow(stream, 1_000);
    }
    http2.allow(stream, 1 << 20);
    let answer = http2.answer(stream);
    assert_eq!((answer.body.len(), answer.reset), (PAGE, None));
    assert!(start.elapsed() > MS * 2_500);
}

#[test]
fn an_answer_that_the_application_finished_can_wait_for_the_others() {
    if is_own_visitor() {
        // There `stream_idle_seconds` also counts while an answer waits for its turn.
        return;
    }
    let app = app();
    let (proxy, client, _certificates) =
        serve_with("patience-turn", app.port, "", "stream_idle_seconds = 1");
    let mut http2 = Http2::open(&client, &proxy);
    let first = http2.get(&fields("GET", "/page"));
    assert_eq!(http2.answer(first).body.len(), PAGE);
    let second = http2.get(&fields("GET", "/page"));
    // The window of the connection is the reason, and not the one of the answer.
    sleep(MS * 2_500);
    http2.allow(0, 1 << 20);
    let answer = http2.answer(second);
    assert_eq!((answer.body.len(), answer.reset), (PAGE, None));
}

#[test]
fn a_connection_whose_last_answer_still_leaves_is_not_idle() {
    let app = app();
    let (proxy, client, _certificates) =
        serve_with("patience-idle", app.port, "idle_seconds = 1", "");
    let mut http2 = Http2::open(&client, &proxy);
    let first = http2.get(&fields("GET", "/page"));
    assert_eq!(http2.answer(first).body.len(), PAGE);
    let second = http2.get(&fields("GET", "/page"));
    http2.first_status(second);
    // The last part alone takes longer than a quiet connection has.
    for _ in 0..PAGE / 4_000 {
        sleep(MS * 500);
        http2.allow(0, 4_000);
    }
    let answer = http2.answer(second);
    assert_eq!((answer.body.len(), answer.reset), (PAGE, None));
    assert_eq!(http2.leaving, None);
    // After that it is.
    while http2.frame().is_ok() {}
    assert!(http2.leaving.is_some());
}

/// A pipe with TLS on it. The visitor finished the handshake and only takes bytes now.
async fn secured_pipe() -> (DuplexStream, Records<DuplexStream>) {
    let (der, _, key) = issue(&KINDS[0], &["example.com"]);
    let certificate = CertificateDer::from(der);
    let mut roots = RootCertStore::empty();
    roots.add(certificate.clone()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let client = Client {
        roots: Arc::new(roots),
        ..Client::default()
    };
    let (mut visitor, socket) = duplex(1_000);
    let handshake = async {
        let name = "example.com".try_into().unwrap();
        let mut session = ClientConnection::new(client.config(), name).unwrap();
        let mut some = [0; 1_000];
        loop {
            let mut hello = Vec::new();
            while session.wants_write() {
                session.write_tls(&mut hello).unwrap();
            }
            visitor.write_all(&hello).await.unwrap();
            if !session.is_handshaking() {
                return visitor;
            }
            let size = visitor.read(&mut some).await.unwrap();
            session.read_tls(&mut &some[..size]).unwrap();
            session.process_new_packets().unwrap();
        }
    };
    let config = Arc::new(config);
    let (visitor, records) = tokio::join!(handshake, Records::accept(socket, |_| Some(config)));
    (visitor, records.unwrap())
}

#[tokio::test(start_paused = true)]
async fn bytes_that_wait_in_tls_count_when_they_leave() {
    // Bytes in a second, where 170 are enough, and whether the visitor stays.
    for (bytes, stays) in [(0, false), (100, false), (200, true), (2_000, true)] {
        let (mut visitor, records) = secured_pipe().await;
        let watch = Arc::new(Watch::new(&config::Server::default()));
        watch.answering(Duration::from_secs(3_600));
        let mut socket = Watched::new(records, Arc::clone(&watch));
        let taking = async {
            let mut some = vec![0; bytes];
            for _ in 0..500 {
                tokio::time::sleep(MS * 1_000).await;
                visitor.read_exact(&mut some).await.unwrap();
            }
        };
        let answering = async {
            let answer = vec![b'a'; 1 << 20];
            let mut writing = pin!(socket.write_all(&answer));
            let mut alarm = Alarm::default();
            poll_fn(|cx| {
                assert!(writing.as_mut().poll(cx).is_pending());
                alarm.poll(cx, watch.deadline().unwrap())
            })
            .await;
        };
        let stayed = tokio::select! {
            () = taking => true,
            () = answering => false,
        };
        assert_eq!(stayed, stays, "{bytes}");
    }
}
