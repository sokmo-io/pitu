//! One HTTP/1.1 connection.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, sleep_until};

use crate::client::{Client, HEADERS, HOST, Slots};

const END: &[u8] = b"\r\n\r\n";

/// A request, with a body if `upload` is not zero.
pub fn request(path: &str, upload: usize) -> Vec<u8> {
    let method = if upload > 0 { "POST" } else { "GET" };
    let mut request = format!("{method} {path} HTTP/1.1\r\nhost: {HOST}\r\n");
    for (name, value) in HEADERS {
        request.extend([name, ": ", value, "\r\n"]);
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
    let request = request(&client.path, client.upload);
    let mut buffer = vec![0; 64 * 1024];
    let retried = || client.seen.borrow_mut().retried += 1;
    loop {
        let mut since = slots[0];
        if client.interval.is_some() && since > Instant::now() {
            tokio::select! {
                () = sleep_until(since) => {}
                // The server closed an unused connection. That costs no request.
                _ = stream.read(&mut buffer) => return Ok(()),
            }
            // A timer can fire late, which is not the fault of the server.
            since = Instant::now();
        }
        if stream.write_all(&request).await.is_err() || stream.flush().await.is_err() {
            retried();
            return Ok(());
        }
        let mut filled = 0;
        let head = loop {
            match stream.read(&mut buffer[filled..]).await {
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
        slots[0] = client.next(slots[0]);
        if !buffer.starts_with(b"HTTP/1.1 200 ") {
            let line = String::from_utf8_lossy(&buffer[..head]);
            return Err(line.lines().next().unwrap_or_default().to_owned());
        }
        let close = b"connection: close";
        let mut parts = buffer[..head].windows(close.len());
        let closes = parts.any(|part| part.eq_ignore_ascii_case(close));
        let mut left = client.size.checked_sub(filled - head).ok_or("too long")?;
        while left > 0 {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => return Err("cut off in the body".into()),
                Ok(read) => left = left.checked_sub(read).ok_or("too long")?,
            }
        }
        client.seen.borrow_mut().complete(since);
        if client.interval.is_none() {
            slots[0] = Instant::now();
        }
        if closes {
            return Ok(());
        }
    }
}
