//! Numbers, Huffman texts and limits, which HTTP/2 and HTTP/3 share.

use pitu_http::fields::text::{self, Text};
use pitu_http::fields::{Count, Error, Excess, Limits, huffman, integer};

/// RFC 7541, C.1, and the ends of every range.
#[test]
fn numbers_have_one_shortest_form() {
    let cases: &[(u32, u64, &[u8])] = &[
        (5, 10, &[0b01010]),
        (5, 1337, &[0b11111, 0b1001_1010, 0b0000_1010]),
        (8, 42, &[0b0010_1010]),
        (5, 30, &[30]),
        (5, 31, &[31, 0]),
        (5, 31 + 127, &[31, 127]),
        (5, 31 + 128, &[31, 128, 1]),
        (1, 0, &[0]),
        (1, 1, &[1, 0]),
        (8, 255, &[255, 0]),
        (
            8,
            integer::MOST,
            &[255, 0x80, 0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x3f],
        ),
    ];
    for &(prefix, number, bytes) in cases {
        let mut written = Vec::new();
        integer::write(&mut written, 0, prefix, number);
        assert_eq!(written, bytes, "{number}");
        let mut input = bytes;
        assert_eq!(integer::read(&mut input, prefix), Ok(number));
        assert_eq!(input, []);
        for end in 0..bytes.len() {
            let mut input = &bytes[..end];
            assert_eq!(integer::read(&mut input, prefix), Err(Error::Cut));
            assert_eq!(input.len(), end, "nothing is taken");
        }
    }
}

#[test]
fn the_other_bits_of_the_first_byte_stay() {
    for prefix in 1..8 {
        let first = u8::MAX << prefix;
        let mut written = Vec::new();
        integer::write(&mut written, first, prefix, 500);
        assert_eq!(written[0], u8::MAX);
        assert_eq!(integer::read(&mut &written[..], prefix), Ok(500));
        written.clear();
        integer::write(&mut written, first, prefix, 0);
        assert_eq!(written, [first]);
    }
}

#[test]
fn a_number_has_an_end() {
    let cases: &[(&[u8], Result<u64, Error>)] = &[
        // Zeros at the end add nothing, so they are allowed up to a length.
        (&[31, 0x80, 0], Ok(31)),
        (
            &[31, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0],
            Ok(31),
        ),
        (
            &[31, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0],
            Err(Error::Integer),
        ),
        (&[0xff; 100], Err(Error::Integer)),
        (
            &[31, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
            Err(Error::Integer),
        ),
        (&[31, 0xff, 0xff], Err(Error::Cut)),
        (&[], Err(Error::Cut)),
    ];
    for &(bytes, expected) in cases {
        assert_eq!(integer::read(&mut &bytes[..], 5), expected, "{bytes:x?}");
    }
}

fn unpacked(packed: &[u8]) -> Result<Vec<u8>, Error> {
    let mut text = Vec::new();
    huffman::read(packed, &mut text).map(|()| text)
}

#[test]
fn every_byte_can_be_packed_at_every_place() {
    for byte in 0..=u8::MAX {
        // One to eight symbols of five bits move the code through a whole byte.
        for before in 0..8 {
            for after in 0..8 {
                let text = [vec![b'a'; before], vec![byte], vec![b'e'; after]].concat();
                let mut packed = Vec::new();
                huffman::write(&mut packed, &text);
                assert_eq!(packed.len(), huffman::length(&text));
                assert_eq!(unpacked(&packed), Ok(text));
            }
        }
    }
}

#[test]
fn a_long_text_is_unpacked_from_every_bit() {
    for byte in 0..=u8::MAX {
        for before in 0..24 {
            let text = [vec![b'a'; before], vec![byte; 3], vec![b'e'; 24]].concat();
            let mut packed = Vec::new();
            huffman::write(&mut packed, &text);
            assert_eq!(unpacked(&packed), Ok(text));
        }
    }
}

#[test]
fn a_long_text_keeps_the_rules_for_its_end() {
    for letters in 24..32 {
        let text = vec![b'a'; letters];
        let mut packed = Vec::new();
        huffman::write(&mut packed, &text);
        let whole = packed.len();
        // A whole byte of ones is too much, and thirty ones are the end mark.
        for (ones, error) in [
            (1, Error::Padding),
            (2, Error::Padding),
            (4, Error::EndMark),
        ] {
            packed.resize(whole + ones, 0xff);
            assert_eq!(unpacked(&packed), Err(error), "{letters} and {ones}");
        }
        // What follows the mark changes nothing.
        packed.resize(whole + 40, 0);
        assert_eq!(unpacked(&packed), Err(Error::EndMark), "{letters}");
        // The unused bits must be ones.
        packed.truncate(whole);
        if letters % 8 != 0 {
            packed[whole - 1] &= 0xfe;
            assert_eq!(unpacked(&packed), Err(Error::Padding), "{letters}");
        }
    }
}

#[test]
fn only_the_start_of_the_end_mark_may_follow() {
    type Case = (&'static [u8], Result<&'static [u8], Error>);
    let cases: &[Case] = &[
        (&[], Ok(b"")),
        // "a" is 00011 and "0" is 00000.
        (&[0b0001_1111], Ok(b"a")),
        (&[0b0000_0111], Ok(b"0")),
        (&[0b0001_1110], Err(Error::Padding)),
        (&[0b0001_1000], Err(Error::Padding)),
        (&[0b0001_1111, 0xff], Err(Error::Padding)),
        (&[0xff], Err(Error::Padding)),
        (&[0xff, 0xff, 0xff], Err(Error::Padding)),
        // Thirty ones are the whole mark.
        (&[0xff, 0xff, 0xff, 0xfc], Err(Error::EndMark)),
        (&[0xff; 4], Err(Error::EndMark)),
        (&[0xff; 9], Err(Error::EndMark)),
        (&[0b0001_1111, 0xff, 0xff, 0xff, 0xff], Err(Error::EndMark)),
        // The start of the code of a rare byte.
        (&[0xff, 0xf0], Err(Error::Padding)),
    ];
    for &(packed, expected) in cases {
        let expected = expected.map(<[u8]>::to_vec);
        assert_eq!(unpacked(packed), expected, "{packed:x?}");
    }
}

#[test]
fn a_text_is_packed_when_that_is_shorter() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"", &[0]),
        // Eight bits would save nothing.
        (b"&", &[1, b'&']),
        (b"aa", &[2, b'a', b'a']),
        (b"302", &[0x82, 0x64, 0x02]),
        (b"\0\0", &[2, 0, 0]),
    ];
    for &(text, bytes) in cases {
        let mut written = Vec::new();
        text::write(&mut written, 0, 7, text);
        assert_eq!(written, bytes, "{text:?}");
        let mut input = &written[..];
        let read = text::read(&mut input, 7).unwrap();
        assert_eq!(input, []);
        let plain = if read.is_huffman {
            unpacked(read.bytes).unwrap()
        } else {
            read.bytes.to_vec()
        };
        assert_eq!(plain, text);
    }
}

/// QPACK has texts whose length starts at other bits. See RFC 9204, section 4.1.2.
#[test]
fn the_mark_is_above_the_length() {
    for prefix in 1..8 {
        let first = u8::MAX.checked_shl(prefix + 1).unwrap_or(0);
        let mut written = Vec::new();
        text::write(&mut written, first, prefix, b"www.example.com");
        assert_eq!(written[0] & first, first);
        let read = text::read(&mut &written[..], prefix).unwrap();
        assert!(read.is_huffman);
        assert_eq!(unpacked(read.bytes).unwrap(), b"www.example.com");
    }
}

#[test]
fn a_text_does_not_go_over_the_end() {
    for (bytes, expected) in [
        (&[][..], Error::Cut),
        (&[3, b'a', b'b'], Error::Cut),
        (&[0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f], Error::Cut),
        (&[0x7f; 20], Error::Cut),
        (&[0xff; 20], Error::Integer),
    ] {
        let mut input = bytes;
        assert_eq!(text::read(&mut input, 7), Err(expected), "{bytes:x?}");
        assert_eq!(input, bytes, "nothing is taken");
    }
    let mut input = &[1, b'a', b'b'][..];
    let text = Text {
        bytes: b"a",
        is_huffman: false,
    };
    assert_eq!(text::read(&mut input, 7), Ok(text));
    assert_eq!(input, b"b");
}

#[test]
fn both_limits_count() {
    let limits = Limits {
        bytes: 100,
        fields: 2,
    };
    let mut count = Count::default();
    count.add(b"name", b"value");
    count.add(b"", b"");
    assert_eq!((count.bytes, count.fields), (73, 2));
    assert_eq!(count.over(&limits), None);
    let mut many = count;
    many.fields += 1;
    assert_eq!(many.over(&limits), Some(Excess::Fields));
    count.add(b"", b"");
    assert_eq!(count.over(&limits), Some(Excess::Bytes));
}
