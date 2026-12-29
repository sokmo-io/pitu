//! One HTTP/1.1 connection.

use std::fmt::Write as _;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until};

use crate::client::{Client, HEADERS, HOST, Slots};

const END: &[u8] = b"\r\n\r\n";

/// The bytes in one chunk.
const CHUNK: usize = 16 * 1024;

/// A request, with a body if `upload` is not zero.
pub fn request(path: &str, upload: usize, announced: bool) -> Vec<u8> {
    let method = if upload > 0 { "POST" } else { "GET" };
    let mut request = format!("{method} {path} HTTP/1.1\r\nhost: {HOST}\r\n");
    for (name, value) in HEADERS {
        request.extend([name, ": ", value, "\r\n"]);
    }
    if upload > 0 && !announced {
        request.push_str("transfer-encoding: chunked\r\n\r\n");
        let mut left = upload;
        while left > 0 {
            let size = left.min(CHUNK);
            // Writing to a string cannot fail.
            let _ = write!(request, "{size:x}\r\n{}\r\n", "x".repeat(size));
            left -= size;
        }
        request.push_str("0\r\n\r\n");
        return request.into_bytes();
    }
    if upload > 0 {
        request.push_str("content-length: ");
        request.push_str(&upload.to_string());
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let mut request = request.into_bytes();
    request.resize(request.len() + upload, b'x');
    request
}

/// Send one request after the other until the server closes the connection.
///
/// An error is a request that got a wrong answer or a part of one.
pub async fn connection(
    client: &Client,
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    slots: &mut Slots,
) -> Result<(), String> {
    let request = request(&client.path, client.upload, client.announced);
    let mut buffer = vec![0; 64 * 1024];
    let retried = || client.seen.borrow_mut().retried += 1;
    let slot = &mut slots[0];
    loop {
        let mut since = slot.due;
        if client.interval.is_some() && since > Instant::now() {
            tokio::select! {
                () = sleep_until(since) => {}
                // The server closed an unused connection. That costs no request.
                _ = client.read(&mut stream, &mut buffer) => return Ok(()),
            }
            // A timer can fire late, which is not the fault of the server.
            since = Instant::now();
        }
        if client.send(&mut stream, &request).await.is_err() {
            retried();
            return Ok(());
        }
        slot.flushed(&mut client.seen.borrow_mut());
        let mut filled = 0;
        let head = loop {
            match client.read(&mut stream, &mut buffer[filled..]).await {
                Ok(0) | Err(_) if filled == 0 => {
                    retried();
                    return Ok(());
                }
                Ok(0) | Err(_) => return Err("cut off in the head".into()),
                Ok(read) => filled += read,
            }
            let end = buffer[..filled].windows(END.len());
            if let Some(end) = end.into_iter().position(|part| part == END) {
                break end + END.len();
            }
        };
        slot.due = client.next(slot.due);
        if !buffer.starts_with(b"HTTP/1.1 200 ") {
            let line = String::from_utf8_lossy(&buffer[..head]);
            return Err(line.lines().next().unwrap_or_default().to_owned());
        }
        let close = b"connection: close";
        let mut parts = buffer[..head].windows(close.len());
        let closes = parts.any(|part| part.eq_ignore_ascii_case(close));
        let mut left = client.size.checked_sub(filled - head).ok_or("too long")?;
        while left > 0 {
            match client.read(&mut stream, &mut buffer).await {
                Ok(0) | Err(_) => return Err("cut off in the body".into()),
                Ok(read) => left = left.checked_sub(read).ok_or("too long")?,
            }
        }
        let sent = std::mem::take(&mut slot.sent);
        client.seen.borrow_mut().complete(sent, since);
        if client.interval.is_none() {
            slot.due = Instant::now();
        }
        if closes {
            return Ok(());
        }
    }
}
