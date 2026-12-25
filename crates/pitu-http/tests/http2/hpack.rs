//! The rules of RFC 7541 that the examples leave out.

use http::StatusCode;
use pitu_http::fields::{self, Excess, Limits, integer};
use pitu_http::http2::hpack::{Decoder, Encoder, Error, Indexing, TABLE_BYTES};

use crate::invariants::{Header, read_block};

/// A header that goes into the table, without Huffman.
fn literal(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut block = vec![0x40];
    for text in [name, value] {
        integer::write(&mut block, 0, 7, text.len() as u64);
        block.extend_from_slice(text);
    }
    block
}

/// A header that is in a table as a whole.
const fn indexed(index: u8) -> u8 {
    0x80 + index
}

/// The start of a header that goes into the table, with a name from there.
const fn named_by(index: u8) -> u8 {
    0x40 + index
}

fn size_update(size: usize) -> Vec<u8> {
    let mut block = Vec::new();
    integer::write(&mut block, 0x20, 5, size as u64);
    block
}

#[test]
fn what_cannot_be_read_ends_the_connection() {
    let coding = |error| Err(Error::Coding(error));
    let cases: &[(&str, &[u8], Result<usize, Error>)] = &[
        ("an empty block", &[], Ok(0)),
        ("index 0", &[0x80], Err(Error::Index)),
        ("the last static entry", &[indexed(61)], Ok(1)),
        ("an empty table", &[indexed(62)], Err(Error::Index)),
        (
            "a huge index",
            &[0xff, 0xff, 0xff, 0xff, 0x7f],
            Err(Error::Index),
        ),
        (
            "a name without an entry",
            &[named_by(62), 0],
            Err(Error::Index),
        ),
        (
            "an index without an end",
            &[0xff, 0x80],
            coding(fields::Error::Cut),
        ),
        (
            "a number that never ends",
            &[0xff; 30],
            coding(fields::Error::Integer),
        ),
        ("no value", &[0x41], coding(fields::Error::Cut)),
        (
            "a value that is cut",
            &[0x41, 3, b'a'],
            coding(fields::Error::Cut),
        ),
        (
            "a bad padding",
            &[0x41, 0x81, 0x18],
            coding(fields::Error::Padding),
        ),
        (
            "the end mark in a value",
            &[0x41, 0x84, 0xff, 0xff, 0xff, 0xff],
            coding(fields::Error::EndMark),
        ),
        ("a new size", &[0x20, 0x82], Ok(1)),
        ("the largest size", &[0x3f, 0xe1, 0x1f], Ok(0)),
        ("one more", &[0x3f, 0xe2, 0x1f], Err(Error::TableSize)),
        ("two new sizes", &[0x20, 0x3f, 0xe1, 0x1f, 0x82], Ok(1)),
        (
            "three new sizes",
            &[0x20, 0x20, 0x20],
            Err(Error::SizeUpdate),
        ),
        (
            "a new size after a header",
            &[0x82, 0x20],
            Err(Error::SizeUpdate),
        ),
        ("an empty name", &[0x40, 0, 0], Ok(1)),
    ];
    for &(name, block, expected) in cases {
        let headers = read_block(&mut Decoder::default(), block);
        assert_eq!(headers.map(|headers| headers.len()), expected, "{name}");
    }
}

/// RFC 7541, section 4.4: the entry whose name is used can be the one that goes.
#[test]
fn an_entry_may_push_out_its_own_name() {
    let mut decoder = Decoder::default();
    let name = vec![b'n'; 2000];
    read_block(&mut decoder, &literal(&name, &[b'v'; 2000])).unwrap();
    assert_eq!(decoder.table_size(), 4032);
    // The name has index 62, and the new value makes it too large for both.
    let mut block = vec![named_by(62)];
    integer::write(&mut block, 0, 7, 100);
    block.extend_from_slice(&[b'w'; 100]);
    block.push(indexed(62));
    let headers = read_block(&mut decoder, &block).unwrap();
    let expected = Header::new(&name, [b'w'; 100], false);
    assert_eq!(headers, [expected.clone(), expected]);
    assert_eq!(decoder.table_size(), 2132);
}

#[test]
fn a_header_larger_than_the_table_leaves_it_empty() {
    let mut decoder = Decoder::default();
    read_block(&mut decoder, &literal(b"name", b"value")).unwrap();
    let largest = vec![b'v'; TABLE_BYTES - 32 - 1];
    read_block(&mut decoder, &literal(b"n", &largest)).unwrap();
    assert_eq!(decoder.table_size(), TABLE_BYTES);
    let headers = read_block(&mut decoder, &literal(b"nn", &largest)).unwrap();
    assert_eq!(headers.len(), 1);
    assert_eq!(decoder.table_size(), 0);
    assert_eq!(read_block(&mut decoder, &[indexed(62)]), Err(Error::Index));
}

#[test]
fn a_smaller_table_drops_the_oldest() {
    let mut decoder = Decoder::default();
    for value in [b"1", b"2", b"3"] {
        read_block(&mut decoder, &literal(b"n", value)).unwrap();
    }
    let block = [size_update(2 * 34), vec![indexed(62), indexed(63)]].concat();
    let headers = read_block(&mut decoder, &block).unwrap();
    let expected = [b"3", b"2"].map(|value| Header::new(b"n", value, false));
    assert_eq!(headers, expected);
    assert_eq!(read_block(&mut decoder, &[indexed(64)]), Err(Error::Index));
    read_block(&mut decoder, &size_update(0)).unwrap();
    assert_eq!((decoder.table_size(), decoder.memory()), (0, 0));
}

/// A few bytes can name a large entry many times. After the limit nobody gets them,
/// and they cost no memory. See kb.cert.org/vuls/id/421644 and pitu#83.
#[test]
fn small_blocks_do_not_become_large_ones() {
    let limits = Limits {
        bytes: 32 * 1024,
        fields: 100,
    };
    let mut decoder = Decoder::default();
    let mut unpacked = Vec::new();
    let large = literal(b"n", &[b'v'; 4000]);
    decoder
        .read(&large, &limits, &mut unpacked, |_| ())
        .unwrap();
    for (block, over, most) in [
        (vec![indexed(62); 16_000], Excess::Bytes, 8),
        (vec![indexed(2); 16_000], Excess::Bytes, 100),
        (vec![indexed(2); 101], Excess::Fields, 100),
    ] {
        let mut taken = 0;
        let count = decoder.read(&block, &limits, &mut unpacked, |_| taken += 1);
        let count = count.unwrap();
        assert_eq!(
            (count.over(&limits), count.fields),
            (Some(over), block.len())
        );
        assert!(taken <= most, "{taken}");
    }
    // The next block is read as if nothing had happened.
    let count = decoder.read(&[indexed(62)], &limits, &mut unpacked, |_| ());
    assert_eq!(count.unwrap().over(&limits), None);
    assert!(decoder.memory() < 6 * 1024, "{}", decoder.memory());
}

#[test]
fn a_table_takes_memory_when_it_is_used() {
    let (mut decoder, mut encoder) = (Decoder::default(), Encoder::default());
    let mut packed = Vec::new();
    let mut block = encoder.block(&mut packed);
    block.status(StatusCode::OK);
    block.field(b"content-length", b"1024", Indexing::Without);
    block.field(b"set-cookie", b"a=b", Indexing::Never);
    read_block(&mut decoder, &packed).unwrap();
    assert_eq!((decoder.memory(), encoder.memory()), (0, 0));
    encoder
        .block(&mut packed)
        .field(b"vary", b"accept", Indexing::Add);
    assert!(
        (1..=600).contains(&encoder.memory()),
        "{}",
        encoder.memory()
    );
}

#[test]
fn old_dates_do_not_fill_the_table() {
    let mut encoder = Encoder::default();
    let mut sizes = Vec::new();
    for second in 0..100 {
        let (minute, second) = (second / 60, second % 60);
        let date = format!("Fri, 25 Dec 2026 10:{minute:02}:{second:02} GMT");
        let headers = [("cache-control", "no-cache, private"), ("date", &date)];
        let mut packed = Vec::new();
        let mut block = encoder.block(&mut packed);
        for (name, value) in headers {
            let (name, value) = (name.as_bytes(), value.as_bytes());
            block.field(name, value, Indexing::of(name, value, false));
        }
        sizes.push(encoder.table_size());
    }
    // The other header is there, and nothing else.
    assert_eq!(sizes, [13 + 17 + 32; 100]);
}

#[test]
fn the_encoder_tells_every_smaller_size() {
    let written = |encoder: &mut Encoder| {
        let mut packed = Vec::new();
        encoder.block(&mut packed);
        packed
    };
    let mut encoder = Encoder::default();
    assert_eq!(written(&mut encoder), []);
    // Pitu does not use more than the size at the start.
    encoder.set_limit(65_536);
    assert_eq!(written(&mut encoder), []);
    encoder.set_limit(100);
    encoder.set_limit(0);
    encoder.set_limit(200);
    encoder.set_limit(1 << 20);
    assert_eq!(
        written(&mut encoder),
        [size_update(0), size_update(4096)].concat()
    );
    assert_eq!(written(&mut encoder), []);
    encoder.set_limit(50);
    encoder.set_limit(30);
    assert_eq!(written(&mut encoder), size_update(30));
}

#[test]
fn answers_get_smaller_and_secrets_stay_out() {
    let headers: &[(&[u8], &[u8])] = &[
        (b"content-type", b"text/html; charset=utf-8"),
        (b"content-length", b"1024"),
        (b"cache-control", b"no-cache, private"),
        (b"date", b"Wed, 23 Dec 2026 05:36:10 GMT"),
        (b"set-cookie", b"shop_session=abcdefghijklmnopqrstuvwxyz"),
        (b"x-frame-options", b"SAMEORIGIN"),
    ];
    let (mut decoder, mut encoder) = (Decoder::default(), Encoder::default());
    let mut sizes = Vec::new();
    for _ in 0..3 {
        let mut packed = Vec::new();
        let mut block = encoder.block(&mut packed);
        block.status(StatusCode::OK);
        for (name, value) in headers {
            block.field(name, value, Indexing::of(name, value, false));
        }
        let read = read_block(&mut decoder, &packed).unwrap();
        assert_eq!(read.len(), headers.len() + 1);
        for (read, (name, value)) in read[1..].iter().zip(headers) {
            assert_eq!(*read, Header::new(name, value, *name == b"set-cookie"));
        }
        sizes.push(packed.len());
    }
    // One byte for the status and for each of three headers. The other three have an index
    // of two bytes, a length and the value.
    let in_full = [1, 3, 4].map(|number| 2 + 1 + fields::huffman::length(headers[number].1));
    assert_eq!(sizes[1..], [4 + in_full.iter().sum::<usize>(); 2]);
    assert!(sizes[0] > sizes[1] + 40, "{sizes:?}");
}

#[test]
fn what_differs_each_time_is_not_kept() {
    let long = [b'v'; TABLE_BYTES / 4];
    for (name, value, is_sensitive, expected) in [
        (&b"vary"[..], &b"accept"[..], false, Indexing::Add),
        (b"vary", b"accept", true, Indexing::Never),
        (b"set-cookie", b"a=b", false, Indexing::Never),
        (b"etag", b"\"1\"", false, Indexing::Without),
        (b"location", b"/", false, Indexing::Without),
        (b"content-security-policy", &long, false, Indexing::Without),
    ] {
        assert_eq!(Indexing::of(name, value, is_sensitive), expected);
    }
}

/// The sum of RFC 0005 counts on this: 4,096 bytes of text and 1,024 for the list.
#[test]
fn a_full_table_stays_within_its_memory() {
    let (mut decoder, mut encoder) = (Decoder::default(), Encoder::default());
    let mut packed = Vec::new();
    for number in 0..2000_usize {
        packed.clear();
        let value = vec![b'v'; [0, 3, 40, 700][number / 500]];
        let name = format!("x{number}");
        encoder
            .block(&mut packed)
            .field(name.as_bytes(), &value, Indexing::Add);
        read_block(&mut decoder, &packed).unwrap();
        let (ours, theirs) = (encoder.memory(), decoder.memory());
        assert!(ours.max(theirs) <= 5 * 1024, "{ours} and {theirs}");
    }
    assert!(decoder.table_size() > 3 * 1024, "{}", decoder.table_size());
}

#[test]
fn a_name_comes_from_the_newest_entry() {
    let mut encoder = Encoder::default();
    let mut packed = Vec::new();
    for value in [b"1", b"2"] {
        let mut block = encoder.block(&mut packed);
        block.field(b"x-name", value, Indexing::Add);
    }
    packed.clear();
    let mut block = encoder.block(&mut packed);
    block.field(b"x-name", b"3", Indexing::Without);
    // The first index after the static table is 62.
    assert_eq!(packed, [0x0f, 62 - 15, 1, b'3']);
}
