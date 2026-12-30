//! RFC 9113 on a whole connection: what the server says first, what it ignores, and
//! what still counts when nobody wants it.

use http::HeaderValue;
use http_body_util::BodyExt;
use pitu_http::http2::Limits;
use pitu_http::http2::frame::{HEAD_BYTES, Head, PREFACE, Setting, flag, kind, write};

use crate::server::{AnyBody, Got, SECOND, Server, Tap, data, raw, usual, whole};

const NO_ERROR: u32 = 0;
const PROTOCOL_ERROR: u32 = 1;
const FLOW_CONTROL_ERROR: u32 = 3;
/// A code that no standard has.
const UNKNOWN: u32 = 0xdead_beef;

fn statuses(got: &[Got]) -> Vec<(u32, u16)> {
    let heads = got.iter().filter_map(|got| match got {
        Got::Head { stream, status, .. } => Some((*stream, *status)),
        _ => None,
    });
    heads.collect()
}

/// Sections 3.4, 6.5.2 and 6.5.3.
#[test]
fn the_server_starts_with_settings_and_confirms_those_of_the_visitor() {
    let mut server = Server::silent(Limits::default(), usual);
    let got = server.got();
    let [Got::Settings(settings), Got::Window(0, _)] = &got[..] else {
        panic!("{got:?}");
    };
    for setting in settings {
        match setting {
            Setting::EnablePush(_) | Setting::MaxFrameSize(_) | Setting::Unknown(..) => {
                panic!("{setting:?}")
            }
            Setting::MaxConcurrentStreams(most) => assert!(*most > 0),
            _ => {}
        }
    }

    server.send(PREFACE);
    assert_eq!(server.got(), []);
    server.frame(|output| write::settings(output, &[]));
    assert_eq!(server.got(), [Got::SettingsAck]);
    // One answer for each, in their order between the other frames.
    server.frame(|output| {
        write::settings(output, &[Setting::MaxFrameSize(20_000)]);
        write::ping(output, *b"between ");
        write::settings(output, &[]);
    });
    let expected = [
        Got::SettingsAck,
        Got::PingAck(*b"between "),
        Got::SettingsAck,
    ];
    assert_eq!(server.got(), expected);
    server.frame(write::settings_ack);
    assert_eq!(server.got(), []);
}

/// Section 6.5.3.
#[test]
fn the_settings_of_a_frame_count_in_their_order() {
    for (sizes, expected) in [([0, 10], 10), ([10, 0], 0)] {
        let mut server = Server::new(usual);
        let settings = sizes.map(Setting::InitialWindowSize);
        server.frame(|output| write::settings(output, &settings));
        server.get(1, "/size/20");
        assert_eq!(server.body(1), (expected, false), "{sizes:?}");
    }
}

/// Sections 4.1, 5.5 and 6.5.2.
#[test]
fn unknown_frames_flags_and_settings_have_no_effect() {
    let mut server = Server::new(usual);
    for stream in [0, 1, 2, 7] {
        server.send(&raw(0xab, 0xff, stream, b"something new"));
        assert_eq!(server.got(), []);
    }
    let settings = [
        Setting::Unknown(0xaaaa, u32::MAX),
        Setting::Unknown(0, 0),
        Setting::InitialWindowSize(3),
    ];
    server.frame(|output| write::settings(output, &settings));
    assert_eq!(server.got(), [Got::SettingsAck]);
    // Every flag but the one that makes it an answer.
    server.send(&raw(kind::PING, !flag::ACK, 0, b"12345678"));
    assert_eq!(server.got(), [Got::PingAck(*b"12345678")]);
    // The known setting between them counts, and the first stream is still free.
    server.get(1, "/size/5");
    assert_eq!(server.body(1), (3, false));
}

/// Section 7.
#[test]
fn an_unknown_error_code_is_like_any_other() {
    let seen = [NO_ERROR, UNKNOWN].map(|code| {
        let mut server = Server::new(usual);
        server.get(1, "/never");
        server.request(3, "POST", "/", &[]);
        server.send(&raw(kind::RST_STREAM, 0, 1, &code.to_be_bytes()));
        assert_eq!(server.got(), []);
        let goaway = [[0; 4], code.to_be_bytes()].concat();
        server.send(&raw(kind::GOAWAY, 0, 0, &goaway));
        // The open request still gets its answer.
        server.data(3, b"body", true);
        let got = server.got();
        assert_eq!(statuses(&got), [(3, 200)]);
        assert!(got.contains(&Got::Data(3, b"body".to_vec(), true)));
        (got, server.is_shut())
    });
    assert_eq!(seen[0], seen[1]);
}

/// Section 5.4.1. The visitor does not have to close its side.
#[test]
fn an_error_of_the_connection_closes_it() {
    let mut server = Server::new(usual);
    server.get(1, "/size/0");
    server.got();
    server.send(&raw(kind::PING, 0, 1, &[0; 8]));
    assert_eq!(server.got(), [Got::Goaway(1, PROTOCOL_ERROR)]);
    assert!(server.is_shut());
    // Nobody reads what comes now.
    server.get(3, "/size/0");
    assert_eq!(server.got(), []);
    server.wait(SECOND * 60);
    assert!(server.ended.is_some());
}

/// Section 6.8.
#[test]
fn late_frames_after_the_goodbye_still_change_the_connection() {
    let mut server = Server::new(usual);
    server.request(1, "POST", "/", &[]);
    server.connection.goodbye().say();
    server.run();
    let got = server.got();
    let [Got::Goaway(..), Got::Ping(ping)] = got[..] else {
        panic!("{got:?}");
    };
    server.frame(|output| write::ping_ack(output, ping));
    assert_eq!(server.got(), [Got::Goaway(1, NO_ERROR)]);

    server.request(3, "POST", "/", &[("x-late", "yes")]);
    assert_eq!(server.got(), []);
    // As much as the whole window, so it has to open again.
    let part = vec![b'x'; 16 * 1024];
    let mut opened = 0;
    for _ in 0..64 {
        server.data(3, &part, false);
        for got in server.got() {
            let Got::Window(0, by) = got else {
                panic!("{got:?}");
            };
            opened += by;
        }
    }
    assert!(opened >= 512 * 1024, "{opened}");
    // This block names the header of the late one by its place in the table.
    let trailers = server.fields(1, &[("x-late", "yes")], true);
    assert_eq!(trailers.len(), HEAD_BYTES + 1);
    server.send(&trailers);
    assert_eq!(statuses(&server.got()), [(1, 200)]);
}

/// Section 4.3.1.
#[test]
fn a_smaller_table_is_confirmed_in_the_next_block() {
    let mut server = Server::new(async |_| {
        let mut answer = whole("");
        let value = HeaderValue::from_static("in the table");
        answer.headers_mut().insert("x-kept", value);
        answer
    });
    server.get(1, "/");
    server.got();
    server.frame(|output| write::settings(output, &[Setting::HeaderTableSize(0)]));
    assert_eq!(server.got(), [Got::SettingsAck]);
    for (stream, first) in [(3, 0x20), (5, 0x88)] {
        server.get(stream, "/");
        let bytes = server.bytes();
        let (head, block) = bytes.split_first_chunk::<HEAD_BYTES>().unwrap();
        let head = Head::read(*head);
        assert_eq!((head.kind, head.stream), (kind::HEADERS, stream));
        // First the new size 0, and in later blocks the status at once.
        assert_eq!(block[0], first);
        assert_eq!(statuses(&server.read(&bytes)), [(stream, 200)]);
    }
}

/// Sections 8.2 and 8.2.2.
#[test]
fn an_answer_has_small_letters_and_nothing_about_a_connection() {
    let mut server = Server::new(async |_| {
        let mut answer = whole("");
        for name in [
            "Connection",
            "Keep-Alive",
            "Proxy-Connection",
            "Transfer-Encoding",
            "Upgrade",
            "X-Other",
        ] {
            let name = http::HeaderName::from_bytes(name.as_bytes()).unwrap();
            let value = HeaderValue::from_static("chunked");
            answer.headers_mut().insert(name, value);
        }
        answer
    });
    server.get(1, "/");
    let got = server.got();
    let [Got::Head { headers, .. }] = &got[..] else {
        panic!("{got:?}");
    };
    let names: Vec<_> = headers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["x-other", "content-length"]);
}

/// Section 6.9: only `DATA` needs room.
#[test]
fn a_full_window_holds_up_no_other_frame() {
    let mut server = Server::new(usual);
    // Nobody reads these uploads, and together they fill the window of the connection.
    for number in 0..16 {
        let stream = 2 * number + 1;
        server.request(stream, "POST", "/never", &[]);
        for _ in 0..4 {
            server.send(&data(stream, &[b'x'; 16 * 1024], false));
        }
    }
    assert_eq!(server.got(), []);
    server.send(&raw(kind::PING, 0, 0, b"12345678"));
    assert_eq!(server.got(), [Got::PingAck(*b"12345678")]);
    let trailers = server.fields(1, &[("x-trailer", "1")], true);
    server.send(&trailers);
    server.get(101, "/size/1");
    assert_eq!(statuses(&server.got()), [(101, 200)]);
    // The window was full: one more byte is too much.
    server.request(103, "POST", "/never", &[]);
    server.data(103, b"x", false);
    let last = Got::Goaway(103, FLOW_CONTROL_ERROR);
    assert_eq!(server.got().last(), Some(&last));
}

/// Section 6.7.
#[test]
fn a_ping_is_answered_before_a_request() {
    let mut server = Server::new(usual);
    let mut bytes = server.head(1, "GET", "/size/5", &[], true);
    bytes.extend(raw(kind::PING, 0, 0, b"12345678"));
    server.send(&bytes);
    let got = server.got();
    assert_eq!(got[0], Got::PingAck(*b"12345678"));
    assert_eq!(statuses(&got), [(1, 200)]);
}

/// Section 6.9.1. The head cannot tell whether the application has any bytes.
fn without_a_window(tap: &Tap, window: u32) -> Server {
    let answer = tap.clone();
    let mut server = Server::new(move |request| {
        std::future::ready(if request.uri().path() == "/" {
            answer.answer()
        } else {
            whole(vec![0; 65_535])
        })
    });
    if window == 0 {
        server.get(1, "/fill");
        assert_eq!(server.body(1), (65_535, true));
    } else {
        server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(0)]));
        assert_eq!(server.got(), [Got::SettingsAck]);
    }
    server
}

fn empty_answer(window: u32) {
    let tap = Tap::default();
    tap.finish();
    let mut server = without_a_window(&tap, window);
    server.get(3, "/");
    let head = Got::Head {
        stream: 3,
        status: 200,
        headers: vec![],
        is_end: false,
    };
    assert_eq!(server.got(), [head, Got::Data(3, vec![], true)]);
    assert_eq!(server.connection.open(), 0);
}

#[test]
fn an_empty_answer_with_a_first_window_of_zero() {
    empty_answer(3);
}

#[test]
fn an_empty_answer_after_another_used_the_connection_window() {
    empty_answer(0);
}

#[test]
fn trailers_wait_for_the_bytes_before_them() {
    let tap = Tap::default();
    tap.give("a");
    tap.give("");
    tap.finish();
    let answer = tap.clone();
    let mut server = Server::new(move |_| {
        let body = answer.clone().map_frame(|frame| {
            if frame.data_ref().is_some_and(bytes::Bytes::is_empty) {
                http_body::Frame::trailers(http::HeaderMap::new())
            } else {
                frame
            }
        });
        std::future::ready(http::Response::new(Box::pin(body) as AnyBody))
    });
    server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(0)]));
    server.get(1, "/");
    assert_eq!(server.body(1), (0, false));
    assert_eq!(tap.asked(), 1);
    server.open_window(1, 1);
    assert_eq!(tap.asked(), 2);
    // Pitu drops the trailers. Only the end follows the data.
    assert_eq!(
        server.got(),
        [Got::Data(1, vec![b'a'], false), Got::Data(1, vec![], true)]
    );
}

#[test]
fn only_bytes_wait_for_a_window() {
    for window in [3, 0] {
        let tap = Tap::default();
        let mut server = without_a_window(&tap, window);
        server.get(3, "/");
        assert!(matches!(
            server.got()[..],
            [Got::Head { is_end: false, .. }]
        ));
        // The application has yet to answer. The visitor owes nothing.
        server.wait(SECOND * 61);
        assert_eq!(server.got(), []);
        // A wake while the socket is full may still mean just the end.
        server.set_room(0);
        server.frame(|out| write::ping(out, *b"12345678"));
        tap.give("a");
        tap.give("b");
        tap.finish();
        server.wait(SECOND * 100);
        server.set_room(usize::MAX);
        assert_eq!(server.got(), [Got::PingAck(*b"12345678")]);
        assert_eq!(tap.asked(), 1);
        assert_eq!(server.connection.deadline(), Some(server.now + SECOND * 60));
        server.open_window(window, 1);
        assert_eq!(server.got(), [Got::Data(3, vec![b'a'], false)]);
        server.open_window(window, 1);
        assert_eq!(
            server.got(),
            [Got::Data(3, vec![b'b'], false), Got::Data(3, vec![], true)]
        );
        assert_eq!(server.connection.open(), 0);
    }
}

/// The visitor has done its part, so what it waited before is not held against it.
#[test]
fn a_full_batch_does_not_end_a_stream_whose_window_is_open_again() {
    const PART: usize = 16 * 1024 - HEAD_BYTES;
    let tap = Tap::default();
    let mut server = without_a_window(&tap, 3);
    tap.give(vec![0; PART]);
    tap.give("next");
    server.get(3, "/");
    server.got();
    server.wait(SECOND * 50);
    server.set_room(0);
    server.open_window(3, 32 * 1024);
    assert_eq!(tap.asked(), 1);
    server.wait(SECOND * 20);
    server.set_room(usize::MAX);
    assert_eq!(server.body(3), (PART + 4, false));
}

#[test]
fn a_full_batch_keeps_the_first_window_deadline() {
    const PART: usize = 16 * 1024 - HEAD_BYTES;
    for (window, ready) in [(3, false), (3, true), (0, false), (0, true)] {
        let tap = Tap::default();
        let mut server = without_a_window(&tap, window);
        tap.give(vec![0; PART]);
        if ready {
            tap.give("next");
        }
        server.get(3, "/");
        server.got();
        let first = server.now + SECOND * 60;
        assert_eq!(server.connection.deadline(), Some(first));
        server.wait(SECOND * 50);
        server.set_room(0);
        server.open_window(window, u32::try_from(PART).unwrap());
        assert_eq!(tap.asked(), 1);
        assert!(!server.has_bytes());
        if window == 3 {
            assert_eq!(server.connection.deadline(), Some(first));
        }
        server.wait(SECOND);
        server.set_room(usize::MAX);
        assert_eq!(server.body(3), (PART, false));
        if ready {
            assert_eq!(tap.asked(), 2);
            // Only the connection window pauses while the socket is full.
            let deadline = if window == 0 { first + SECOND } else { first };
            assert_eq!(server.connection.deadline(), Some(deadline));
        } else {
            assert_eq!(server.connection.deadline(), None);
            server.wait(SECOND * 600);
            tap.give("next");
            server.run();
            assert_eq!(server.connection.deadline(), Some(server.now + SECOND * 60));
        }
    }
}

#[test]
fn answers_without_a_body_end_with_the_headers() {
    for (method, status, length, expected) in [
        ("HEAD", 200, Some("17"), Some("17")),
        ("HEAD", 200, None, None),
        ("GET", 204, Some("17"), None),
        ("GET", 304, Some("17"), Some("17")),
    ] {
        let mut server = Server::new(move |_| async move {
            let mut answer = whole("");
            *answer.status_mut() = http::StatusCode::from_u16(status).unwrap();
            if let Some(length) = length {
                answer
                    .headers_mut()
                    .insert("content-length", HeaderValue::from_static(length));
            }
            answer
        });
        let request = server.head(1, method, "/", &[], true);
        server.send(&request);
        let length = expected.map(|value| ("content-length".to_owned(), value.to_owned()));
        assert_eq!(
            server.got(),
            [Got::Head {
                stream: 1,
                status,
                headers: length.into_iter().collect(),
                is_end: true,
            }]
        );
    }
}

#[test]
fn trailers_may_fill_the_head_limit_but_not_exceed_it() {
    let room = Limits::default().head_bytes - pitu_http::fields::OVERHEAD - 1;
    let mut server = Server::new(usual);
    for (stream, size) in [(1, room), (3, room + 1)] {
        server.request(stream, "POST", "/", &[]);
        server.data(stream, b"x", false);
        let trailers = server.fields(stream, &[("x", &"a".repeat(size))], true);
        server.send(&trailers);
        if size == room {
            assert_eq!(
                server.got().pop(),
                Some(Got::Data(stream, b"x".to_vec(), true))
            );
        } else {
            assert_eq!(server.got(), [Got::Reset(stream, PROTOCOL_ERROR)]);
        }
    }
}

#[test]
fn the_first_upload_can_fill_the_window_before_the_settings_are_confirmed() {
    // A reader could open the window again before the last byte arrives.
    let start = Tap::default();
    let gate = start.clone();
    let mut server = Server::silent(Limits::default(), move |request| {
        let mut gate = gate.clone();
        async move {
            gate.frame().await;
            usual(request).await
        }
    });
    let mut bytes = PREFACE.to_vec();
    write::settings(&mut bytes, &[]);
    bytes.extend(server.head(1, "POST", "/", &[], false));
    for _ in 0..3 {
        bytes.extend(data(1, &[7; 16_384], false));
    }
    bytes.extend(data(1, &[7; 16_383], true));
    server.send(&bytes);
    start.finish();
    server.run();
    assert_eq!(server.body(1), (65_535, true));
}
