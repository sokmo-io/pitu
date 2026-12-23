//! Request streams.

use bytes::Bytes;
use pitu_http::http3::frame::{write_data, write_headers};
use pitu_http::http3::request::{MOST_IGNORED, MOST_TRAILER_BYTES, Part, Reader};
use pitu_http::http3::{Code, Error, varint};

const HEAD_BYTES: usize = 1_000;

/// Everything in the stream, and how it ends.
fn read(input: &[u8]) -> (Vec<Part>, Result<(), Error>) {
    let mut reader = Reader::new(HEAD_BYTES);
    let mut input = Bytes::copy_from_slice(input);
    let mut parts = Vec::new();
    loop {
        match reader.next(&mut input) {
            Ok(Some(part)) => parts.push(part),
            Ok(None) => return (parts, reader.finish()),
            Err(error) => return (parts, Err(error)),
        }
    }
}

fn unexpected() -> Result<(), Error> {
    Err(Code::FrameUnexpected.into())
}

#[test]
fn head_body_and_trailers() {
    let mut stream = vec![0x21, 1, 9];
    write_headers(b"head", &mut stream);
    write_data(3, &mut stream);
    stream.extend_from_slice(b"one");
    // An empty part, and one that nobody knows.
    stream.extend_from_slice(&[0, 0, 0x40, 0x21, 2, 9, 9]);
    write_data(3, &mut stream);
    stream.extend_from_slice(b"two");
    write_headers(b"trailers", &mut stream);
    stream.extend_from_slice(&[0x21, 0]);

    let (parts, end) = read(&stream);
    assert_eq!(end, Ok(()));
    assert_eq!(
        parts,
        [
            Part::Head(Bytes::from_static(b"head")),
            Part::Data(Bytes::from_static(b"one")),
            Part::Data(Bytes::from_static(b"two")),
            Part::Trailers(Bytes::from_static(b"trailers")),
        ]
    );
}

#[test]
fn a_wrong_order() {
    // Body before the head.
    assert_eq!(read(&[0, 1, 9]).1, unexpected());
    assert_eq!(read(&[0, 0]).1, unexpected());
    // Body and headers after the trailers.
    assert_eq!(read(&[1, 0, 1, 0, 0, 1, 9]).1, unexpected());
    assert_eq!(read(&[1, 0, 1, 0, 1, 0]).1, unexpected());
    // Frames of the control stream, of a server and of HTTP/2.
    for kind in [3, 4, 5, 7, 13, 2, 6, 8, 9] {
        assert_eq!(read(&[1, 0, kind, 0]).1, unexpected(), "{kind}");
        assert_eq!(read(&[kind, 0]).1, unexpected(), "{kind}");
    }
}

#[test]
fn an_early_end() {
    assert_eq!(read(&[]).1, Err(Error::Incomplete));
    assert_eq!(read(&[0x21, 0]).1, Err(Error::Incomplete));
    for cut in [
        &[1][..],
        &[1, 2, 9],
        &[1, 0, 0, 2, 9],
        &[1, 0, 0x21, 1],
        &[0x40],
    ] {
        assert_eq!(read(cut).1, Err(Code::FrameError.into()), "{cut:?}");
    }
}

#[test]
fn headers_that_are_too_large() {
    // It is known before the first byte of them arrives.
    let start = |length: usize, stream: &mut Vec<u8>| {
        stream.push(1);
        varint::write(length as u64, stream);
    };
    let mut stream = Vec::new();
    start(HEAD_BYTES + 1, &mut stream);
    assert_eq!(read(&stream), (vec![], Err(Error::HeadersTooLarge)));

    let mut stream = Vec::new();
    write_headers(&[7; HEAD_BYTES], &mut stream);
    assert_eq!(read(&stream).1, Ok(()));
    start(MOST_TRAILER_BYTES + 1, &mut stream);
    assert_eq!(read(&stream).1, Err(Error::HeadersTooLarge));
}

#[test]
fn frames_without_a_meaning_run_out() {
    let most = usize::try_from(MOST_IGNORED).unwrap() / 2;
    for empty in [[0x21, 0], [0, 0]] {
        let stream = [&[1, 0][..], &empty.repeat(most)].concat();
        assert_eq!(read(&stream).1, Ok(()));
        let stream = [&stream[..], &empty].concat();
        assert_eq!(read(&stream).1, Err(Code::ExcessiveLoad.into()));
    }
    let mut stream = vec![0x21];
    varint::write(varint::MOST, &mut stream);
    assert_eq!(read(&stream).1, Err(Code::ExcessiveLoad.into()));
}

#[test]
fn a_part_that_is_complete_is_not_copied() {
    let mut stream = Vec::new();
    write_headers(b"head", &mut stream);
    let mut input = Bytes::from(stream);
    let there = input[2..].as_ptr();
    let part = Reader::new(HEAD_BYTES).next(&mut input).unwrap();
    let Some(Part::Head(head)) = part else {
        panic!("{part:?}");
    };
    assert_eq!(head.as_ptr(), there);
}
