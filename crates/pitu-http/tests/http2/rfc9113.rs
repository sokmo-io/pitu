//! RFC 9113 on a whole connection: what the server says first, what it ignores, and
//! what still counts when nobody wants it.

use http::HeaderValue;
use pitu_http::http2::Limits;
use pitu_http::http2::frame::{HEAD_BYTES, Head, PREFACE, Setting, flag, kind, write};

use crate::server::{Got, SECOND, Server, data, raw, usual, whole};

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
