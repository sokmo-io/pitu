//! What a visitor can do to a server, and where it ends. Issue 83 has the list.
//!
//! Every limit has a second side in `traffic.rs`: visitors that must never meet it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use http::{Request, StatusCode};
use pitu_http::http2::frame::{PREFACE, Setting, flag, kind, write};
use pitu_http::http2::{Deadline, Error, Limit, Limits, Rule, Why};
use pitu_http::visitor::Upload;

use crate::server::{Answer, Got, Io, SECOND, Server, Tap, data, raw, usual, whole};

const CANCEL: u32 = 8;
const ENHANCE_YOUR_CALM: u32 = 11;

/// What the connection itself keeps, by the sum in RFC 0005.
const MOST_MEMORY: usize = 1_900 * 1024;

fn reset(stream: u32) -> Vec<u8> {
    raw(kind::RST_STREAM, 0, stream, &CANCEL.to_be_bytes())
}

fn window(stream: u32, by: u32) -> Vec<u8> {
    raw(kind::WINDOW_UPDATE, 0, stream, &by.to_be_bytes())
}

/// The connection ended because of this limit, and the visitor was told.
fn ended_by(server: &mut Server) -> Limit {
    let got = server.got();
    let is_told = matches!(got.last(), Some(Got::Goaway(_, ENHANCE_YOUR_CALM)));
    assert!(is_told, "{:?}", got.last());
    assert_eq!(server.connection.open(), 0);
    match server.end() {
        Err(Error::Limit(limit)) => limit,
        other => panic!("{other:?}"),
    }
}

/// Requests that go on forever, and how many of them started.
fn counted() -> (Server, Rc<Cell<u32>>) {
    let count = Rc::new(Cell::new(0));
    let started = Rc::clone(&count);
    let server = Server::new(move |_| {
        started.set(started.get() + 1);
        std::future::pending::<Answer>()
    });
    (server, count)
}

#[test]
fn requests_that_are_reset_at_once() {
    let (mut server, count) = counted();
    let mut bytes = Vec::new();
    for number in 0..2_000 {
        let stream = 2 * number + 1;
        bytes.extend(server.head(stream, "GET", "/", &[], true));
        bytes.extend(reset(stream));
    }
    server.send(&bytes);
    assert_eq!(ended_by(&mut server), Limit::Resets);
    assert_eq!(count.get(), 200);
}

/// A proxy has requests of many visitors in one connection. What one of them drops or does
/// not take must not end it for the others, and the caller counts that.
#[test]
fn one_of_many_visitors_drops_requests() {
    let (server, _) = counted();
    let mut server = server.change(|old| old.shared(true).limited(|_| SECOND * 5));
    server.request(1, "GET", "/", &[]);
    for number in 1..2_000 {
        let stream = 2 * number + 1;
        let mut bytes = server.head(stream, "GET", "/", &[], true);
        bytes.extend(reset(stream));
        server.send(&bytes);
    }
    assert!(!server.is_shut());
    assert_eq!(server.connection.open(), 1);
    // The proxy itself has to keep the rules.
    let mut bytes = Vec::new();
    for number in 2_000..2_100 {
        let stream = 2 * number + 1;
        bytes.extend(server.head(stream, "GET", "/", &[], true));
        bytes.extend(window(stream, 0));
    }
    server.send(&bytes);
    assert_eq!(ended_by(&mut server), Limit::Resets);
}

#[test]
fn one_of_many_visitors_takes_no_answers() {
    let server = Server::new(usual);
    let mut server = server.change(|old| old.shared(true).limited(|_| SECOND * 5));
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    for number in 0..600 {
        server.get(2 * number + 1, "/size/1000");
        if number % 100 == 99 {
            assert_eq!(server.connection.open(), 100);
            server.wait(SECOND * 5);
            assert_eq!(server.connection.open(), 0);
        }
    }
    assert!(server.ended.is_none() && !server.is_shut());
}

thread_local! {
    /// The answers that ended because their application was quiet.
    static QUIET: Cell<u32> = const { Cell::new(0) };
}

/// The caller counts what the visitors drop, so it has to know what is not their doing.
#[test]
fn an_answer_hears_that_its_application_was_too_quiet() {
    for (what, path, window, is_dropped, quiet) in [
        ("the application gives nothing", "/quiet", 1_000, false, 1),
        ("quiet with a shut window", "/quiet", 0, false, 1),
        ("the visitor takes nothing", "/size/10", 0, false, 0),
        ("the visitor drops a quiet one", "/quiet", 1_000, true, 0),
    ] {
        QUIET.set(0);
        let server = Server::new(|request: Request<Upload>| async move {
            if request.uri().path() == "/quiet" {
                return Tap::default().answer();
            }
            usual(request).await
        });
        let mut server = server.change(|old| {
            let old = old.shared(true).limited(|_| SECOND * 5);
            old.keeping(|_, why| QUIET.set(QUIET.get() + u32::from(why == Why::Quiet)))
        });
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(window)]));
        server.get(1, path);
        assert_eq!(server.connection.open(), 1, "{what}");
        if is_dropped {
            server.send(&reset(1));
        } else {
            server.wait(SECOND * 5);
        }
        assert_eq!(
            (server.connection.open(), QUIET.get()),
            (0, quiet),
            "{what}"
        );
    }
}

/// The next part is there. Nobody asks for it while the output is full.
#[test]
fn an_answer_behind_a_full_socket_was_not_quiet() {
    QUIET.set(0);
    let tap = Tap::default();
    let shared = tap.clone();
    let server = Server::new(move |_| {
        let answer = shared.answer();
        async move { answer }
    });
    let mut server = server.change(|old| {
        let old = old.shared(true).limited(|_| SECOND * 5);
        old.keeping(|_, why| QUIET.set(QUIET.get() + u32::from(why == Why::Quiet)))
    });
    server.get(1, "/");
    server.set_room(0);
    tap.give(vec![0; 16 * 1024 - 9]);
    tap.give("next");
    server.run();
    server.wait(SECOND * 5);
    assert_eq!((server.connection.open(), QUIET.get()), (0, 0));
}

/// An answer that the application had to work for makes up for a request that was dropped,
/// and a refusal does not.
#[test]
fn refusals_between_requests_that_are_reset() {
    // An answer can also come before the end of its upload. Then the visitor can drop that.
    for (is_refusal, is_early, path) in [
        (false, false, "/"),
        (false, true, "/"),
        (true, false, "/"),
        (true, true, "/"),
        // The engine gives a 502 in place of this answer, whoever it is from.
        (false, false, "/switch"),
    ] {
        let uploads = Rc::new(RefCell::new(Vec::new()));
        let server = Server::new(move |request: Request<Upload>| {
            let uploads = Rc::clone(&uploads);
            async move {
                if request.uri().path() == "/never" {
                    std::future::pending::<()>().await;
                }
                let mut answer = whole(Vec::new());
                if request.uri().path() == "/switch" {
                    *answer.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                }
                uploads.borrow_mut().push(request.into_body());
                answer
            }
        });
        let ask: fn(&_) -> bool = if is_refusal { |_| true } else { |_| false };
        let mut server = server.change(|old| old.refusing(ask));
        let mut dropped = 0;
        while dropped < 1_000 && !server.is_shut() {
            server.get(4 * dropped + 1, "/never");
            server.send(&reset(4 * dropped + 1));
            dropped += 1;
            if server.is_shut() {
                break;
            }
            let method = if is_early { "POST" } else { "GET" };
            server.request(4 * dropped - 1, method, path, &[]);
            let expected = if path == "/switch" { 502 } else { 200 };
            let is_answered =
                |got: &Got| matches!(got, Got::Head { status, .. } if *status == expected);
            assert!(server.got().iter().any(is_answered));
            if is_early {
                assert_eq!(server.connection.open(), 1);
                server.send(&reset(4 * dropped - 1));
            }
        }
        if is_refusal || path == "/switch" {
            assert_eq!(ended_by(&mut server), Limit::Resets);
            assert_eq!(dropped, 200);
        } else {
            assert_eq!(dropped, 1_000);
        }
    }
}

/// An answer that is complete makes up for one dropped request at once, and only once.
#[test]
fn a_complete_answer_whose_upload_goes_on() {
    // What becomes of the upload.
    for end in ["goes on", "ends", "is dropped"] {
        for is_refusal in [false, true] {
            let uploads = Rc::new(RefCell::new(Vec::new()));
            let taken = Rc::clone(&uploads);
            let server = Server::new(move |request: Request<Upload>| {
                let uploads = Rc::clone(&taken);
                async move {
                    if request.uri().path() == "/never" {
                        std::future::pending::<()>().await;
                    }
                    uploads.borrow_mut().push(request.into_body());
                    whole(Vec::new())
                }
            });
            let ask: fn(&_) -> bool = if is_refusal { |_| true } else { |_| false };
            let mut server = server.change(|old| old.refusing(ask));
            // Whether the connection stays when one more is dropped.
            let stays = |server: &mut Server, stream| {
                server.get(stream, "/never");
                server.send(&reset(stream));
                !server.is_shut()
            };
            // The answer leaves when one more would be too many.
            for number in 0..199 {
                assert!(stays(&mut server, 2 * number + 1));
            }
            server.request(1_001, "POST", "/", &[]);
            assert!(matches!(
                server.got()[..],
                [.., Got::Head { status: 200, .. }]
            ));
            assert_eq!(server.connection.open(), 1);
            match end {
                "ends" => {
                    server.data(1_001, b"rest", true);
                    uploads.borrow_mut().clear();
                    server.run();
                    assert_eq!(server.connection.open(), 0);
                }
                "is dropped" => server.send(&reset(1_001)),
                _ => {}
            }
            assert!(!server.is_shut());
            assert_eq!(stays(&mut server, 1_003), !is_refusal, "{end}");
            assert!(is_refusal || !stays(&mut server, 1_005), "{end}");
            assert_eq!(ended_by(&mut server), Limit::Resets);
        }
    }
}

/// The visitor makes the server reset its requests, which its own resets would count.
#[test]
fn requests_that_the_server_has_to_reset() {
    let ways: [&dyn Fn(u32) -> Vec<u8>; 6] = [
        &|stream| window(stream, 0),
        &|stream| window(stream, (1 << 31) - 1),
        &|stream| data(stream, b"after the end", true),
        &|stream| raw(kind::PRIORITY, 0, stream, &[0; 4]),
        &|stream| raw(kind::HEADERS, flag::END_HEADERS, stream, &[]),
        &|stream| [reset(stream), window(stream, 0)].concat(),
    ];
    for (number, way) in ways.iter().enumerate() {
        let (mut server, count) = counted();
        let mut bytes = Vec::new();
        for number in 0..2_000 {
            let stream = 2 * number + 1;
            bytes.extend(server.head(stream, "GET", "/", &[], true));
            bytes.extend(way(stream));
        }
        server.send(&bytes);
        assert_eq!(ended_by(&mut server), Limit::Resets);
        assert!(count.get() <= 101, "way {number}: {}", count.get());
    }
}

/// Nothing of an answer moves, and the visitor is the reason. The limit for that can be
/// shorter than the ones for a slow visitor.
#[test]
fn answers_that_the_visitor_holds_up() {
    for (way, window, room, size) in [
        ("the window of each is shut", 0, usize::MAX, 1_000),
        ("it takes only a part of each", 10, usize::MAX, 1_000),
        (
            "the first one fills the connection",
            1 << 20,
            usize::MAX,
            70_000,
        ),
        ("the socket takes nothing", 1 << 20, 0, 70_000),
        ("nothing comes of its uploads", 1 << 20, usize::MAX, 0),
    ] {
        let is_upload = size == 0;
        let server = Server::silent(Limits::default(), move |request: Request<Upload>| {
            let tap = Tap::default();
            if !is_upload {
                tap.give(vec![0; size]);
            }
            let mut upload = Box::pin(request.into_body());
            async move {
                if is_upload {
                    // Somebody else reads the upload, and waits for its next part.
                    std::future::poll_fn(|_| {
                        let waker = std::task::Waker::noop();
                        let mut cx = std::task::Context::from_waker(waker);
                        let part = http_body::Body::poll_frame(upload.as_mut(), &mut cx);
                        assert!(part.is_pending());
                        std::task::Poll::Ready(())
                    })
                    .await;
                    std::mem::forget(upload);
                }
                tap.answer()
            }
        });
        let mut server = server.change(|old| old.limited(|_| SECOND * 5));
        server.send(PREFACE);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(window)]));
        server.got();
        server.set_room(room);
        let method = if is_upload { "POST" } else { "GET" };
        // As many as the visitor may drop itself.
        for number in 0..199 {
            server.request(2 * number + 1, method, "/", &[]);
            if number % 100 == 99 {
                server.wait(SECOND * 5);
            }
        }
        server.wait(SECOND * 5);
        assert_eq!(server.connection.open(), 0, "{way}");
        server.request(1_001, method, "/", &[]);
        assert_eq!(server.connection.open(), 1, "{way}");
        server.wait(SECOND * 5);
        server.set_room(usize::MAX);
        assert_eq!(ended_by(&mut server), Limit::Resets, "{way}");
    }
}

#[test]
fn requests_that_never_reach_the_application() {
    // Over the limit of open ones, and broken ones.
    for (path, header) in [("/", ("x", "y")), ("/", ("connection", "close"))] {
        let (mut server, count) = counted();
        for number in 0..400 {
            if server.ended.is_none() && !server.is_shut() {
                server.request(2 * number + 1, "GET", path, &[header]);
            }
        }
        assert_eq!(ended_by(&mut server), Limit::Resets);
        assert!(count.get() <= 100);
    }
}

#[test]
fn a_header_block_without_an_end() {
    let mut server = Server::new(usual);
    server.send(&raw(kind::HEADERS, 0, 1, &[]));
    let mut most = 0;
    for _ in 0..1_000 {
        server.send(&raw(kind::CONTINUATION, 0, 1, &[0; 1_000]));
        most = most.max(server.connection.memory());
        if server.is_shut() {
            break;
        }
    }
    assert!(most <= 80 * 1024, "{most}");
    assert!(matches!(server.end(), Err(Error::Refused(Rule::Frame(_)))));

    // Without a byte in it.
    let mut server = Server::new(usual);
    server.send(&raw(kind::HEADERS, 0, 1, &[]));
    let mut frames = 0;
    while !server.is_shut() {
        server.send(&raw(kind::CONTINUATION, 0, 1, &[]));
        frames += 1;
    }
    assert!(frames <= 100, "{frames}");
    assert!(matches!(server.end(), Err(Error::Refused(Rule::Frame(_)))));
}

/// A few bytes that name a large header of the table again and again.
#[test]
fn small_headers_that_grow() {
    let mut server = Server::new(usual);
    let large = "x".repeat(4_000);
    server.request(1, "GET", "/size/0", &[("cookie", &large)]);
    server.got();
    // The newest entry of the table, 16,000 times: 64 MB.
    let block = raw(
        kind::HEADERS,
        flag::END_HEADERS | flag::END_STREAM,
        3,
        &[0xbe; 16_000],
    );
    let before = server.connection.memory();
    server.send(&block);
    assert!(matches!(server.got()[..], [Got::Head { status: 431, .. }]));
    assert!(server.connection.memory() <= before + 1_024);

    // Many heads just below the limit, whose requests wait.
    let (mut server, count) = counted();
    let headers = [("cookie", &large[..]); 7];
    for number in 0..100 {
        server.request(2 * number + 1, "GET", "/", &headers);
    }
    assert!(server.got().contains(&Got::Reset(199, 7)));
    // 2 MiB, and about 29 KB each.
    assert!((60..80).contains(&count.get()), "{}", count.get());
}

#[test]
fn the_headers_of_a_request_have_a_limit_on_work() {
    // Eight times the bytes that a list of headers may have.
    const MOST: usize = 8 * (32 << 10);
    let large = "x".repeat(2_048);
    let flags = flag::END_HEADERS | flag::END_STREAM;
    let asked = |names: usize| {
        let mut server = Server::new(usual);
        server.request(1, "GET", "/size/0", &[(&large, "")]);
        assert!(matches!(server.got()[..], [Got::Head { status: 200, .. }]));
        // The newest name of the table with no value, which makes it the newest again.
        let block = [0x7e, 0].repeat(names);
        server.send(&raw(kind::HEADERS, flags, 3, &block));
        server
    };
    // A head that is only too large is answered, and the next one is read.
    let mut server = asked(MOST / large.len());
    assert!(matches!(server.got()[..], [Got::Head { status: 431, .. }]));
    // Without the table, which this client does not know any more.
    let next = [0x82, 0x86, 0x84, 0x01, 1, b'a'];
    server.send(&raw(kind::HEADERS, flags, 5, &next));
    assert!(matches!(server.got()[..], [Got::Head { status: 200, .. }]));

    let mut server = asked(MOST / large.len() + 1);
    assert_eq!(ended_by(&mut server), Limit::Headers);
}

/// How many rounds of a frame in these parts a visitor can send with 700 left of the credit
/// for frames, if the application takes nothing.
fn rounds(parts: &[&[u8]]) -> u32 {
    let mut server = Server::new(async |request: Request<Upload>| {
        if request.method() == "GET" {
            return whole("");
        }
        hold(request).await
    });
    server.get(1, "/");
    server.request(3, "POST", "/", &[]);
    server.send(&raw(kind::PING, 0, 0, &[0; 8]).repeat(990));
    let mut rounds = 0;
    while !server.is_shut() {
        assert!(rounds < 1_000, "no end");
        for part in parts {
            server.send(part);
        }
        rounds += 1;
    }
    assert_eq!(ended_by(&mut server), Limit::Frames);
    rounds
}

/// Nobody pays less, or more, for a frame that is cut on purpose.
#[test]
fn a_cut_frame_costs_what_a_whole_one_does() {
    let padded = |stream, payload: &[u8]| raw(kind::DATA, flag::PADDED, stream, payload);
    let empty = padded(3, &[2, 0, 0]);
    let small = padded(3, &[2, b'x', 0, 0]);
    for (name, bytes, expected) in [
        ("nothing but padding", empty.clone(), 10),
        ("a byte", small.clone(), 700),
        (
            "one with a byte, one without",
            [&small[..], &empty].concat(),
            350,
        ),
        // Only the first one without a byte is cheap.
        (
            "one with a byte, two without",
            [&small[..], &empty, &empty].concat(),
            10,
        ),
        (
            "padding for a stream that is over",
            padded(1, &[2, 0, 0]),
            10,
        ),
        (
            "a byte for a stream that is over",
            padded(1, &[2, b'x', 0, 0]),
            700,
        ),
    ] {
        assert_eq!(rounds(&[&bytes]), expected, "{name}");
        for cut in 1..bytes.len() {
            let (start, end) = bytes.split_at(cut);
            assert_eq!(rounds(&[start, end]), expected, "{name}, cut at {cut}");
        }
        let single: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(rounds(&single), expected, "{name}, byte by byte");
    }
}

/// Frames that cost work and bring nothing.
#[test]
fn floods() {
    let settings = {
        let mut bytes = Vec::new();
        write::settings(&mut bytes, &[Setting::InitialWindowSize(1)]);
        bytes
    };
    let frames: [(&str, Vec<u8>); 13] = [
        ("SETTINGS", settings),
        ("SETTINGS ACK", raw(kind::SETTINGS, flag::ACK, 0, &[])),
        ("PING", raw(kind::PING, 0, 0, &[0; 8])),
        ("PING ACK", raw(kind::PING, flag::ACK, 0, &[0; 8])),
        ("window of the connection", window(0, 1)),
        ("window of a stream", window(3, 1)),
        ("window of a stream that is over", window(1, 1)),
        ("empty DATA", data(3, b"", false)),
        ("padding", raw(kind::DATA, flag::PADDED, 3, &[1, 0])),
        ("DATA for a stream that is over", data(1, b"", true)),
        ("PRIORITY", raw(kind::PRIORITY, 0, 3, &[0; 5])),
        (
            "PRIORITY_UPDATE",
            raw(kind::PRIORITY_UPDATE, 0, 0, &[0, 0, 0, 3]),
        ),
        ("unknown", raw(0x77, 0, 0, &[])),
    ];
    for (name, frame) in frames {
        let start = || {
            let mut server = Server::new(usual);
            server.get(1, "/size/0");
            server.request(3, "POST", "/", &[]);
            server.got();
            server
        };
        // The request before and the few frames of the start count too.
        let mut server = start();
        server.send(&frame.repeat(900));
        assert!(!server.is_shut(), "{name}");
        server.send(&frame.repeat(200));
        assert_eq!(ended_by(&mut server), Limit::Frames, "{name}");

        // Five each second are no flood.
        let mut server = start();
        for _ in 0..2_000 {
            server.wait(SECOND / 5);
            // This is about the frame, and not about the upload that stands still.
            if server.connection.open() == 0 || name.contains("DATA") || name == "padding" {
                break;
            }
            server.send(&frame);
        }
        assert!(!matches!(server.ended, Some(Err(_))), "{name}");
    }
}

/// The visitor asks for large answers and never opens its window.
#[test]
fn answers_that_nobody_takes() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    for number in 0..100 {
        server.get(2 * number + 1, "/size/100000");
    }
    assert_eq!(server.connection.open(), 100);
    // PING and a few bytes do not buy time.
    for _ in 0..61 {
        server.wait(SECOND);
        server.frame(|output| write::ping(output, [0; 8]));
        server.send(&window(1, 1));
    }
    assert_eq!(server.connection.open(), 0);
    let resets = server
        .got()
        .into_iter()
        .filter(|got| matches!(got, Got::Reset(_, CANCEL)));
    assert_eq!(resets.count(), 100);
    assert!(server.ended.is_none());
}

/// The visitor slowly takes one large answer, and never opens the window of others.
#[test]
fn answers_that_nobody_takes_beside_a_slow_one() {
    // What the socket takes and what the window of the connection grows, each second.
    for (room, by) in [(5_000, 1 << 20), (usize::MAX, 5_000)] {
        let mut server = Server::new(usual);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
        // The visitor wants the first one before all others.
        server.request(1, "GET", "/size/100000000", &[("priority", "u=0")]);
        for number in 1..100 {
            server.get(2 * number + 1, "/size/100000");
        }
        assert_eq!(server.connection.open(), 100);
        server.set_room(0);
        server.send(&window(1, 1 << 30));
        let mut ended = None;
        for second in 1..=700 {
            server.set_room(room);
            server.send(&window(0, by));
            server.wait(SECOND);
            if server.connection.open() == 1 {
                ended.get_or_insert(second);
            }
        }
        let ended = ended.expect("they keep their places");
        assert!((590..=620).contains(&ended), "{room} {by}: {ended}");
        assert!(server.ended.is_none() && !server.is_shut());
        assert_eq!(server.connection.open(), 1);
    }
}

/// The same with open windows. The others would leave if there was room, so only the limit
/// of the whole connection counts.
#[test]
fn answers_that_wait_for_their_turn() {
    // What the socket takes and what the window of the connection grows, each second. Then
    // both when it is too little for all together, and the time for that.
    for ([room, by], [less_room, less], patience) in [
        ([5_000, 1 << 14], [100, 1 << 14], 180),
        ([usize::MAX, 5_000], [usize::MAX, 100], 60),
    ] {
        let grow = |by| window(0, u32::try_from(by).unwrap());
        let mut server = Server::new(usual);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 30)]));
        server.request(1, "GET", "/size/100000000", &[("priority", "u=0")]);
        for number in 1..100 {
            server.get(2 * number + 1, "/size/100000");
        }
        for _ in 0..2_000 {
            server.set_room(room);
            server.send(&grow(by));
            server.wait(SECOND);
        }
        assert_eq!(server.connection.open(), 100, "{room} {by}");
        let mut seconds = 0;
        while server.connection.open() > 0 {
            assert!(seconds <= 2 * patience, "{room} {by}");
            server.set_room(less_room);
            server.send(&grow(less));
            server.wait(SECOND);
            seconds += 1;
        }
        // Nobody takes the last bytes.
        server.wait(SECOND * 6);
        let end = server.end();
        assert!(matches!(end, Err(Error::Limit(Limit::Patience))), "{end:?}");
    }
}

/// Both windows have the same size at first, so one answer uses up both. Nobody else waits
/// for the one of the connection.
#[test]
fn a_download_that_somebody_pauses() {
    let mut server = Server::new(usual);
    server.get(1, "/size/1000000");
    server.wait(SECOND * 59);
    assert_eq!(server.connection.open(), 1);
    server.wait(SECOND * 2);
    assert_eq!(server.connection.open(), 0);
    assert!(!server.is_shut());
}

#[test]
fn a_window_that_opens_a_little() {
    // Bytes each second, and whether the answer goes on.
    for (by, goes_on) in [(1, false), (400, false), (600, true)] {
        // The window of the connection.
        let mut server = Server::new(usual);
        server.get(1, "/size/60000");
        server.get(3, "/size/60000");
        for _ in 0..70 {
            server.wait(SECOND);
            if !server.is_shut() {
                server.send(&window(0, by));
            }
        }
        assert_eq!(!server.is_shut(), goes_on, "{by}");
        if !goes_on {
            assert_eq!(ended_by(&mut server), Limit::Patience);
        }
        // The window of a stream.
        let mut server = Server::new(usual);
        server.get(1, "/size/1000000");
        server.send(&window(0, 1 << 20));
        for _ in 0..70 {
            server.wait(SECOND);
            if server.connection.open() == 1 {
                server.send(&window(1, by));
            }
        }
        assert_eq!(server.connection.open() == 1, goes_on, "{by}");
        assert!(!server.is_shut());
    }
}

#[test]
fn a_socket_that_takes_a_little() {
    for (by, goes_on) in [(0, false), (100, false), (200, true)] {
        let mut server = Server::new(usual);
        server.set_room(0);
        server.get(1, "/size/60000");
        // It cannot fill the queue of answers to PING.
        for _ in 0..20 {
            server.queue(&raw(kind::PING, 0, 0, &[0; 8]).repeat(40));
            server.run();
        }
        assert!(server.connection.memory() < 160 * 1024);
        for _ in 0..190 {
            server.wait(SECOND);
            server.set_room(by);
        }
        // It may still have the bytes for the end, and nobody takes them.
        if goes_on {
            assert!(!server.is_shut() && server.ended.is_none());
        } else {
            server.wait(SECOND * 6);
            assert!(matches!(
                server.ended,
                Some(Err(Error::Limit(Limit::Patience)))
            ));
        }
    }
}

#[test]
fn a_socket_under_tls_that_takes_a_little() {
    // TLS takes a whole batch at once. Only the socket below it knows when that leaves.
    for (by, goes_on) in [(0, false), (100, false), (200, true)] {
        let mut server = Server::new(usual).change(|server| server.leaving(Io::left));
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 30)]));
        server.send(&window(0, 1 << 30));
        server.add_layer(&[]);
        server.set_room(0);
        server.get(1, "/size/1000000");
        for _ in 0..600 {
            server.wait(SECOND);
            server.set_room(by);
        }
        assert_eq!(server.ended.is_none(), goes_on, "{by}");
    }
}

#[test]
fn a_window_waits_for_the_socket_in_front_of_it() {
    // The visitor cannot open a window before it has what waits in the socket. So only the
    // time of the socket counts, for one answer and for all of them.
    for settings in [vec![], vec![Setting::InitialWindowSize(1_000)]] {
        let mut server = Server::new(usual);
        server.frame(|output| write::settings(output, &settings));
        // After this, one write uses up the window of the connection.
        server.get(1, "/size/1000");
        server.set_room(0);
        for stream in [3, 5, 7] {
            server.get(stream, "/size/1000000");
        }
        server.wait(SECOND * 170);
        assert_eq!(server.connection.open(), 3, "{settings:?}");
        server.set_room(usize::MAX);
        assert!(server.ended.is_none());
        // From here on it is the visitor.
        server.wait(SECOND * 70);
        assert!(server.connection.open() == 0 || server.ended.is_some());
    }
}

#[test]
fn heads_that_arrive_slowly() {
    // Any place in a frame, and any place between the frames of a block.
    let starts = {
        let mut server = Server::new(usual);
        let head = server.head(1, "GET", "/size/0", &[], true);
        let open = raw(kind::HEADERS, flag::END_STREAM, 1, &head[9..]);
        [head[..1].to_vec(), head[..20].to_vec(), open]
    };
    for start in &starts {
        let mut server = Server::new(usual);
        server.send(start);
        server.wait(SECOND * 9);
        assert!(!server.is_shut());
        server.wait(SECOND);
        assert_eq!(ended_by(&mut server), Limit::Head);
    }
    // More bytes do not buy time, and neither do frames of an open block.
    let mut server = Server::new(usual);
    server.get(1, "/never");
    server.send(&raw(kind::HEADERS, flag::END_STREAM, 3, &[]));
    for _ in 0..10 {
        server.send(&raw(kind::CONTINUATION, 0, 3, &[]));
        server.wait(SECOND);
    }
    assert_eq!(ended_by(&mut server), Limit::Head);
    // The first bytes of all.
    let mut server = Server::silent(Limits::default(), usual);
    server.send(&PREFACE[..5]);
    server.wait(SECOND * 10);
    assert_eq!(ended_by(&mut server), Limit::Head);
}

#[test]
fn frames_that_nobody_needs_arrive_slowly() {
    const UNKNOWN: u8 = 0x42;
    const PRIORITY_UPDATE: u8 = 0x10;
    let ping = raw(kind::PING, 0, 0, &[0; 8]);
    for (kind, stream, length) in [
        (kind::PRIORITY, 1, 5),
        (UNKNOWN, 0, 100),
        (PRIORITY_UPDATE, 0, 1_000),
    ] {
        let frame = raw(kind, 0, stream, &vec![1; length]);
        // In the start of the frame, and at both ends of what is dropped.
        for cut in [5, 9, 10, frame.len() - 1] {
            let mut server = Server::new(usual);
            server.send(&frame[..cut]);
            server.wait(SECOND * 9);
            assert!(!server.is_shut(), "{kind} {cut}");
            // More of it buys no time.
            server.send(&frame[cut..frame.len() - 1]);
            server.wait(SECOND);
            assert_eq!(ended_by(&mut server), Limit::Head, "{kind} {cut}");

            // What comes behind it has a time of its own.
            let mut server = Server::new(usual);
            server.send(&frame[..cut]);
            server.wait(SECOND * 9);
            server.send(&[&frame[cut..], &ping[..3]].concat());
            server.wait(SECOND * 9);
            assert!(!server.is_shut(), "{kind} {cut}");
            server.send(&ping[3..]);
            server.wait(SECOND * 9);
            assert!(!server.is_shut(), "{kind} {cut}");
        }
    }
}

#[test]
fn each_head_can_have_another_limit() {
    let never = || -> Duration { panic!("nothing began") };
    let mut server = Server::new(usual);
    let head = server.head(1, "GET", "/size/0", &[], true);
    server.connection.limit_head(|| SECOND * 10);
    // One that arrives at once needs no limit.
    server.send(&head);
    server.connection.limit_head(never);
    let next = server.head(3, "GET", "/size/0", &[], true);
    server.send(&next[..10]);
    server.connection.limit_head(|| SECOND * 3);
    // More of the same head changes nothing.
    server.send(&next[10..11]);
    server.connection.limit_head(never);
    server.wait(SECOND * 2);
    assert!(!server.is_shut());
    // The end of this one, and the start of another in the same read.
    let last = server.head(5, "GET", "/size/0", &[], true);
    server.send(&[&next[11..], &last[..10]].concat());
    server.connection.limit_head(|| SECOND * 5);
    server.wait(SECOND * 4);
    assert!(!server.is_shut());
    server.wait(SECOND);
    assert_eq!(ended_by(&mut server), Limit::Head);
}

#[test]
fn each_time_without_a_request_can_have_another_limit() {
    let never = || -> Duration { panic!("a request is open, or nothing changed") };
    let large = "x".repeat(40_000);
    // Also after an answer that the application knows nothing of.
    for fields in [&[][..], &[("x-large", large.as_str())]] {
        for seconds in [5, 100] {
            let mut server = Server::new(usual);
            server.connection.limit_quiet(never);
            // The next request begins before anybody asks.
            server.get(1, "/size/0");
            server.got();
            server.get(3, "/never");
            server.connection.limit_quiet(never);
            server.request(5, "GET", "/size/0", fields);
            server.connection.limit_quiet(never);
            server.send(&reset(3));
            server.got();
            server.connection.limit_quiet(|| SECOND * seconds);
            server.connection.limit_quiet(never);
            server.wait(SECOND * (seconds - 1));
            assert_eq!(server.got(), [], "{seconds}");
            server.wait(SECOND);
            let got = server.got();
            assert!(matches!(got[..], [Got::Goaway(..), ..]), "{seconds}");
        }
    }
}

#[test]
fn a_head_that_has_begun_outlasts_the_time_without_a_request() {
    let limits = Limits {
        idle_time: SECOND * 2,
        ..Limits::default()
    };
    // Whole frames, and the byte of the next one that names it.
    let start = raw(kind::HEADERS, flag::END_STREAM, 1, &[]);
    let more = [&start[..], &raw(kind::CONTINUATION, 0, 1, &[])].concat();
    for (bytes, is_head) in [
        (&start[..3], false),
        (&start[..4], true),
        (&start[..], true),
        (&more[..], true),
        (&raw(kind::PING, 0, 0, &[0; 8])[..9], false),
    ] {
        let mut server = Server::silent(limits, usual);
        server.send(PREFACE);
        server.frame(|output| write::settings(output, &[]));
        server.got();
        server.wait(SECOND);
        server.send(bytes);
        server.wait(SECOND);
        let is_leaving = server
            .got()
            .iter()
            .any(|got| matches!(got, Got::Goaway(..)));
        assert_eq!(is_leaving, !is_head, "{bytes:?}");
        if is_head {
            // Its own limit still holds.
            server.wait(SECOND * 8);
            assert!(!server.is_shut());
            server.wait(SECOND);
            assert_eq!(ended_by(&mut server), Limit::Head);
        }
    }
}

#[test]
fn uploads_that_stand_still() {
    for (by, goes_on) in [(0, false), (100, false), (510, true)] {
        let mut server = Server::new(usual);
        server.request(1, "POST", "/", &[]);
        server.request(3, "POST", "/", &[]);
        for _ in 0..60 {
            server.wait(SECOND);
            server.data(1, &vec![0; by], false);
            server.data(3, &[0; 1_000], false);
        }
        let expected = if goes_on { 2 } else { 1 };
        assert_eq!(server.connection.open(), expected, "{by}");
        assert_eq!(!server.got().contains(&Got::Reset(1, CANCEL)), goes_on);
    }
}

/// An answer that waits for its window, and an upload that waits for the visitor.
#[test]
fn an_answer_and_an_upload_that_stand_still() {
    // Which of the two gets stuck first.
    for first in [10, 50] {
        let mut server = Server::new(move |request: Request<Upload>| async move {
            let tap = Tap::default();
            tap.give(vec![0; 100_000]);
            let answer = tap.answer();
            // Somebody else reads the upload, and waits for its next part.
            let mut upload = Box::pin(request.into_body());
            std::future::poll_fn(|_| {
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(waker);
                assert!(http_body::Body::poll_frame(upload.as_mut(), &mut cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            std::mem::forget(upload);
            answer
        });
        server.request(1, "POST", "/", &[]);
        for _ in 0..first {
            server.wait(SECOND);
            server.data(1, &[0; 1_000], false);
        }
        server.wait(SECOND * 70);
        assert_eq!(server.connection.open(), 0);
        assert!(!server.is_shut());
    }
}

/// An application that does not read, and keeps the upload.
async fn hold(request: Request<Upload>) -> Answer {
    let _upload = request.into_body();
    std::future::pending().await
}

#[test]
fn full_uploads_in_any_frames() {
    let (mut most, fixed) = (0, 24 * 1024);
    for size in [1, 100, 256, 1_000, 16_384] {
        let mut server = Server::new(hold);
        for number in 0..16 {
            server.request(2 * number + 1, "POST", "/", &[]);
        }
        let mut sent = 0;
        'uploads: for number in 0..16 {
            let frame = data(2 * number + 1, &vec![0; size], false);
            for _ in 0..65_536 / size {
                server.queue(&frame);
                sent += size;
                if sent % 60_000 < size {
                    server.run();
                    most = most.max(server.connection.memory());
                    // Exactly the bytes, a step for each stream, and a fixed amount.
                    let bound = sent.next_multiple_of(4_096) + 16 * 4_096 + fixed;
                    assert!(server.connection.memory() <= bound, "{size} {sent}");
                }
                if server.is_shut() {
                    break 'uploads;
                }
            }
        }
        server.run();
        most = most.max(server.connection.memory());
        if size == 1 {
            // One upload may be like this and 16 may not.
            assert!(sent > 65_536, "{sent}");
            assert_eq!(ended_by(&mut server), Limit::Frames);
        } else {
            assert!(!server.is_shut(), "{size}");
        }
    }
    assert!(most <= MOST_MEMORY, "{most}");
}

/// All memory that a visitor can ask for at the same time.
#[test]
fn everything_at_once() {
    let mut server = Server::new(|request: Request<Upload>| async move {
        if request.method() == "GET" {
            return whole(vec![0; 100_000]);
        }
        hold(request).await
    });
    for number in 0..100 {
        let method = if number < 16 { "POST" } else { "GET" };
        server.request(2 * number + 1, method, "/", &[]);
    }
    for number in 0..64 {
        server.data(2 * (number % 16) + 1, &[0; 16_384], false);
    }
    // The socket takes nothing more, and a header block has no end.
    server.set_room(0);
    server.send(&window(0, 1 << 20));
    server.queue(&raw(kind::PING, 0, 0, &[0; 8]).repeat(700));
    server.queue(&raw(kind::HEADERS, 0, 201, &[0; 16_384]));
    server.queue(&raw(kind::CONTINUATION, 0, 201, &[0; 16_384]).repeat(2));
    server.run();
    let memory = server.connection.memory();
    assert!((1 << 20..MOST_MEMORY).contains(&memory), "{memory}");
}

#[test]
fn memory_comes_back_after_resets() {
    let mut server = Server::new(hold);
    let quiet = server.connection.memory();
    for number in 0..100 {
        server.request(2 * number + 1, "POST", "/", &[]);
        if number < 16 {
            server.data(2 * number + 1, &[0; 16_384], false);
        }
    }
    assert!(server.connection.memory() > 16 * 16_384);
    for number in 0..100 {
        server.send(&reset(2 * number + 1));
    }
    server.got();
    let after = server.connection.memory();
    // Only the header table, which has four entries more.
    assert!(after <= quiet + 1_024, "{quiet} {after}");
    // The window of the connection is open again.
    server.request(201, "POST", "/", &[]);
    for _ in 0..4 {
        server.data(201, &[0; 16_384], false);
    }
    assert!(!server.is_shut());
}

/// Answers that nobody takes cannot make their queue grow.
#[test]
fn ping_without_taking_the_answers() {
    let mut server = Server::new(usual);
    server.set_room(0);
    let before = server.connection.memory();
    for _ in 0..45 {
        server.send(&raw(kind::PING, 0, 0, &[0; 8]).repeat(20));
    }
    let queue = server.connection.memory() - before;
    assert!(queue < 9 * 1024, "{queue}");
    server.set_room(usize::MAX);
    let answers = server.got();
    assert_eq!(answers.len(), 900);
}

/// Each byte of the window brings a frame, and no credit for the next ones.
#[test]
fn a_window_that_opens_by_one_byte() {
    let mut server = Server::new(usual);
    server.get(1, "/size/100000");
    server.open_window(0, 1 << 20);
    for _ in 0..1_100 {
        if !server.is_shut() {
            server.open_window(1, 1);
        }
    }
    assert_eq!(ended_by(&mut server), Limit::Frames);
}

#[test]
fn another_reason_for_a_wait_buys_no_time() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1_000)]));
    server.get(1, "/size/100000");
    server.wait(SECOND * 50);
    // Another answer uses up the window of the connection, and that is the reason now.
    server.request(3, "GET", "/size/64535", &[]);
    server.open_window(3, 1 << 20);
    server.open_window(1, 100);
    server.wait(SECOND * 5);
    // Now it is the window of the stream again.
    server.open_window(0, 100);
    server.wait(SECOND * 9);
    assert_eq!(server.connection.open(), 1);
    server.wait(SECOND * 2);
    assert_eq!(server.connection.open(), 0);
    assert!(!server.is_shut());
}

#[test]
fn uploads_that_are_given_up_open_the_window_again() {
    let mut server = Server::new(hold);
    let mut opened = 0;
    for number in 0..100 {
        let stream = 2 * number + 1;
        server.request(stream, "POST", "/", &[]);
        for _ in 0..3 {
            server.data(stream, &[0; 16_384], false);
        }
        server.send(&reset(stream));
        for got in server.got() {
            if let Got::Window(0, by) = got {
                opened += by;
            }
        }
    }
    // 4.7 MiB arrived, and the window has 1.
    assert!(!server.is_shut() && opened > 4 << 20, "{opened}");
}

#[test]
fn settings_that_are_wrong() {
    for (id, value) in [(2_u16, 2_u32), (4, 1 << 31), (5, 1), (5, 1 << 24)] {
        let mut server = Server::new(usual);
        let payload = [&id.to_be_bytes()[..], &value.to_be_bytes()].concat();
        server.send(&raw(kind::SETTINGS, 0, 0, &payload));
        assert!(matches!(server.got()[..], [Got::Goaway(0, _)]));
        assert!(matches!(server.end(), Err(Error::Refused(Rule::Frame(_)))));
    }
}

#[test]
fn only_the_late_stream_hears_its_deadline() {
    let mut server = Server::new(usual).change(|old| old.limited(|_| SECOND * 5));
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    server.get(1, "/size/1000");
    server.wait(SECOND * 3);
    server.get(3, "/size/1000");
    let mut expired = 0;
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let now = server.now + SECOND * 2;
    let result = server
        .connection
        .poll_with_deadlines(&mut cx, now, |deadline| {
            assert!(matches!(deadline, Deadline::Stream(_)));
            expired += 1;
        });
    assert!(result.is_pending());
    assert_eq!(server.connection.open(), 1);
    assert_eq!(expired, 1);
}

#[test]
fn a_head_deadline_cancels_other_answers_without_naming_them() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    server.get(1, "/size/1000");
    server.send(&raw(kind::HEADERS, flag::END_STREAM, 3, &[]));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut expired = 0;
    let now = server.now + SECOND * 10;
    let _ = server
        .connection
        .poll_with_deadlines(&mut cx, now, |deadline| {
            assert!(matches!(deadline, Deadline::Connection));
            expired += 1;
        });
    assert_eq!(expired, 1);
    assert_eq!(server.connection.open(), 0);
}

#[test]
fn the_last_allowed_reset_names_only_the_expired_stream() {
    let mut server = Server::new(usual).change(|old| old.limited(|_| SECOND * 5));
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    for number in 0..199 {
        let id = 2 * number + 1;
        server.get(id, "/size/1000");
        server.send(&reset(id));
    }
    server.get(399, "/size/1000");
    server.wait(SECOND * 3);
    server.get(401, "/size/1000");
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut alarms = Vec::new();
    let now = server.now + SECOND * 2;
    let _ = server
        .connection
        .poll_with_deadlines(&mut cx, now, |deadline| {
            alarms.push(match deadline {
                Deadline::Stream(_) => "stream",
                Deadline::Connection => "connection",
            });
        });
    assert_eq!(alarms, ["stream", "connection"]);
    assert_eq!(server.connection.open(), 0);
}
