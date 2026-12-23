//! What must hold for any bytes from a visitor, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz targets in `fuzz/` share these
//! checks. Each function panics when an invariant is broken, and tells whether the
//! input was accepted.

use bytes::Bytes;
use pitu_http::fields::{Limits, OVERHEAD};
use pitu_http::http3::control::{self, Settings};
use pitu_http::http3::qpack::{self, DecoderStream, EncoderStream, Section};
use pitu_http::http3::request::{MOST_TRAILER_BYTES, Part, Reader};
use pitu_http::http3::stream::{Kind, Start};
use pitu_http::http3::{Code, Error};

/// Small, so that short inputs reach them.
const HEAD_BYTES: usize = 300;
const LIMITS: Limits = Limits {
    bytes: 400,
    fields: 8,
};

/// The sizes of the parts, from the input itself. The first two are the whole input
/// and single bytes.
fn cuts(input: &[u8]) -> [usize; 3] {
    let some = input.iter().fold(7, |sum: usize, &byte| {
        sum.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    [input.len().max(1), 1, 2 + some % 9]
}

fn parts(input: &[u8], size: usize) -> impl Iterator<Item = Bytes> {
    let input = Bytes::copy_from_slice(input);
    (0..input.len())
        .step_by(size)
        .map(move |start| input.slice(start..input.len().min(start + size)))
}

/// Everything that is the same in all three ways to cut the input.
fn same<T: PartialEq + std::fmt::Debug>(input: &[u8], read: impl Fn(usize) -> T) -> T {
    let [whole, bytes, some] = cuts(input).map(read);
    assert_eq!(whole, bytes, "in single bytes");
    assert_eq!(whole, some, "in parts");
    whole
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Message {
    head: Option<Bytes>,
    body: Vec<u8>,
    trailers: Option<Bytes>,
}

/// A request stream has one reading, however it is cut.
pub fn check_request(input: &[u8]) -> bool {
    let (message, end) = same(input, |size| {
        let mut reader = Reader::new(HEAD_BYTES);
        let mut message = Message::default();
        for mut part in parts(input, size) {
            loop {
                match reader.next(&mut part) {
                    Ok(Some(piece)) => add(&mut message, piece),
                    Ok(None) => break assert!(part.is_empty(), "bytes are left"),
                    Err(error) => return (message, Err(error)),
                }
            }
        }
        (message, reader.finish())
    });
    let Message {
        head,
        body,
        trailers,
    } = message;
    let sizes = [&head, &trailers].map(|part| part.as_ref().map_or(0, Bytes::len));
    assert!(sizes[0] <= HEAD_BYTES && sizes[1] <= MOST_TRAILER_BYTES);
    assert!(sizes[0] + sizes[1] + body.len() <= input.len());
    match end {
        Ok(()) => assert!(head.is_some(), "a request without a head"),
        Err(Error::Incomplete) => assert!(head.is_none(), "there was a head"),
        Err(_) => {}
    }
    end.is_ok()
}

fn add(message: &mut Message, part: Part) {
    match part {
        Part::Head(packed) => {
            assert!(message.head.replace(packed).is_none(), "a second head");
        }
        Part::Data(data) => {
            assert!(!data.is_empty(), "an empty part");
            assert!(message.head.is_some() && message.trailers.is_none());
            message.body.extend_from_slice(&data);
        }
        Part::Trailers(packed) => {
            assert!(message.head.is_some());
            assert!(message.trailers.replace(packed).is_none(), "twice");
        }
    }
}

/// A one-way stream has one reading, however it is cut.
pub fn check_one_way(input: &[u8]) -> bool {
    let (kind, settings, end) = same(input, |size| {
        let mut start = Start::default();
        let mut kind = None;
        let mut control = control::Reader::default();
        let mut decoder = DecoderStream::default();
        let mut settings: Option<Settings> = None;
        for mut part in parts(input, size) {
            let end = loop {
                let end = match kind {
                    None => match start.read(&mut part) {
                        Ok(Some(known)) => {
                            kind = Some(known);
                            continue;
                        }
                        end => end.map(|_| ()),
                    },
                    Some(Kind::Control) => match control.read(&mut part) {
                        Ok(Some(new)) => {
                            assert!(settings.replace(new).is_none(), "settings come once");
                            continue;
                        }
                        end => end.map(|_| assert!(part.is_empty(), "bytes are left")),
                    },
                    Some(Kind::Encoder) => EncoderStream.read(&part),
                    Some(Kind::Decoder) => decoder.read(&part),
                    Some(Kind::Unknown) => Ok(()),
                };
                break end;
            };
            if end.is_err() {
                return (kind, settings, end);
            }
        }
        (kind, settings, Ok(()))
    });
    let of_qpack = [Code::EncoderStreamError, Code::DecoderStreamError];
    if let Err(code) = end {
        let is_control = kind == Some(Kind::Control);
        let is_qpack = matches!(kind, Some(Kind::Encoder | Kind::Decoder));
        assert_eq!(is_qpack, of_qpack.contains(&code), "{code}");
        assert!(is_control || is_qpack || code == Code::StreamCreationError);
    }
    assert!(settings.is_none() || kind == Some(Kind::Control));
    end.is_ok() && kind.is_some()
}

/// What comes out of packed headers is within the limits, and the same comes out when
/// it is packed again.
pub fn check_fields(input: &[u8]) -> bool {
    let mut unpacked = Vec::new();
    let fields = match unpack(input, &mut unpacked) {
        Ok(fields) => fields,
        Err(error) => {
            let is_known = matches!(
                error,
                Error::HeadersTooLarge | Error::Connection(Code::DecompressionFailed)
            );
            assert!(is_known, "{error}");
            return false;
        }
    };
    let bytes: usize = fields
        .iter()
        .map(|(name, value, _)| name.len() + value.len() + OVERHEAD)
        .sum();
    assert!(bytes <= LIMITS.bytes && fields.len() <= LIMITS.fields);

    let mut packed = Vec::new();
    let mut section = Section::new(&mut packed);
    for (name, value, is_secret) in &fields {
        section.field(name, value, *is_secret);
    }
    assert_eq!(unpack(&packed, &mut unpacked), Ok(fields));
    true
}

type Fields = Vec<(Vec<u8>, Vec<u8>, bool)>;

fn unpack(packed: &[u8], unpacked: &mut Vec<u8>) -> Result<Fields, Error> {
    let mut fields = Vec::new();
    qpack::read(packed, &LIMITS, unpacked, |field| {
        let (name, value) = (field.name.to_vec(), field.value.to_vec());
        fields.push((name, value, field.is_never_indexed));
    })?;
    Ok(fields)
}
