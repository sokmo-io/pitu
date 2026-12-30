//! Each rule of RFC 9113 that needs no stream, with the error that it asks for.

use pitu_http::http2::frame::{Code, Error, Frame, HEAD_BYTES, MOST_PAYLOAD, PREFACE, Reader};
use pitu_http::http2::frame::{Rule, Setting, flag, kind, read_preface, write};

use crate::invariants::{Seen, parts, read_frames, write_any, write_frames};

const NO_ACK: u8 = 0;
/// Enough for four full frames.
const MOST_BLOCK: usize = 64 * 1024;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    write_any(&mut output, kind, flags, stream, payload);
    output
}

fn after_settings(frames: &[Vec<u8>]) -> Vec<u8> {
    [frame(kind::SETTINGS, NO_ACK, 0, &[]), frames.concat()].concat()
}

/// What the reader makes of these frames after `SETTINGS`, whole and byte by byte.
fn read(frames: &[Vec<u8>]) -> (Vec<Seen>, Option<Error>) {
    let bytes = after_settings(frames);
    let whole = read_frames([&bytes[..]], MOST_BLOCK);
    assert_eq!(whole, read_frames(parts(&bytes, &[0]), MOST_BLOCK));
    let mut frames = whole.frames;
    assert_eq!(frames.remove(0), Seen::Settings(vec![]));
    (frames, whole.end)
}

#[test]
fn every_frame_is_read() {
    let settings = [
        Setting::HeaderTableSize(1),
        Setting::EnablePush(false),
        Setting::MaxConcurrentStreams(2),
        Setting::InitialWindowSize(0x7fff_ffff),
        Setting::MaxFrameSize((1 << 24) - 1),
        Setting::MaxHeaderListSize(3),
        Setting::EnableConnectProtocol(true),
        Setting::NoRfc7540Priorities(true),
        Setting::Unknown(0x0a0a, u32::MAX),
    ];
    let expected = [
        Seen::Data {
            stream: 1,
            text: b"hello".to_vec(),
            counted: 5,
            ends_stream: false,
        },
        Seen::Data {
            stream: 0x7fff_ffff,
            text: vec![],
            counted: 256,
            ends_stream: true,
        },
        Seen::Headers {
            stream: 3,
            block: b"abc".to_vec(),
            ends_block: false,
            ends_stream: true,
        },
        Seen::Continuation(3, vec![], false),
        Seen::Continuation(3, b"def".to_vec(), true),
        Seen::Priority(9),
        Seen::Reset(3, 0xffff_ffff),
        Seen::Settings(settings.to_vec()),
        Seen::SettingsAck,
        Seen::Ping(*b"12345678"),
        Seen::PingAck(*b"87654321"),
        Seen::Goaway(7, 0),
        Seen::WindowUpdate(0, 1),
        Seen::WindowUpdate(3, 0x7fff_ffff),
        Seen::PriorityUpdate(5, b"u=1, i".to_vec()),
        Seen::Unknown(0xab, 3),
    ];
    let (seen, end) = read(&[write_frames(&expected)]);
    assert_eq!((&seen[..], end), (&expected[..], None));
}

/// What a frame has beside its content: the reserved bit, flags without a meaning,
/// padding, a priority and the text of `GOAWAY`.
#[test]
fn what_has_no_meaning_is_ignored() {
    let mut with_reserved = frame(kind::WINDOW_UPDATE, 0xff, 1, &[0x80, 0, 0, 5]);
    with_reserved[5] |= 0x80;
    let headers = frame(
        kind::HEADERS,
        flag::PADDED | flag::PRIORITY | flag::END_HEADERS,
        1,
        &[2, 0x80, 0, 0, 1, 255, b'a', b'b', 0, 0],
    );
    let goaway = frame(kind::GOAWAY, 0, 0, b"\x80\0\0\x05\0\0\0\x02some text");
    let long_priority = [&[0, 0, 0, 1][..], &[b' '; 129]].concat();
    let long_priority = frame(kind::PRIORITY_UPDATE, 0, 0, &long_priority);
    let (seen, end) = read(&[with_reserved, headers, goaway, long_priority]);
    let expected = [
        Seen::WindowUpdate(1, 5),
        Seen::Headers {
            stream: 1,
            block: b"ab".to_vec(),
            ends_block: true,
            ends_stream: false,
        },
        Seen::Goaway(5, 2),
        Seen::Unknown(kind::PRIORITY_UPDATE, 133),
    ];
    assert_eq!((&seen[..], end), (&expected[..], None));
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table")]
fn a_broken_rule_ends_the_connection() {
    let setting = |id: u8, value: u32| {
        let payload = [&[0, id][..], &value.to_be_bytes()].concat();
        frame(kind::SETTINGS, NO_ACK, 0, &payload)
    };
    let any = |kind, flags, stream, length| frame(kind, flags, stream, &vec![0; length]);
    let too_long = MOST_PAYLOAD as usize + 1;
    let open = || any(kind::HEADERS, 0, 1, 1);
    let cases: Vec<(&str, Vec<Vec<u8>>, Rule, Code)> = vec![
        // Section 4.2
        (
            "DATA over the size",
            vec![any(0, 0, 1, too_long)],
            Rule::TooLarge,
            Code::FrameSizeError,
        ),
        (
            "HEADERS over the size",
            vec![any(1, 4, 1, too_long)],
            Rule::TooLarge,
            Code::FrameSizeError,
        ),
        (
            "unknown over the size",
            vec![any(99, 0, 1, too_long)],
            Rule::TooLarge,
            Code::FrameSizeError,
        ),
        // Section 6.1
        (
            "DATA for no stream",
            vec![any(0, 0, 0, 1)],
            Rule::NeedsStream,
            Code::ProtocolError,
        ),
        (
            "DATA without its padding length",
            vec![any(0, 8, 1, 0)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "padding as long as DATA",
            vec![frame(0, 8, 1, &[2, 0, 0][..2])],
            Rule::Padding,
            Code::ProtocolError,
        ),
        // Section 6.2
        (
            "HEADERS for no stream",
            vec![any(1, 4, 0, 1)],
            Rule::NeedsStream,
            Code::ProtocolError,
        ),
        (
            "HEADERS without its priority",
            vec![any(1, 0x24, 1, 4)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "HEADERS without its padding length",
            vec![any(1, 0x2c, 1, 5)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "padding over HEADERS",
            vec![frame(1, 0x0c, 1, &[2, 0])],
            Rule::Padding,
            Code::ProtocolError,
        ),
        // Sections 6.3 and 6.4
        (
            "PRIORITY for no stream",
            vec![any(2, 0, 0, 5)],
            Rule::NeedsStream,
            Code::ProtocolError,
        ),
        (
            "RST_STREAM for no stream",
            vec![any(3, 0, 0, 4)],
            Rule::NeedsStream,
            Code::ProtocolError,
        ),
        (
            "RST_STREAM of 3 bytes",
            vec![any(3, 0, 1, 3)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "RST_STREAM of 5 bytes",
            vec![any(3, 0, 1, 5)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        // Section 6.5
        (
            "SETTINGS for a stream",
            vec![any(4, 0, 1, 0)],
            Rule::NeedsConnection,
            Code::ProtocolError,
        ),
        (
            "SETTINGS of 5 bytes",
            vec![any(4, 0, 0, 5)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "SETTINGS with an answer inside",
            vec![any(4, 1, 0, 6)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "push 2",
            vec![setting(2, 2)],
            Rule::Switch,
            Code::ProtocolError,
        ),
        (
            "window of 2^31",
            vec![setting(4, 1 << 31)],
            Rule::InitialWindowSize,
            Code::FlowControlError,
        ),
        (
            "frames of 16,383",
            vec![setting(5, 16_383)],
            Rule::MaxFrameSize,
            Code::ProtocolError,
        ),
        (
            "frames of 2^24",
            vec![setting(5, 1 << 24)],
            Rule::MaxFrameSize,
            Code::ProtocolError,
        ),
        // RFC 8441, section 3, and RFC 9218, section 2.1
        (
            "CONNECT 2",
            vec![setting(8, 2)],
            Rule::Switch,
            Code::ProtocolError,
        ),
        (
            "no priorities 2",
            vec![setting(9, 2)],
            Rule::Switch,
            Code::ProtocolError,
        ),
        // Section 6.6
        (
            "PUSH_PROMISE",
            vec![any(5, 4, 1, 4)],
            Rule::Push,
            Code::ProtocolError,
        ),
        // Sections 6.7 and 6.8
        (
            "PING for a stream",
            vec![any(6, 0, 1, 8)],
            Rule::NeedsConnection,
            Code::ProtocolError,
        ),
        (
            "PING of 7 bytes",
            vec![any(6, 0, 0, 7)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "GOAWAY for a stream",
            vec![any(7, 0, 1, 8)],
            Rule::NeedsConnection,
            Code::ProtocolError,
        ),
        (
            "GOAWAY of 7 bytes",
            vec![any(7, 0, 0, 7)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        // Section 6.9
        (
            "WINDOW_UPDATE of 3 bytes",
            vec![any(8, 0, 1, 3)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "WINDOW_UPDATE of 5 bytes",
            vec![any(8, 0, 1, 5)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "WINDOW_UPDATE by 0",
            vec![any(8, 0, 0, 4)],
            Rule::NoIncrement,
            Code::ProtocolError,
        ),
        // Sections 4.3 and 6.10
        (
            "CONTINUATION alone",
            vec![any(9, 4, 1, 1)],
            Rule::NoOpenBlock,
            Code::ProtocolError,
        ),
        (
            "CONTINUATION for no stream",
            vec![any(9, 4, 0, 1)],
            Rule::NoOpenBlock,
            Code::ProtocolError,
        ),
        (
            "CONTINUATION for no stream in a block",
            vec![open(), any(9, 4, 0, 1)],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        (
            "CONTINUATION of a whole block",
            vec![any(1, 4, 1, 1), any(9, 4, 1, 1)],
            Rule::NoOpenBlock,
            Code::ProtocolError,
        ),
        (
            "CONTINUATION of another stream",
            vec![open(), any(9, 4, 3, 1)],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        (
            "DATA in a block",
            vec![open(), any(0, 0, 1, 1)],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        (
            "HEADERS in a block",
            vec![open(), open()],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        (
            "PRIORITY in a block",
            vec![open(), any(2, 0, 1, 5)],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        (
            "unknown in a block",
            vec![open(), any(99, 0, 1, 1)],
            Rule::OpenBlock,
            Code::ProtocolError,
        ),
        // RFC 9218, section 7.1
        (
            "PRIORITY_UPDATE for a stream",
            vec![any(16, 0, 1, 4)],
            Rule::NeedsConnection,
            Code::ProtocolError,
        ),
        (
            "PRIORITY_UPDATE of 3 bytes",
            vec![any(16, 0, 0, 3)],
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            "PRIORITY_UPDATE of stream 0",
            vec![any(16, 0, 0, 4)],
            Rule::NeedsStream,
            Code::ProtocolError,
        ),
        // Limits of Pitu
        (
            "33 settings",
            vec![any(4, 0, 0, 33 * 6)],
            Rule::ManySettings,
            Code::EnhanceYourCalm,
        ),
    ];
    for (name, frames, rule, code) in cases {
        let error = Error::Connection(rule);
        assert_eq!(read(&frames).1, Some(error), "{name}");
        assert_eq!(error.code(), code, "{name}");
    }
}

#[test]
fn the_most_settings_are_read() {
    let (frames, end) = read(&[frame(kind::SETTINGS, NO_ACK, 0, &[0; 32 * 6])]);
    assert_eq!((frames.len(), end), (1, None));
}

/// Section 5.4.2: the frame is dropped and the connection goes on.
#[test]
fn some_rules_end_a_stream_only() {
    for (bytes, rule, code) in [
        (
            frame(kind::PRIORITY, 0, 5, &[0; 6]),
            Rule::Size,
            Code::FrameSizeError,
        ),
        (
            frame(kind::WINDOW_UPDATE, 0, 5, &[0; 4]),
            Rule::NoIncrement,
            Code::ProtocolError,
        ),
    ] {
        let (seen, end) = read(&[bytes, frame(kind::PING, 0, 0, b"12345678")]);
        let error = Error::Stream(5, rule);
        assert_eq!(seen, [Seen::Refused(error), Seen::Ping(*b"12345678")]);
        assert_eq!((end, error.code()), (None, code));
    }
}

/// kb.cert.org/vuls/id/421644: a header block without an end.
#[test]
fn a_header_block_has_an_end() {
    let part = |kind, length: usize| frame(kind, 0, 1, &vec![0; length]);
    let full = MOST_PAYLOAD as usize;
    let mut frames = vec![part(kind::HEADERS, full)];
    frames.extend(vec![part(kind::CONTINUATION, full); 3]);
    assert_eq!(read(&frames).1, None);
    frames.push(part(kind::CONTINUATION, 1));
    assert_eq!(read(&frames).1, Some(Error::Connection(Rule::LargeBlock)));

    // Empty frames have no bytes, so they are counted.
    let mut frames = vec![part(kind::HEADERS, 0)];
    frames.extend(vec![part(kind::CONTINUATION, 0); 11]);
    assert_eq!(read(&frames).1, None);
    let mut with_end = frames.clone();
    with_end.push(frame(kind::CONTINUATION, flag::END_HEADERS, 1, &[]));
    with_end.push(part(kind::HEADERS, 0));
    assert_eq!(read(&with_end).1, None);
    frames.push(part(kind::CONTINUATION, 0));
    let error = Error::Connection(Rule::LongBlock);
    assert_eq!(read(&frames).1, Some(error));
    assert_eq!(error.code(), Code::EnhanceYourCalm);
}

/// A limit works on the head of a frame, before its payload has to be kept.
#[test]
fn a_refusal_does_not_wait_for_the_payload() {
    for (kind, flags, length, rule) in [
        (kind::DATA, 0, MOST_PAYLOAD + 1, Rule::TooLarge),
        (kind::HEADERS, flag::END_HEADERS, 1025, Rule::LargeBlock),
        (kind::SETTINGS, 0, 6000, Rule::ManySettings),
        (kind::PUSH_PROMISE, 0, 100, Rule::Push),
    ] {
        let stream = u32::from(kind != kind::SETTINGS);
        let mut bytes = frame(kind, flags, stream, &vec![0; length as usize]);
        bytes.truncate(HEAD_BYTES);
        let bytes = after_settings(&[bytes]);
        let end = read_frames([&bytes[..]], 1024).end;
        assert_eq!(end, Some(Error::Connection(rule)), "{kind}");
    }
}

#[test]
fn data_does_not_wait_for_its_frame() {
    let bytes = frame(
        kind::DATA,
        flag::PADDED | flag::END_STREAM,
        1,
        b"\x02hello\0\0",
    );
    let bytes = after_settings(&[bytes]);
    let mut reader = Reader::new(MOST_BLOCK);
    let mut seen = Vec::new();
    let (mut start, mut most_left) = (0, 0);
    for end in 1..=bytes.len() {
        let mut input = &bytes[start..end];
        while let Some(frame) = reader.next(&mut input).unwrap() {
            if let Frame::Data(data) = frame {
                let ends = (data.starts_frame, data.ends_frame, data.ends_stream);
                seen.push((data.text, data.counted, ends));
            }
        }
        start = end - input.len();
        most_left = most_left.max(input.len());
    }
    let middle = (false, false, false);
    let expected: [(&[u8], u32, _); 7] = [
        // The length of the padding counts too.
        (b"h", 2, (true, false, false)),
        (b"e", 1, middle),
        (b"l", 1, middle),
        (b"l", 1, middle),
        (b"o", 1, middle),
        (b"", 1, middle),
        (b"", 1, (false, true, true)),
    ];
    // The length of the padding alone is a part already.
    assert_eq!(seen[0], (&b""[..], 1, (true, false, false)));
    assert_eq!(seen[1], (&b"h"[..], 1, middle));
    assert_eq!(seen[2..], expected[1..]);
    assert_eq!(most_left, HEAD_BYTES, "only the head waits");
}

#[test]
fn a_connection_starts_with_the_preface_and_settings() {
    for end in 0..PREFACE.len() {
        let mut input = &PREFACE[..end];
        assert_eq!(read_preface(&mut input), Ok(false));
        assert_eq!(input.len(), end);
    }
    let mut input = &[PREFACE, b"rest"].concat()[..];
    assert_eq!(read_preface(&mut input), Ok(true));
    assert_eq!(input, b"rest");
    let refused = Error::Connection(Rule::Preface);
    for other in [
        &b"GET / HTTP/1.1\r\n"[..],
        b"PRI * HTTP/2.0\r\n\r\nSM\r\n\n",
        b"\x16",
    ] {
        assert_eq!(read_preface(&mut &other[..]), Err(refused));
    }
    for first in [
        frame(kind::PING, 0, 0, &[0; 8]),
        frame(kind::SETTINGS, flag::ACK, 0, &[]),
        frame(99, 0, 0, &[]),
    ] {
        assert_eq!(read_frames([&first[..]], MOST_BLOCK).end, Some(refused));
    }
}

/// Section 4.1: flags without a meaning and the reserved bit stay 0. No frame has the
/// flag for padding, so there is none to fill either.
#[test]
fn a_written_frame_has_only_flags_with_a_meaning() {
    type Write = fn(&mut Vec<u8>);
    let cases: [(Write, u8, u8, u32); 11] = [
        (|output| write::data(output, 5, 0, false), kind::DATA, 0, 5),
        (
            |output| write::data(output, 5, 0, true),
            kind::DATA,
            flag::END_STREAM,
            5,
        ),
        (
            |output| write::headers(output, 5, false, 9, |_| {}),
            kind::HEADERS,
            flag::END_HEADERS,
            5,
        ),
        (
            |output| write::headers(output, 5, true, 9, |_| {}),
            kind::HEADERS,
            flag::END_HEADERS | flag::END_STREAM,
            5,
        ),
        (
            |output| write::reset(output, 5, Code::Cancel),
            kind::RST_STREAM,
            0,
            5,
        ),
        (
            |output| write::settings(output, &[Setting::MaxHeaderListSize(1)]),
            kind::SETTINGS,
            0,
            0,
        ),
        (write::settings_ack, kind::SETTINGS, flag::ACK, 0),
        (|output| write::ping(output, [1; 8]), kind::PING, 0, 0),
        (
            |output| write::ping_ack(output, [1; 8]),
            kind::PING,
            flag::ACK,
            0,
        ),
        (
            |output| write::goaway(output, u32::MAX, Code::NoError),
            kind::GOAWAY,
            0,
            0,
        ),
        (
            |output| write::window_update(output, 5, 1),
            kind::WINDOW_UPDATE,
            0,
            5,
        ),
    ];
    for (write, kind, flags, stream) in cases {
        let mut output = Vec::new();
        write(&mut output);
        assert_eq!(output[3..5], [kind, flags]);
        // With the reserved bit, which a reader would hide.
        assert_eq!(output[5..HEAD_BYTES], stream.to_be_bytes(), "{kind}");
        if kind == kind::GOAWAY {
            assert_eq!(output[HEAD_BYTES], 0x7f);
        }
    }
    let mut output = Vec::new();
    write::headers(&mut output, 5, true, 1, |output| {
        output.extend_from_slice(b"ab");
    });
    // The end of the stream is only in the first of the two.
    assert_eq!(output[3..5], [kind::HEADERS, flag::END_STREAM]);
    let next = &output[HEAD_BYTES + 1..];
    assert_eq!(next[3..5], [kind::CONTINUATION, flag::END_HEADERS]);
}

#[test]
fn a_large_header_block_goes_into_several_frames() {
    let block: Vec<u8> = (0..=255).cycle().take(1000).collect();
    for (most, sizes) in [
        (1000, &[1000][..]),
        (999, &[999, 1]),
        (500, &[500, 500]),
        (400, &[400, 400, 200]),
    ] {
        let mut output = b"before".to_vec();
        write::headers(&mut output, 1, true, most, |output| {
            output.extend_from_slice(&block);
        });
        let (seen, end) = read(&[output[6..].to_vec()]);
        assert_eq!((&output[..6], end), (&b"before"[..], None));
        let mut together = Vec::new();
        for (number, (frame, size)) in seen.iter().zip(sizes).enumerate() {
            let (part, is_last) = match frame {
                Seen::Headers {
                    block,
                    ends_block,
                    ends_stream: true,
                    ..
                } if number == 0 => (block, ends_block),
                Seen::Continuation(1, block, ends_block) if number > 0 => (block, ends_block),
                other => panic!("{other:?}"),
            };
            assert_eq!((part.len(), *is_last), (*size, number + 1 == sizes.len()));
            together.extend_from_slice(part);
        }
        assert_eq!((seen.len(), &together), (sizes.len(), &block));
    }
}
