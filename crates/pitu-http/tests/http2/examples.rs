//! The examples of RFC 7541, appendix C, taken from its text by a script.

use pitu_http::http2::hpack::{Block, Decoder, Encoder, Indexing};

use crate::invariants::{Header, read_block};

struct Example {
    /// The section of the appendix.
    section: &'static str,
    headers: &'static [(&'static str, &'static str)],
    packed: &'static str,
    /// The size of the table afterwards.
    table: usize,
}

/// Each group goes over one connection.
const GROUPS: &[&[Example]] = &[
    &[Example {
        section: "C.2.1",
        headers: &[("custom-key", "custom-header")],
        packed: "400a637573746f6d2d6b65790d637573746f6d2d686561646572",
        table: 55,
    }],
    &[Example {
        section: "C.2.2",
        headers: &[(":path", "/sample/path")],
        packed: "040c2f73616d706c652f70617468",
        table: 0,
    }],
    &[Example {
        section: "C.2.3",
        headers: &[("password", "secret")],
        packed: "100870617373776f726406736563726574",
        table: 0,
    }],
    &[Example {
        section: "C.2.4",
        headers: &[(":method", "GET")],
        packed: "82",
        table: 0,
    }],
    &[
        Example {
            section: "C.3.1",
            headers: &[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
            ],
            packed: "828684410f7777772e6578616d706c652e636f6d",
            table: 57,
        },
        Example {
            section: "C.3.2",
            headers: &[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
                ("cache-control", "no-cache"),
            ],
            packed: "828684be58086e6f2d6361636865",
            table: 110,
        },
        Example {
            section: "C.3.3",
            headers: &[
                (":method", "GET"),
                (":scheme", "https"),
                (":path", "/index.html"),
                (":authority", "www.example.com"),
                ("custom-key", "custom-value"),
            ],
            packed: "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
            table: 164,
        },
    ],
    &[
        Example {
            section: "C.4.1",
            headers: &[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
            ],
            packed: "828684418cf1e3c2e5f23a6ba0ab90f4ff",
            table: 57,
        },
        Example {
            section: "C.4.2",
            headers: &[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
                ("cache-control", "no-cache"),
            ],
            packed: "828684be5886a8eb10649cbf",
            table: 110,
        },
        Example {
            section: "C.4.3",
            headers: &[
                (":method", "GET"),
                (":scheme", "https"),
                (":path", "/index.html"),
                (":authority", "www.example.com"),
                ("custom-key", "custom-value"),
            ],
            packed: "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
            table: 164,
        },
    ],
    &[
        Example {
            section: "C.5.1",
            headers: &[
                (":status", "302"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ],
            packed: "4803333032580770726976617465611d4d6f6e2c203231204f63742032303133\
                2032303a31333a323120474d546e1768747470733a2f2f7777772e6578616d70\
                6c652e636f6d",
            table: 222,
        },
        Example {
            section: "C.5.2",
            headers: &[
                (":status", "307"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ],
            packed: "4803333037c1c0bf",
            table: 222,
        },
        Example {
            section: "C.5.3",
            headers: &[
                (":status", "200"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                ("location", "https://www.example.com"),
                ("content-encoding", "gzip"),
                (
                    "set-cookie",
                    "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                ),
            ],
            packed: "88c1611d4d6f6e2c203231204f637420323031332032303a31333a323220474d\
                54c05a04677a69707738666f6f3d4153444a4b48514b425a584f5157454f5049\
                5541585157454f49553b206d61782d6167653d333630303b2076657273696f6e\
                3d31",
            table: 215,
        },
    ],
    &[
        Example {
            section: "C.6.1",
            headers: &[
                (":status", "302"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ],
            packed: "488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a6\
                2d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3",
            table: 222,
        },
        Example {
            section: "C.6.2",
            headers: &[
                (":status", "307"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ],
            packed: "4883640effc1c0bf",
            table: 222,
        },
        Example {
            section: "C.6.3",
            headers: &[
                (":status", "200"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                ("location", "https://www.example.com"),
                ("content-encoding", "gzip"),
                (
                    "set-cookie",
                    "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                ),
            ],
            packed: "88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab\
                77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f\
                9587316065c003ed4ee5b1063d5007",
            table: 215,
        },
    ],
];

fn bytes(hex: &str) -> Vec<u8> {
    let digits: Vec<_> = hex.chars().filter_map(|digit| digit.to_digit(16)).collect();
    let byte = |pair: &[u32]| u8::try_from(pair[0] << 4 | pair[1]).unwrap();
    digits.chunks(2).map(byte).collect()
}

/// The answers of C.5 and C.6 use a table of 256 bytes.
fn has_small_table(group: &[Example]) -> bool {
    group[0].section.starts_with("C.5") || group[0].section.starts_with("C.6")
}

#[test]
fn every_example_is_read() {
    for group in GROUPS {
        let mut decoder = Decoder::default();
        if has_small_table(group) {
            assert_eq!(read_block(&mut decoder, &[0x3f, 0xe1, 0x01]), Ok(vec![]));
        }
        for example in *group {
            let headers = read_block(&mut decoder, &bytes(example.packed));
            let is_secret = example.section == "C.2.3";
            let expected = example.headers.iter();
            let expected = expected.map(|(name, value)| Header::new(name, value, is_secret));
            assert_eq!(headers, Ok(expected.collect()), "{}", example.section);
            assert_eq!(decoder.table_size(), example.table, "{}", example.section);
        }
    }
}

#[test]
fn every_example_is_written() {
    for group in GROUPS {
        // These have no Huffman code, which this encoder uses when it is shorter.
        if group[0].section.starts_with("C.3") || group[0].section.starts_with("C.5") {
            continue;
        }
        let mut encoder = Encoder::default();
        if has_small_table(group) {
            encoder.set_limit(256);
            let mut update = Vec::new();
            encoder.block(&mut update);
            assert_eq!(update, [0x3f, 0xe1, 0x01]);
        }
        for example in *group {
            let indexing = match example.section {
                "C.2.2" => Indexing::Without,
                "C.2.3" => Indexing::Never,
                _ => Indexing::Add,
            };
            let mut packed = Vec::new();
            let mut block: Block<'_> = encoder.block(&mut packed);
            for (name, value) in example.headers {
                block.field(name.as_bytes(), value.as_bytes(), indexing);
            }
            assert_eq!(encoder.table_size(), example.table, "{}", example.section);
            if example.section == "C.6.2" {
                // "307" has three bytes in both ways, and this encoder takes the plain one.
                assert_eq!(packed, b"\x48\x03307\xc1\xc0\xbf");
            } else if example.section.starts_with("C.2") {
                // The same without the Huffman code.
                let headers = read_block(&mut Decoder::default(), &packed).unwrap();
                assert_eq!(headers.len(), 1, "{}", example.section);
                assert!(packed.len() <= bytes(example.packed).len());
            } else {
                assert_eq!(packed, bytes(example.packed), "{}", example.section);
            }
        }
    }
}
