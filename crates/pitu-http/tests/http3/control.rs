//! The control stream, and what the other one-way streams are for.

use bytes::Bytes;
use pitu_http::http3::control::{EARNED, MOST_CREDIT, MOST_SETTINGS_BYTES, Reader, Settings};
use pitu_http::http3::frame::write_goaway;
use pitu_http::http3::stream::{self, Kind, Opened, Start};
use pitu_http::http3::{Code, varint};

/// Read frames on a new control stream.
fn read(input: &[u8]) -> Result<Option<Settings>, Code> {
    let mut reader = Reader::default();
    let mut input = Bytes::copy_from_slice(input);
    let settings = reader.read(&mut input)?;
    reader.read(&mut input)?;
    Ok(settings)
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let length = u8::try_from(payload.len()).unwrap();
    assert!(kind < 64 && length < 64);
    [&[kind, length], payload].concat()
}

/// Read a frame after empty settings.
fn read_after_settings(kind: u8, payload: &[u8]) -> Result<Option<Settings>, Code> {
    read(&[frame(4, &[]), frame(kind, payload)].concat())
}

#[test]
fn settings_come_first_and_once() {
    assert_eq!(read(&frame(4, &[])), Ok(Some(Settings::default())));
    for kind in [0, 1, 3, 5, 7, 13, 0x21] {
        assert_eq!(read(&frame(kind, &[0])), Err(Code::MissingSettings));
    }
    let again = read_after_settings(4, &[]);
    assert_eq!(again, Err(Code::FrameUnexpected));
}

#[test]
fn what_settings_say() {
    // A table of 4096 bytes, 100 streams that wait, headers of 16 KiB, and one that
    // nobody knows.
    let payload = [
        0x01, 0x50, 0x00, 0x07, 0x40, 0x64, 0x06, 0x80, 0, 0x40, 0, 0x21, 5,
    ];
    let settings = read(&frame(4, &payload)).unwrap().unwrap();
    assert_eq!(settings.max_field_section_size, Some(16 * 1024));

    for http2 in [0, 2, 3, 4, 5] {
        assert_eq!(read(&frame(4, &[http2, 0])), Err(Code::SettingsError));
    }
    let twice = [0x21, 0, 0x06, 1, 0x21, 0];
    assert_eq!(read(&frame(4, &twice)), Err(Code::SettingsError));
    for cut in [&[0x06][..], &[0x40], &[0x06, 0x40]] {
        assert_eq!(read(&frame(4, cut)), Err(Code::FrameError));
    }

    let most = usize::try_from(MOST_SETTINGS_BYTES).unwrap();
    let mut largest = vec![4];
    varint::write(MOST_SETTINGS_BYTES, &mut largest);
    let mut numbers = 0x1000_u64..;
    while largest.len() < 3 + most {
        varint::write(0x4000_0000 + numbers.next().unwrap(), &mut largest);
        largest.extend_from_slice(&[0xc0, 0, 0, 0, 0, 0, 0, 0]);
    }
    assert_eq!(read(&largest), Ok(Some(Settings::default())));

    let mut large = vec![4];
    varint::write(MOST_SETTINGS_BYTES + 1, &mut large);
    assert_eq!(read(&large), Err(Code::ExcessiveLoad));
}

#[test]
fn our_own_settings() {
    let settings = Settings {
        max_field_section_size: Some(32 * 1024),
    };
    let mut stream = Vec::new();
    stream::write_control(&mut stream);
    settings.write(&mut stream);
    assert_eq!(stream, [0, 4, 7, 6, 0x80, 0, 0x80, 0, 0x21, 0]);

    let mut stream = Bytes::from(stream);
    let kind = Start::default().read(&mut stream);
    assert_eq!(kind, Ok(Some(Kind::Control)));
    assert_eq!(Reader::default().read(&mut stream), Ok(Some(settings)));
}

#[test]
fn frames_that_belong_elsewhere() {
    // Body, headers, a promise, and what only HTTP/2 has.
    for kind in [0, 1, 5, 2, 6, 8, 9] {
        let end = read_after_settings(kind, &[]);
        assert_eq!(end, Err(Code::FrameUnexpected), "{kind}");
    }
    assert!(read_after_settings(0x21, &[1, 2, 3]).is_ok());
}

#[test]
fn numbers_of_pushes_go_in_one_direction() {
    let two = |kind, first, second| {
        let frames = [frame(4, &[]), frame(kind, &[first]), frame(kind, &[second])];
        read(&frames.concat()).err()
    };
    // The most pushes can only grow, and the last one that is taken only shrink.
    assert_eq!(two(13, 5, 5), None);
    assert_eq!(two(13, 5, 6), None);
    assert_eq!(two(13, 5, 4), Some(Code::IdError));
    assert_eq!(two(7, 5, 5), None);
    assert_eq!(two(7, 5, 4), None);
    assert_eq!(two(7, 5, 6), Some(Code::IdError));
    // There is no push that could be cancelled.
    let cancel = read_after_settings(3, &[0]);
    assert_eq!(cancel, Err(Code::IdError));

    for kind in [3, 7, 13] {
        for payload in [&[][..], &[0, 0], &[0x40], &[0; 9]] {
            let end = read_after_settings(kind, payload);
            assert_eq!(end, Err(Code::FrameError), "{kind} {payload:?}");
        }
    }
}

#[test]
fn frames_without_requests_run_out() {
    let mut reader = Reader::default();
    let mut read = |frame: &[u8]| reader.read(&mut Bytes::copy_from_slice(frame));
    read(&frame(4, &[])).unwrap();
    let empty = [0x21, 0];
    for _ in 0..MOST_CREDIT / 2 {
        assert_eq!(read(&empty), Ok(None));
    }
    assert_eq!(read(&empty), Err(Code::ExcessiveLoad));

    // Each request pays for some more.
    let mut reader = Reader::default();
    let mut start = Bytes::from(frame(4, &[]));
    reader.read(&mut start).unwrap();
    for _ in 0..100 {
        for _ in 0..EARNED / 2 {
            reader.read(&mut Bytes::from_static(&[0x21, 0])).unwrap();
        }
        reader.earn();
    }

    // Many requests do not save up for later.
    for _ in 0..1_000 {
        reader.earn();
    }
    let mut large = vec![0x21];
    varint::write(MOST_CREDIT, &mut large);
    let end = reader.clone().read(&mut Bytes::from(large));
    assert_eq!(end, Err(Code::ExcessiveLoad));

    // A frame that would never end is refused before it starts.
    let mut endless = vec![0x21];
    varint::write(varint::MOST, &mut endless);
    let end = reader.read(&mut Bytes::from(endless));
    assert_eq!(end, Err(Code::ExcessiveLoad));
}

#[test]
fn the_end_of_a_connection() {
    let mut frames = Vec::new();
    write_goaway(varint::MOST - 3, &mut frames);
    write_goaway(8, &mut frames);
    let last = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfc];
    assert_eq!(frames, [&[7, 8][..], &last, &[7, 1, 8]].concat());
}

#[test]
fn one_way_streams() {
    let read = |bytes: &'static [u8]| {
        let mut input = Bytes::from_static(bytes);
        let kind = Start::default().read(&mut input);
        (kind, input.len())
    };
    assert_eq!(read(&[0, 9]), (Ok(Some(Kind::Control)), 1));
    assert_eq!(read(&[2, 9]), (Ok(Some(Kind::Encoder)), 1));
    // Longer than it could be, which is allowed.
    assert_eq!(read(&[0x40, 3]), (Ok(Some(Kind::Decoder)), 0));
    assert_eq!(read(&[0x21, 9, 9]), (Ok(Some(Kind::Unknown)), 2));
    assert_eq!(read(&[0x40]), (Ok(None), 0));
    // Only a server pushes.
    assert_eq!(read(&[1]).0, Err(Code::StreamCreationError));

    let mut opened = Opened::default();
    for kind in [Kind::Control, Kind::Encoder, Kind::Decoder] {
        assert_eq!(opened.add(kind), Ok(()));
        assert_eq!(opened.add(kind), Err(Code::StreamCreationError));
        assert_eq!(opened.add(Kind::Unknown), Ok(()));
    }
}

#[test]
fn every_code_has_its_number() {
    let numbers: Vec<_> = Code::ALL.iter().map(|code| code.value()).collect();
    let standard: Vec<_> = (0x100..=0x110).chain(0x200..=0x202).collect();
    assert_eq!(numbers, standard);
    assert_eq!(Code::NoError.to_string(), "H3_NO_ERROR");
}
