//! Packed headers, and the examples of RFC 9204, appendix B.

use http::StatusCode;
use pitu_http::fields::Limits;
use pitu_http::http3::qpack::{self, DecoderStream, EncoderStream, Section};
use pitu_http::http3::{Code, Error};

const LIMITS: Limits = Limits {
    bytes: 32 * 1024,
    fields: 100,
};
const FAILED: Error = Error::Connection(Code::DecompressionFailed);

fn read_within(section: &[u8], limits: Limits) -> Result<Vec<(String, String, bool)>, Error> {
    let mut fields = Vec::new();
    qpack::read(section, &limits, &mut Vec::new(), |field| {
        let [name, value] =
            [field.name, field.value].map(|text| String::from_utf8(text.to_vec()).unwrap());
        fields.push((name, value, field.is_never_indexed));
    })?;
    Ok(fields)
}

fn read(section: &[u8]) -> Result<Vec<(String, String, bool)>, Error> {
    read_within(section, LIMITS)
}

fn field(name: &str, value: &str) -> (String, String, bool) {
    (name.to_owned(), value.to_owned(), false)
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|byte| *byte != b' ').collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// B.1. The only example without the dynamic table.
#[test]
fn a_name_from_the_static_table() {
    let section = hex("0000 510b 2f69 6e64 6578 2e68 746d 6c");
    assert_eq!(read(&section), Ok(vec![field(":path", "/index.html")]));
}

/// B.2 to B.5. Pitu announces no table, so a visitor that sends these breaks the
/// standard, and the connection ends with the error that the standard names.
#[test]
fn the_examples_with_a_table_are_refused() {
    let refused = Err(Code::EncoderStreamError);
    for instructions in [
        "3fbd01 c00f 7777 772e 6578 616d 706c 652e 636f 6d c10c 2f73 616d 706c 652f 7061 7468",
        "4a63 7573 746f 6d2d 6b65 790c 6375 7374 6f6d 2d76 616c 7565",
        "02",
        "810d 6375 7374 6f6d 2d76 616c 7565 32",
    ] {
        assert_eq!(EncoderStream.read(&hex(instructions)), refused);
    }
    for section in ["0381 10 11", "0500 80 c1 81"] {
        assert_eq!(read(&hex(section)), Err(FAILED));
    }
    // Section Acknowledgment, stream 4. Insert Count Increment, 1.
    for report in ["84", "01"] {
        let end = DecoderStream::default().read(&hex(report));
        assert_eq!(end, Err(Code::DecoderStreamError));
    }
    // Stream Cancellation, stream 8.
    assert_eq!(DecoderStream::default().read(&hex("48")), Ok(()));
}

#[test]
fn every_way_to_write_a_header() {
    let section = hex(concat!(
        "0000",
        // Two whole entries, and a name with a value of its own.
        "d1 c1 5f1d 01 78",
        // The same with a secret.
        "75 03 613d 62",
        // Names that no table has, the second with a secret.
        "23 782d 61 00",
        "33 782d 62 01 31",
    ));
    let fields = read(&section).unwrap();
    let secret = |name: &str, value: &str| (name.to_owned(), value.to_owned(), true);
    assert_eq!(
        fields,
        [
            field(":method", "GET"),
            field(":path", "/"),
            field("content-type", "x"),
            secret("cookie", "a=b"),
            field("x-a", ""),
            secret("x-b", "1"),
        ]
    );
}

#[test]
fn what_cannot_be_read() {
    for section in [
        // Nothing, or half of the start.
        "",
        "00",
        // A number that has no end, and one that is too large.
        "00 7f",
        "0000 ff",
        "0000 ff ffff ffff ffff ffff ffff 01",
        // An entry that is needed, and a base below zero.
        "0100",
        "0080",
        // Entries behind the static table: 99 as a header, then as a name.
        "0000 ff24",
        "0000 5f54 00",
        // The dynamic table: an entry, one after the base, and both as a name.
        "0000 80",
        "0000 10",
        "0000 40 00",
        "0000 00 00",
        // A text that is cut off, without a value, and with bad Huffman bits.
        "0000 51 05 2f",
        "0000 23 782d 61",
        "0000 51",
        "0000 51 81 00",
        "0000 51 84 ffff ffff",
    ] {
        assert_eq!(read(&hex(section)), Err(FAILED), "{section}");
    }
    // The base has no meaning, so it can be any number.
    assert_eq!(read(&hex("0005 d1")), Ok(vec![field(":method", "GET")]));
}

#[test]
fn few_bytes_cannot_become_many() {
    // The longest entry of the static table in two bytes.
    let mut section = vec![0, 0];
    for _ in 0..1_000 {
        section.extend_from_slice(&[0xff, 85 - 63]);
    }
    assert_eq!(read(&section), Err(Error::HeadersTooLarge));

    let mut taken = 0;
    let end = qpack::read(&section, &LIMITS, &mut Vec::new(), |_| taken += 1);
    assert_eq!((end, taken), (Err(Error::HeadersTooLarge), 100));
    let limits = Limits {
        bytes: 1_000,
        ..LIMITS
    };
    let mut taken = 0;
    let end = qpack::read(&section, &limits, &mut Vec::new(), |_| taken += 1);
    // Each has 23 + 53 + 32 bytes.
    assert_eq!((end, taken), (Err(Error::HeadersTooLarge), 9));
}

#[test]
fn a_header_at_the_limit() {
    let section = hex("0000 510b 2f69 6e64 6578 2e68 746d 6c");
    let limits = |bytes, fields| Limits { bytes, fields };
    assert!(read_within(&section, limits(5 + 11 + 32, 1)).is_ok());
    assert!(read_within(&section, limits(5 + 11 + 31, 1)).is_err());
    assert!(read_within(&section, limits(1_000, 0)).is_err());
}

#[test]
fn how_an_answer_is_packed() {
    let mut packed = vec![7];
    let mut section = Section::new(&mut packed);
    section.status(StatusCode::OK);
    section.status(StatusCode::IM_A_TEAPOT);
    section.field(b"content-encoding", b"br", false);
    section.field(b"content-length", b"1234", false);
    section.field(b"set-cookie", b"!", true);
    section.field(b"x-a", b"\0", false);
    section.field(b"x-frame-options", b"deny", true);
    let expected = concat!(
        "07 0000 d9",
        "5f36 03 3431 38",
        "ea",
        "54 83 0899 6b",
        "7e 01 21",
        "23 782d 61 01 00",
        // A whole entry, but a secret must not look like one.
        "7f52 83 90b5 7a",
    );
    assert_eq!(packed, hex(expected));
}

#[test]
fn streams_without_a_table() {
    // The size becomes zero, which it is already.
    assert_eq!(EncoderStream.read(&[0x20, 0x20]), Ok(()));
    assert_eq!(
        EncoderStream.read(&[0x20, 0x21]),
        Err(Code::EncoderStreamError)
    );

    // 0x7e is a whole number, and what follows is another report.
    let end = DecoderStream::default().read(&[0x7e, 0x01]);
    assert_eq!(end, Err(Code::DecoderStreamError));

    // A stream number can be cut anywhere.
    let mut stream = DecoderStream::default();
    for part in [&[0x40, 0x7f][..], &[0x80], &[0x01, 0x41]] {
        assert_eq!(stream.read(part), Ok(()));
    }
    assert_eq!(stream.read(&[0x00]), Err(Code::DecoderStreamError));
    let mut stream = DecoderStream::default();
    let endless = [&[0x7f][..], &[0x80; 10]].concat();
    assert_eq!(stream.read(&endless[..10]), Ok(()));
    assert_eq!(stream.read(&endless[10..]), Err(Code::DecoderStreamError));
}

/// Without a table every request of a page has the size of the first one. This is why
/// that can wait: it fits into one datagram.
#[test]
fn a_request_of_a_browser_fits_into_one_datagram() {
    // The same request as in `benches/http2.rs`.
    let agent = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/142.0.0.0 Safari/537.36";
    let cookie = "eyJpdiI6Ik".repeat(20);
    let headers = [
        (":method", "GET"),
        (":authority", "example.com"),
        (":scheme", "https"),
        (":path", "/orders?page=2"),
        ("upgrade-insecure-requests", "1"),
        ("user-agent", agent),
        (
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        ),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-dest", "document"),
        ("referer", "https://example.com/orders"),
        ("accept-encoding", "gzip, deflate, br, zstd"),
        ("accept-language", "en-GB,en;q=0.9,ms;q=0.8"),
        ("cookie", &format!("XSRF-TOKEN={cookie}")),
        ("cookie", &format!("shop_session={cookie}")),
        ("priority", "u=0, i"),
    ];
    let mut packed = Vec::new();
    let mut section = Section::new(&mut packed);
    for (name, value) in headers {
        section.field(name.as_bytes(), value.as_bytes(), false);
    }
    let plain: usize = headers
        .iter()
        .map(|(name, value)| name.len() + value.len())
        .sum();
    assert_eq!((plain, packed.len()), (896, 637));
    assert_eq!(read(&packed).unwrap().len(), headers.len());
}
