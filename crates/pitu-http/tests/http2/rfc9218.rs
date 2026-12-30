//! RFC 9218 on a whole HTTP/2 connection.

use http::HeaderValue;
use pitu_http::http2::Limits;
use pitu_http::http2::frame::{HEAD_BYTES, Head, PREFACE, Setting, flag, kind, write};

use crate::server::{Got, Server, data, raw, usual, whole};

const PROTOCOL_ERROR: u32 = 1;
const FRAME_SIZE_ERROR: u32 = 6;

fn update(target: u32, value: &[u8]) -> Vec<u8> {
    let payload = [&target.to_be_bytes()[..], value].concat();
    raw(kind::PRIORITY_UPDATE, 0, 0, &payload)
}

/// Section 7.1. Pitu never pushes, so every push stream is idle.
#[test]
fn an_update_for_an_idle_push_stream_ends_the_connection() {
    for (target, length) in [(2, 0), (4, 128), (0xffff_fffe, 129)] {
        let mut server = Server::new(usual);
        server.send(&update(target, &vec![b' '; length]));
        assert_eq!(server.got(), [Got::Goaway(0, PROTOCOL_ERROR)], "{target}");
        assert!(server.is_shut());
    }
}

/// Section 2.1. Exercise the wire number independently of the setting writer.
#[test]
fn the_first_settings_disable_old_priorities_for_good() {
    let mut server = Server::silent(Limits::default(), usual);
    let got = server.got();
    let [Got::Settings(settings), Got::Window(0, _)] = &got[..] else {
        panic!("{got:?}");
    };
    let switches: Vec<_> = settings
        .iter()
        .filter_map(|setting| match setting {
            Setting::NoRfc7540Priorities(value) => Some(*value),
            _ => None,
        })
        .collect();
    assert_eq!(switches, [true]);
    server.send(PREFACE);
    for value in [1, 0, 1] {
        server.send(&raw(kind::SETTINGS, 0, 0, &[0, 9, 0, 0, 0, value]));
        assert_eq!(server.got(), [Got::SettingsAck]);
    }
    server.send(&raw(kind::SETTINGS, 0, 0, &[0, 9, 0, 0, 0, 2]));
    assert_eq!(server.got(), [Got::Goaway(0, PROTOCOL_ERROR)]);
    assert!(server.is_shut());
}

fn data_order(answer: &[Got]) -> Vec<u32> {
    answer
        .iter()
        .filter_map(|frame| match frame {
            Got::Data(id, ..) => Some(*id),
            _ => None,
        })
        .collect()
}

/// Section 2.1. Both old signals give stream 3 the greater weight.
#[test]
fn old_weights_do_not_change_the_turns_of_answers() {
    let mut server = Server::silent(Limits::default(), usual);
    server.send(PREFACE);
    server.frame(|out| write::settings(out, &[Setting::NoRfc7540Priorities(true)]));
    server.got();
    let mut bytes = Vec::new();
    for (id, weight) in [(1, 0), (3, 255)] {
        let head = server.head(id, "GET", "/size/20000", &[], true);
        let old = [0, 0, 0, 0, weight];
        let block = [&old[..], &head[HEAD_BYTES..]].concat();
        let flags = flag::PRIORITY | flag::END_HEADERS | flag::END_STREAM;
        bytes.extend(raw(kind::HEADERS, flags, id, &block));
        bytes.extend(raw(kind::PRIORITY, 0, id, &old));
    }
    server.send(&bytes);
    assert_eq!(data_order(&server.got()), [1, 3, 1, 3]);
}

/// Sections 4 and 5. Known differences from a Structured Fields dictionary.
#[test]
fn only_recognised_members_of_the_first_line_count() {
    for (fields, first) in [
        (vec![("priority", "u=0")], 1),
        (vec![("priority", "x"), ("priority", "u=0")], 3),
        (vec![("priority", "u=0"), ("priority", "x")], 1),
        (vec![("priority", "u=00")], 3),
        (vec![("priority", "u=0,")], 1),
        (vec![("priority", "u=0, u=8")], 1),
    ] {
        let mut server = Server::new(usual);
        let mut bytes = server.head(1, "GET", "/size/1", &fields, true);
        bytes.extend(server.head(3, "GET", "/size/1", &[("priority", "u=1")], true));
        server.send(&bytes);
        assert_eq!(data_order(&server.got())[0], first, "{fields:?}");
    }
}

/// Section 7. Both uploads are still open when the updates arrive.
#[test]
fn the_last_update_replaces_the_whole_priority() {
    for (value, order) in [
        ("u=0", [1, 3]),
        ("u=7", [3, 1]),
        ("i", [3, 1]),
        ("", [1, 3]),
        ("u=8, i=1", [1, 3]),
        ("u=0,", [1, 3]),
        ("x=\",u=7,i,\"", [1, 3]),
    ] {
        let mut server = Server::new(usual);
        let mut bytes = server.head(1, "POST", "/", &[("priority", "u=6, i")], false);
        bytes.extend(server.head(3, "POST", "/", &[], false));
        bytes.extend(update(1, b"u=5, i"));
        bytes.extend(update(1, value.as_bytes()));
        bytes.extend(data(1, b"a", true));
        bytes.extend(data(3, b"b", true));
        server.send(&bytes);
        assert_eq!(data_order(&server.got()), order, "{value}");
    }
}

/// Sections 7 and 7.1. An early update changes the policy but its value is lost.
/// A late one names a stream on which there is nothing left to send.
#[test]
fn an_update_outside_the_request_only_switches_on_priorities() {
    for target in [1, 5] {
        let mut server = Server::new(usual);
        server.get(1, "/size/1");
        assert_eq!(server.body(1), (1, true));
        server.send(&update(target, b"u=0"));
        assert_eq!(server.got(), []);
        let mut bytes = server.head(3, "GET", "/size/20000", &[], true);
        bytes.extend(server.head(5, "GET", "/size/20000", &[], true));
        server.send(&bytes);
        assert_eq!(data_order(&server.got()), [3, 3, 5, 5], "{target}");
    }
}

/// Section 7.1. Discarded updates leave no count of idle streams.
#[test]
fn idle_priorities_do_not_count_towards_the_stream_limit() {
    let mut server = Server::silent(Limits::default(), usual);
    let got = server.got();
    let Got::Settings(settings) = &got[0] else {
        panic!("{got:?}");
    };
    assert!(settings.contains(&Setting::MaxConcurrentStreams(100)));
    server.send(PREFACE);
    server.frame(|out| write::settings(out, &[]));
    assert_eq!(server.got(), [Got::SettingsAck]);
    server.frame(write::settings_ack);
    server.get(1, "/never");
    for id in (3..=199).step_by(2) {
        server.send(&update(id, b"u=1"));
    }
    assert_eq!(server.got(), []);
    server.send(&update(201, b"u=1"));
    server.frame(|out| write::ping(out, *b"past 100"));
    assert_eq!(server.got(), [Got::PingAck(*b"past 100")]);
}

/// Section 7.1 and RFC 9113 section 4.2.
#[test]
fn an_update_needs_stream_zero_and_four_bytes_naming_another_stream() {
    for (frame, code) in [
        (
            raw(kind::PRIORITY_UPDATE, 0, 1, &[0, 0, 0, 1]),
            PROTOCOL_ERROR,
        ),
        (update(0, b"u=1"), PROTOCOL_ERROR),
        (
            raw(kind::PRIORITY_UPDATE, 0, 0, &[0, 0, 1]),
            FRAME_SIZE_ERROR,
        ),
    ] {
        let mut server = Server::new(usual);
        server.send(&frame);
        assert_eq!(server.got(), [Got::Goaway(0, code)]);
        assert!(server.is_shut());
    }
}

/// Section 7.1. The reserved bit and unused flags have no meaning.
#[test]
fn an_update_value_fits_in_128_bytes_or_is_ignored() {
    for (length, first) in [(128, 3), (129, 1)] {
        let mut server = Server::new(usual);
        let mut bytes = server.head(1, "GET", "/size/1", &[], true);
        bytes.extend(server.head(3, "GET", "/size/1", &[], true));
        let mut payload = 0x8000_0003_u32.to_be_bytes().to_vec();
        payload.extend(b"u=0, x=");
        payload.resize(4 + length, b'a');
        bytes.extend(raw(kind::PRIORITY_UPDATE, 0xff, 0, &payload));
        server.send(&bytes);
        assert_eq!(data_order(&server.got())[0], first, "{length}");
    }
}

/// Sections 5, 7.1 and 8. The application prefers the other order.
#[test]
fn the_answer_keeps_its_priority_field_but_the_visitor_decides_the_order() {
    let mut server = Server::new(async |request| {
        let value = match request.headers()["priority"].to_str().unwrap() {
            "u=7" => "u=0",
            "u=0" => "u=7",
            other => panic!("{other}"),
        };
        let mut answer = whole("body");
        answer
            .headers_mut()
            .insert("priority", HeaderValue::from_static(value));
        answer
    });
    let mut bytes = server.head(1, "GET", "/", &[("priority", "u=7")], true);
    bytes.extend(server.head(3, "GET", "/", &[("priority", "u=0")], true));
    bytes.extend(update(1, b"u=6"));
    server.send(&bytes);
    let bytes = server.bytes();
    // No PRIORITY_UPDATE goes back, even when both sides supplied a field.
    let mut left = bytes.as_slice();
    while !left.is_empty() {
        let head = Head::read(*left.first_chunk().unwrap());
        assert_ne!(head.kind, kind::PRIORITY_UPDATE);
        left = &left[HEAD_BYTES + head.length as usize..];
    }
    let got = server.read(&bytes);
    assert_eq!(data_order(&got), [3, 1]);
    for (id, expected) in [(3, "u=7"), (1, "u=0")] {
        assert!(got.iter().any(|frame| matches!(frame,
            Got::Head { stream, headers, .. } if *stream == id
                && headers.iter().any(|(name, value)| name == "priority" && value == expected)
        )));
    }
}

/// Sections 10 and 10.1. Count the heads as well as the body frames.
#[test]
fn a_waiting_answer_gets_every_eighth_frame() {
    for priority in ["u=0", "u=0, i", "u=7"] {
        let mut server = Server::new(usual);
        server.open_window(0, 1 << 20);
        server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(1 << 20)]));
        server.got();
        let mut bytes = server.head(1, "GET", "/size/400000", &[("priority", "u=0")], true);
        bytes.extend(server.head(3, "GET", "/size/1", &[("priority", priority)], true));
        server.send(&bytes);
        let got = server.got();
        assert!(matches!(got[7], Got::Head { stream: 3, .. }));
        assert_eq!(got[15], Got::Data(3, b"x".to_vec(), true));
        assert!(matches!(got.last(), Some(Got::Data(1, _, true))));
    }
}
