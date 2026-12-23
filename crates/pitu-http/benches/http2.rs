//! How long header compression and frames take, and the memory of a table.
//!
//! `cargo bench -p pitu-http --bench http2`. It only shows the direction: one thread,
//! warm caches and no socket. h2 keeps its own HPACK private, so there is no other
//! implementation beside it.

use std::hint::black_box;
use std::time::{Duration, Instant};

use http::StatusCode;
use pitu_http::fields::{Limits, huffman};
use pitu_http::http2::frame::{Frame, Reader, flag, kind, write};
use pitu_http::http2::frame::{Head, MOST_PAYLOAD};
use pitu_http::http2::hpack::{Decoder, Encoder, Indexing};

type Headers = Vec<(&'static str, String)>;

const LIMITS: Limits = Limits {
    bytes: 32 * 1024,
    fields: 300,
};

/// What a browser sends for a page.
fn request() -> Headers {
    let agent = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
        Chrome/142.0.0.0 Safari/537.36";
    let cookie = "eyJpdiI6Ik".repeat(20);
    [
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
    ]
    .map(|(name, value)| (name, value.to_owned()))
    .into()
}

/// What the load generator of the published runs gets for 1 KB.
fn small_answer() -> Headers {
    [
        ("content-type", "text/plain"),
        ("content-length", "1024"),
        ("date", "Wed, 23 Dec 2026 05:36:10 GMT"),
    ]
    .map(|(name, value)| (name, value.to_owned()))
    .into()
}

/// The middle and the fastest of many short runs, for one call.
fn time<T>(mut call: impl FnMut() -> T) -> (Duration, Duration) {
    const CALLS: u32 = 2_000;
    let mut runs: Vec<_> = (0..201)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..CALLS {
                black_box(call());
            }
            start.elapsed() / CALLS
        })
        .collect();
    runs.sort_unstable();
    (runs[runs.len() / 2], runs[0])
}

fn report<T>(name: &str, bytes: usize, call: impl FnMut() -> T) {
    let (middle, fastest) = time(call);
    println!("{name:36} {bytes:6} bytes  {middle:?} ({fastest:?})");
}

fn pack(encoder: &mut Encoder, headers: &Headers, output: &mut Vec<u8>) {
    let mut block = encoder.block(output);
    for (name, value) in headers {
        let (name, value) = (name.as_bytes(), value.as_bytes());
        // A browser keeps its cookies in the table.
        block.field(name, value, Indexing::Add);
    }
}

fn read(decoder: &mut Decoder, block: &[u8], unpacked: &mut Vec<u8>) -> usize {
    let mut bytes = 0;
    let count = decoder.read(block, &LIMITS, unpacked, |field| {
        bytes += black_box(field).value.len();
    });
    assert!(count.unwrap().over(&LIMITS).is_none());
    bytes
}

fn main() {
    let headers = request();
    let mut unpacked = Vec::new();

    let (mut first, mut later) = (Vec::new(), Vec::new());
    let mut encoder = Encoder::default();
    pack(&mut encoder, &headers, &mut first);
    pack(&mut encoder, &headers, &mut later);
    report("the first request of a connection", first.len(), || {
        read(&mut Decoder::default(), &first, &mut unpacked)
    });
    let mut decoder = Decoder::default();
    read(&mut decoder, &first, &mut unpacked);
    println!(
        "  its table: {} bytes, {} on the heap",
        decoder.table_size(),
        decoder.memory()
    );
    report("the same request again", later.len(), || {
        read(&mut decoder, &later, &mut unpacked)
    });

    let answer = small_answer();
    let mut encoder = Encoder::default();
    let mut output = Vec::new();
    let mut write_answer = |output: &mut Vec<u8>| {
        output.clear();
        write::headers(output, 1, false, MOST_PAYLOAD, |output| {
            let mut block = encoder.block(output);
            block.status(StatusCode::OK);
            for (name, value) in &answer {
                let (name, value) = (name.as_bytes(), value.as_bytes());
                block.field(name, value, Indexing::of(name, value, false));
            }
        });
        write::data(output, 1, 1024, true);
    };
    write_answer(&mut output);
    write_answer(&mut output);
    report("the frames of a small answer", output.len(), || {
        write_answer(&mut output);
    });
    println!(
        "  its table: {} bytes, {} on the heap",
        encoder.table_size(),
        encoder.memory()
    );

    let value = &headers[5].1;
    let mut packed = Vec::new();
    huffman::write(&mut packed, value.as_bytes());
    report("unpack a user-agent", packed.len(), || {
        unpacked.clear();
        huffman::read(&packed, &mut unpacked).unwrap();
        unpacked.len()
    });
    report("pack a user-agent", value.len(), || {
        packed.clear();
        huffman::write(&mut packed, value.as_bytes());
        packed.len()
    });

    // One request of the load generator, and what comes with it.
    let mut frames = Vec::new();
    write::settings(&mut frames, &[]);
    let start = frames.len();
    write::window_update(&mut frames, 0, 1033);
    let length = u32::try_from(later.len()).unwrap();
    let flags = flag::END_HEADERS | flag::END_STREAM;
    let head = Head {
        length,
        kind: kind::HEADERS,
        flags,
        stream: 1,
    };
    frames.extend_from_slice(&head.to_bytes());
    frames.extend_from_slice(&later);
    let mut reader = Reader::new(64 * 1024);
    let mut settings = &frames[..start];
    reader.next(&mut settings).unwrap();
    report(
        "read WINDOW_UPDATE and HEADERS",
        frames.len() - start,
        || {
            let mut input = black_box(&frames[start..]);
            let mut seen = 0;
            while let Some(frame) = reader.next(&mut input).unwrap() {
                seen += usize::from(matches!(black_box(frame), Frame::Headers { .. }));
            }
            seen
        },
    );

    println!(
        "a connection keeps {} bytes for Reader, {} for Decoder and {} for Encoder",
        size_of::<Reader>(),
        size_of::<Decoder>(),
        size_of::<Encoder>()
    );
}
