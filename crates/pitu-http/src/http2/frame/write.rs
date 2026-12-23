//! Writes the frames that a server sends, at the end of a buffer that takes the
//! frames of all streams.
//!
//! `PRIORITY`, `PUSH_PROMISE` and `PRIORITY_UPDATE` are missing, because a server does
//! not send them, or not to a visitor of Pitu. [`Head`] can write them for a test.

use super::{Code, HEAD_BYTES, Head, MOST_31_BITS, Setting, flag, kind};

/// Write the head of a `DATA` frame. `length` bytes of the body have to follow.
pub fn data(output: &mut Vec<u8>, stream: u32, length: u32, ends_stream: bool) {
    let flags = if ends_stream { flag::END_STREAM } else { 0 };
    let head = Head {
        length,
        kind: kind::DATA,
        flags,
        stream,
    };
    output.extend_from_slice(&head.to_bytes());
}

/// Write `HEADERS`, and `CONTINUATION` when the block has more than `most_payload`
/// bytes. `block` writes it to the end of the buffer, so nothing is copied unless it
/// is that large.
///
/// # Panics
///
/// When `most_payload` is 0.
pub fn headers(
    output: &mut Vec<u8>,
    stream: u32,
    ends_stream: bool,
    most_payload: u32,
    block: impl FnOnce(&mut Vec<u8>),
) {
    let start = output.len();
    output.extend_from_slice(&[0; HEAD_BYTES]);
    let block_start = output.len();
    block(output);
    let length = output.len() - block_start;
    let most = most_payload as usize;
    let first = length.min(most);
    let rest = if length > most {
        output.split_off(block_start + most)
    } else {
        Vec::new()
    };
    let mut flags = if ends_stream { flag::END_STREAM } else { 0 };
    if rest.is_empty() {
        flags |= flag::END_HEADERS;
    }
    let head = Head {
        length: size(first),
        kind: kind::HEADERS,
        flags,
        stream,
    };
    output[start..block_start].copy_from_slice(&head.to_bytes());
    let mut parts = rest.chunks(most).peekable();
    while let Some(part) = parts.next() {
        let flags = if parts.peek().is_none() {
            flag::END_HEADERS
        } else {
            0
        };
        frame(output, kind::CONTINUATION, flags, stream, part);
    }
}

/// Write `RST_STREAM`.
pub fn reset(output: &mut Vec<u8>, stream: u32, code: Code) {
    frame(
        output,
        kind::RST_STREAM,
        0,
        stream,
        &(code as u32).to_be_bytes(),
    );
}

/// Write `SETTINGS`.
pub fn settings(output: &mut Vec<u8>, settings: &[Setting]) {
    let head = Head {
        length: size(settings.len() * 6),
        kind: kind::SETTINGS,
        flags: 0,
        stream: 0,
    };
    output.extend_from_slice(&head.to_bytes());
    for setting in settings {
        output.extend_from_slice(&setting.to_bytes());
    }
}

/// Tell that the settings of the other side are in effect.
pub fn settings_ack(output: &mut Vec<u8>) {
    frame(output, kind::SETTINGS, flag::ACK, 0, &[]);
}

/// Write `PING`, which asks for an answer.
pub fn ping(output: &mut Vec<u8>, bytes: [u8; 8]) {
    frame(output, kind::PING, 0, 0, &bytes);
}

/// Answer a `PING` with its own bytes.
pub fn ping_ack(output: &mut Vec<u8>, bytes: [u8; 8]) {
    frame(output, kind::PING, flag::ACK, 0, &bytes);
}

/// Write `GOAWAY`. Every stream up to `last` still gets its answer.
pub fn goaway(output: &mut Vec<u8>, last: u32, code: Code) {
    let mut payload = [0; 8];
    payload[..4].copy_from_slice(&(last & MOST_31_BITS).to_be_bytes());
    payload[4..].copy_from_slice(&(code as u32).to_be_bytes());
    frame(output, kind::GOAWAY, 0, 0, &payload);
}

/// Write `WINDOW_UPDATE` for a stream, or for the connection when that is 0.
pub fn window_update(output: &mut Vec<u8>, stream: u32, increment: u32) {
    debug_assert!((1..=MOST_31_BITS).contains(&increment), "{increment}");
    frame(
        output,
        kind::WINDOW_UPDATE,
        0,
        stream,
        &increment.to_be_bytes(),
    );
}

fn frame(output: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    let head = Head {
        length: size(payload.len()),
        kind,
        flags,
        stream,
    };
    output.extend_from_slice(&head.to_bytes());
    output.extend_from_slice(payload);
}

fn size(length: usize) -> u32 {
    u32::try_from(length).expect("a frame is smaller than 16 MiB")
}
