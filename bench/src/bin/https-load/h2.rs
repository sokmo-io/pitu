//! One HTTP/2 connection. It knows as little of the protocol as the servers here need.

use std::mem;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, sleep_until};

use crate::client::{Client, HEADERS, HOST, Slots};

const DATA: u8 = 0;
const HEAD: u8 = 1;
const RESET: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW: u8 = 8;
/// The last frame of a stream, or the answer to settings and a ping.
const LAST: u8 = 1;
const END_HEADERS: u8 = 4;
const FRAME: usize = 9;

/// The windows of a browser, for a connection and for a stream.
const CONNECTION: u32 = 15 * 1024 * 1024;
const STREAM: u32 = 6 * 1024 * 1024;
/// How late a timer may be before the server is to blame.
const TIMER: Duration = Duration::from_millis(2);

fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    out.extend(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend([kind, flags]);
    out.extend(stream.to_be_bytes());
    out.extend(payload);
}

/// Text in HPACK without compression.
fn text(out: &mut Vec<u8>, text: &str) {
    const MOST: usize = 127;
    out.push(text.len().min(MOST) as u8);
    if let Some(mut rest) = text.len().checked_sub(MOST) {
        while rest >= 128 {
            out.push((rest % 128) as u8 | 128);
            rest /= 128;
        }
        out.push(rest as u8);
    }
    out.extend(text.as_bytes());
}

/// The head of the first request and of all others. The first one puts its
/// headers in the table of the connection, and the others refer to them.
fn heads(path: &str) -> [Vec<u8>; 2] {
    // GET and https.
    let mut first = vec![0x82, 0x87];
    let mut later = first.clone();
    let headers = [(":path", path), (":authority", HOST)];
    let headers = headers.into_iter().chain(HEADERS);
    // The newest entry has number 62.
    let newest_last = (0..headers.clone().count()).rev();
    for ((name, value), place) in headers.zip(newest_last) {
        first.push(0x40);
        text(&mut first, name);
        text(&mut first, value);
        later.push(0x80 | (62 + place) as u8);
    }
    [first, later]
}

fn preface() -> Vec<u8> {
    let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    let mut settings = vec![0, 2, 0, 0, 0, 0, 0, 4];
    settings.extend(STREAM.to_be_bytes());
    frame(&mut out, SETTINGS, 0, 0, &settings);
    frame(&mut out, WINDOW, 0, 0, &(CONNECTION - 65_535).to_be_bytes());
    out
}

/// The start of a connection with one request.
pub fn request(path: &str) -> Vec<u8> {
    let mut out = preface();
    let [first, _] = heads(path);
    frame(&mut out, HEAD, LAST | END_HEADERS, 1, &first);
    out
}

/// A request without its complete answer.
struct Open {
    stream: u32,
    since: Instant,
    due: Instant,
    left: usize,
}

struct Connection<'a> {
    client: &'a Client,
    slots: &'a mut Slots,
    heads: [Vec<u8>; 2],
    next: u32,
    open: Vec<Open>,
    out: Vec<u8>,
    /// Bytes of a body that are still to come in the current frame.
    skip: usize,
    /// The stream that ends with the current frame.
    ends: Option<u32>,
    /// Bytes that the server may not send again yet.
    consumed: u32,
    /// The server takes no more requests.
    leaving: bool,
}

/// Keep the requests of a connection going until the server closes it.
///
/// An error is an answer that breaks the rules.
pub async fn connection(
    client: &Client,
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    slots: &mut Slots,
) -> Result<(), String> {
    let mut connection = Connection {
        client,
        slots,
        heads: heads(&client.path),
        next: 1,
        open: Vec::new(),
        out: preface(),
        skip: 0,
        ends: None,
        consumed: 0,
        leaving: false,
    };
    let mut buffer = vec![0; 64 * 1024];
    let mut filled = 0;
    let end = loop {
        connection.ask();
        if !connection.out.is_empty() {
            let sent = stream.write_all(&connection.out).await;
            if sent.is_err() || stream.flush().await.is_err() {
                break Ok(());
            }
            connection.out.clear();
        }
        if connection.leaving && connection.open.is_empty() {
            break Ok(());
        }
        let timer = connection.timer();
        let read = tokio::select! {
            read = stream.read(&mut buffer[filled..]) => read,
            () = async { sleep_until(timer.unwrap_or_else(Instant::now)).await }, if timer.is_some() => continue,
        };
        match read {
            Ok(0) | Err(_) => break Ok(()),
            Ok(read) => filled += read,
        }
        match connection.read(&buffer[..filled]) {
            Ok(used) => {
                buffer.copy_within(used..filled, 0);
                filled -= used;
            }
            Err(reason) => break Err(reason),
        }
    };
    connection.close();
    end
}

impl Connection<'_> {
    /// Write the requests that are due, and allow the server to go on sending.
    fn ask(&mut self) {
        let now = Instant::now();
        let paced = self.client.interval.is_some();
        while !self.leaving && self.open.len() < self.client.slots as usize {
            let Some(due) = self.slots.front().copied() else {
                break;
            };
            if paced && due > now {
                break;
            }
            self.slots.pop_front();
            let head = &self.heads[usize::from(self.next > 1)];
            frame(&mut self.out, HEAD, LAST | END_HEADERS, self.next, head);
            let late = paced && now - due >= TIMER;
            self.open.push(Open {
                stream: self.next,
                since: if late { due } else { now },
                due,
                left: self.client.size,
            });
            self.next += 2;
        }
        if self.consumed > CONNECTION / 4 {
            let consumed = mem::take(&mut self.consumed).to_be_bytes();
            frame(&mut self.out, WINDOW, 0, 0, &consumed);
        }
    }

    /// When the next request is due, if this connection waits for that.
    fn timer(&self) -> Option<Instant> {
        self.client.interval?;
        let room = !self.leaving && self.open.len() < self.client.slots as usize;
        self.slots.front().copied().filter(|_| room)
    }

    fn find(&self, stream: u32) -> Option<usize> {
        self.open.iter().position(|open| open.stream == stream)
    }

    /// Take the complete frames in `bytes`, and return how many bytes that was.
    fn read(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let mut used = 0;
        loop {
            let part = self.skip.min(bytes.len() - used);
            used += part;
            self.skip -= part;
            if self.skip > 0 {
                return Ok(used);
            }
            if let Some(index) = self.ends.take().and_then(|stream| self.find(stream)) {
                let open = self.open.swap_remove(index);
                if open.left > 0 {
                    return Err(format!("{} bytes are missing", open.left));
                }
                self.client.seen.borrow_mut().complete(open.since);
                self.slots.push_back(self.client.next(open.due));
            }
            let Some((&head, rest)) = bytes[used..].split_first_chunk::<FRAME>() else {
                return Ok(used);
            };
            let [high, middle, low, kind, flags, stream @ ..] = head;
            let size = u32::from_be_bytes([0, high, middle, low]) as usize;
            let stream = u32::from_be_bytes(stream);
            if kind == DATA {
                let index = self.find(stream).ok_or("a body for nobody")?;
                let left = &mut self.open[index].left;
                *left = left.checked_sub(size).ok_or("too long")?;
                self.consumed += size as u32;
                self.skip = size;
                self.ends = (flags & LAST > 0).then_some(stream);
                used += FRAME;
                continue;
            }
            let Some(payload) = rest.get(..size) else {
                return Ok(used);
            };
            used += FRAME + size;
            self.control(kind, flags & LAST > 0, stream, payload)?;
        }
    }

    fn control(&mut self, kind: u8, last: bool, stream: u32, body: &[u8]) -> Result<(), String> {
        match kind {
            HEAD => {
                // The number of ":status 200", after changes to the table.
                let status = body.iter().find(|&&byte| byte & 0xe0 != 0x20);
                if status != Some(&0x88) {
                    return Err(format!("the head starts with {status:?}"));
                }
            }
            RESET => {
                if let Some(index) = self.find(stream) {
                    let open = self.open.swap_remove(index);
                    self.slots.push_back(self.client.next(open.due));
                    let reason = format!("reset {:?}", body.last());
                    self.client.seen.borrow_mut().fail(&reason);
                }
            }
            SETTINGS if !last => frame(&mut self.out, SETTINGS, LAST, 0, &[]),
            PING if !last => frame(&mut self.out, PING, LAST, 0, body),
            GOAWAY => {
                self.leaving = true;
                let newest = body.first_chunk().copied().map(u32::from_be_bytes);
                let newest = newest.ok_or("a short goodbye")?;
                // The server promises that it did not see the others.
                let unseen = |open: &Open| open.stream > newest;
                for open in self.open.iter().filter(|open| unseen(open)) {
                    self.slots.push_front(open.due);
                    self.client.seen.borrow_mut().retried += 1;
                }
                self.open.retain(|open| !unseen(open));
            }
            _ => {}
        }
        Ok(())
    }

    /// Requests that are still open now were lost.
    fn close(&mut self) {
        let mut seen = self.client.seen.borrow_mut();
        for open in self.open.drain(..) {
            self.slots.push_back(self.client.next(open.due));
            let nothing = open.left == self.client.size;
            seen.fail(if nothing {
                "cut off before the body"
            } else {
                "cut off in the body"
            });
        }
    }
}
