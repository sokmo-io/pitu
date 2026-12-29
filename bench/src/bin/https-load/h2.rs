//! One HTTP/2 connection. It knows as little of the protocol as the servers here need.

use std::mem;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until};

use crate::client::{Client, HEADERS, HOST, Slot, Slots, plan};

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
/// The windows of a server that did not say anything yet.
const WINDOWS: i64 = 65_535;
/// The largest frame that every server takes.
const PART: usize = 16 * 1024;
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
fn heads(path: &str, upload: usize, announced: bool) -> [Vec<u8>; 2] {
    // GET or POST, and https.
    let mut first = vec![if upload > 0 { 0x83 } else { 0x82 }, 0x87];
    let mut later = first.clone();
    let headers = [(":path", path), (":authority", HOST)];
    let length = upload.to_string();
    let length = (upload > 0 && announced).then_some(("content-length", length.as_str()));
    let headers = headers.into_iter().chain(HEADERS).chain(length);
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
    let [first, _] = heads(path, 0, true);
    frame(&mut out, HEAD, LAST | END_HEADERS, 1, &first);
    out
}

/// A request without its complete answer.
struct Open {
    stream: u32,
    since: Instant,
    slot: Slot,
    left: usize,
    /// Bytes of the upload that did not leave yet.
    unsent: usize,
    /// How many of them the server allows.
    window: i64,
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
    /// Bytes that the server allows on the connection, and at the start of a stream.
    window: i64,
    first_window: i64,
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
        heads: heads(&client.path, client.upload, client.announced),
        next: 1,
        open: Vec::new(),
        out: preface(),
        skip: 0,
        ends: None,
        consumed: 0,
        window: WINDOWS,
        first_window: WINDOWS,
        leaving: false,
    };
    let mut buffer = vec![0; 64 * 1024];
    let mut filled = 0;
    let end = loop {
        let previous = connection.open.len();
        connection.ask();
        connection.upload();
        if !connection.out.is_empty() {
            if client.send(&mut stream, &connection.out).await.is_err() {
                break Ok(());
            }
            let mut seen = client.seen.borrow_mut();
            for open in &mut connection.open[previous..] {
                open.slot.flushed(&mut seen);
            }
            connection.out.clear();
        }
        if connection.leaving && connection.open.is_empty() {
            break Ok(());
        }
        let timer = connection.timer();
        let read = tokio::select! {
            read = client.read(&mut stream, &mut buffer[filled..]) => read,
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
            let Some(slot) = self.slots.front().copied() else {
                break;
            };
            let due = slot.due;
            if paced && due > now {
                break;
            }
            self.slots.pop_front();
            let head = &self.heads[usize::from(self.next > 1)];
            let last = if self.client.upload > 0 { 0 } else { LAST };
            frame(&mut self.out, HEAD, last | END_HEADERS, self.next, head);
            let late = paced && now - due >= TIMER;
            self.open.push(Open {
                stream: self.next,
                since: if late { due } else { now },
                slot,
                left: self.client.size,
                unsent: self.client.upload,
                window: self.first_window,
            });
            self.next += 2;
        }
        if self.consumed > CONNECTION / 4 {
            let consumed = mem::take(&mut self.consumed).to_be_bytes();
            frame(&mut self.out, WINDOW, 0, 0, &consumed);
        }
    }

    /// Write as much of the uploads as the server allows.
    fn upload(&mut self) {
        for open in &mut self.open {
            while open.unsent > 0 {
                let allowed = usize::try_from(open.window.min(self.window)).unwrap_or(0);
                let size = open.unsent.min(allowed).min(PART);
                if size == 0 {
                    break;
                }
                open.unsent -= size;
                let sent = i64::from(size as u32);
                open.window -= sent;
                self.window -= sent;
                let last = if open.unsent == 0 { LAST } else { 0 };
                frame(
                    &mut self.out,
                    DATA,
                    last,
                    open.stream,
                    &[b'x'; PART][..size],
                );
            }
        }
    }

    /// When the next request is due, if this connection waits for that.
    fn timer(&self) -> Option<Instant> {
        self.client.interval?;
        let room = !self.leaving && self.open.len() < self.client.slots as usize;
        self.slots.front().map(|slot| slot.due).filter(|_| room)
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
                let missing = open.left > 0;
                let reason = format!("{} bytes are missing", open.left);
                {
                    let mut seen = self.client.seen.borrow_mut();
                    if missing {
                        seen.fail(open.slot.sent, &reason);
                    } else {
                        seen.complete(open.slot.sent, open.since);
                    }
                }
                plan(self.slots, Slot::new(self.client.next(open.slot.due)));
                if missing {
                    return Err(reason);
                }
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
                self.ends = last.then_some(stream);
            }
            RESET => {
                if let Some(index) = self.find(stream) {
                    let open = self.open.swap_remove(index);
                    plan(self.slots, Slot::new(self.client.next(open.slot.due)));
                    let reason = format!("reset {:?}", body.last());
                    self.client.seen.borrow_mut().fail(open.slot.sent, &reason);
                }
            }
            SETTINGS if !last => {
                for setting in body.chunks_exact(6) {
                    if let [0, 4, size @ ..] = setting {
                        let size = size.try_into().map_or(0, u32::from_be_bytes);
                        let more = i64::from(size) - self.first_window;
                        self.first_window += more;
                        self.open.iter_mut().for_each(|open| open.window += more);
                    }
                }
                frame(&mut self.out, SETTINGS, LAST, 0, &[]);
            }
            WINDOW => {
                let more = body.first_chunk().copied().map(u32::from_be_bytes);
                let more = i64::from(more.ok_or("a short window")?);
                if stream == 0 {
                    self.window += more;
                } else if let Some(index) = self.find(stream) {
                    self.open[index].window += more;
                }
            }
            PING if !last => frame(&mut self.out, PING, LAST, 0, body),
            GOAWAY => {
                self.leaving = true;
                let newest = body.first_chunk().copied().map(u32::from_be_bytes);
                let newest = newest.ok_or("a short goodbye")?;
                // The server promises that it did not see the others.
                let unseen = |open: &Open| open.stream > newest;
                for open in self.open.iter().filter(|open| unseen(open)) {
                    plan(self.slots, open.slot);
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
            plan(self.slots, Slot::new(self.client.next(open.slot.due)));
            let nothing = open.left == self.client.size;
            seen.fail(
                open.slot.sent,
                if nothing {
                    "cut off before the body"
                } else {
                    "cut off in the body"
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

    use super::*;
    use crate::client::{Seen, connector};

    const MS: Duration = Duration::from_millis(1);

    /// The kind and the stream of the next frame.
    async fn next(stream: &mut DuplexStream) -> (u8, u32) {
        let mut head = [0; FRAME];
        stream.read_exact(&mut head).await.unwrap();
        let [high, middle, low, kind, _, id @ ..] = head;
        let size = u32::from_be_bytes([0, high, middle, low]) as usize;
        stream.read_exact(&mut vec![0; size]).await.unwrap();
        (kind, u32::from_be_bytes(id))
    }

    /// Take one request for each of `times`, and answer it after so many milliseconds.
    /// Returns when each one arrived.
    async fn serve(mut stream: DuplexStream, times: &[u32]) -> Vec<u128> {
        let start = Instant::now();
        stream.read_exact(&mut [0; 24]).await.unwrap();
        let mut arrivals = Vec::new();
        let mut answers = Vec::<(Instant, u32)>::new();
        while arrivals.len() < times.len() || !answers.is_empty() {
            let first = answers.iter().copied().min();
            tokio::select! {
                (kind, id) = next(&mut stream) => {
                    if kind == HEAD && arrivals.len() < times.len() {
                        answers.push((Instant::now() + MS * times[arrivals.len()], id));
                        arrivals.push(start.elapsed().as_millis());
                    }
                }
                () = async { sleep_until(first.unwrap().0).await }, if first.is_some() => {
                    answers.retain(|&answer| Some(answer) != first);
                    let mut out = Vec::new();
                    let id = first.unwrap().1;
                    frame(&mut out, HEAD, END_HEADERS, id, &[0x88]);
                    frame(&mut out, DATA, LAST, id, &[]);
                    stream.write_all(&out).await.unwrap();
                }
            }
        }
        // The client reads the last answer.
        sleep_until(Instant::now() + MS).await;
        arrivals
    }

    fn client(slots: u32, interval: u32) -> Client {
        Client {
            address: String::new(),
            h2: true,
            slots,
            path: "/0k".into(),
            size: 0,
            upload: 0,
            announced: true,
            interval: Some(MS * interval),
            tls: connector(true).unwrap(),
            seen: RefCell::new(Seen {
                recording: true,
                ..Seen::default()
            }),
        }
    }

    /// When the requests of `slots` arrived, each `interval` milliseconds after its last
    /// one, and what the client counted.
    async fn run(slots: u32, interval: u32, times: &[u32]) -> (Vec<u128>, Seen) {
        let client = client(slots, interval);
        let start = Instant::now();
        let mut due = (0..slots)
            .map(|slot| Slot::new(start + MS * (interval * slot / slots)))
            .collect();
        let (near, far) = duplex(1 << 16);
        let arrivals = tokio::select! {
            end = connection(&client, near, &mut due) => panic!("{end:?}"),
            arrivals = serve(far, times) => arrivals,
        };
        (arrivals, client.seen.into_inner())
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_frame_settles_the_answer_and_returns_the_slot() {
        for (last, size) in [(HEAD, 0), (HEAD, 1), (DATA, 1)] {
            let mut client = client(1, 40);
            client.size = size;
            let mut slots = [Slot::new(Instant::now())].into();
            let (near, mut far) = duplex(4096);
            let mut frames = Vec::new();
            let flags = if last == HEAD {
                END_HEADERS | LAST
            } else {
                END_HEADERS
            };
            frame(&mut frames, HEAD, flags, 1, &[0x88]);
            if last == DATA {
                frame(&mut frames, DATA, LAST, 1, &[]);
            }
            far.write_all(&frames).await.unwrap();
            far.shutdown().await.unwrap();
            let end = connection(&client, near, &mut slots).await;
            let seen = client.seen.borrow();
            assert!(seen.connection_errors.is_empty());
            assert_eq!((seen.sent, seen.open(), slots.len()), (1, 0, 1));
            if size == 0 {
                end.unwrap();
                assert_eq!((seen.answered, seen.complete), (1, 1));
            } else {
                assert_eq!(end.unwrap_err(), "1 bytes are missing");
                assert_eq!(seen.failed["1 bytes are missing"], 1);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reset_and_a_goodbye_leave_only_the_retry_open() {
        let client = client(2, 40);
        let mut slots = [Slot::new(Instant::now()); 2].into();
        let (near, mut far) = duplex(4096);
        let mut frames = Vec::new();
        frame(&mut frames, RESET, 0, 1, &[0; 4]);
        frame(&mut frames, GOAWAY, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0]);
        far.write_all(&frames).await.unwrap();
        connection(&client, near, &mut slots).await.unwrap();
        {
            let seen = client.seen.borrow();
            assert_eq!(seen.retried, 1);
            assert_eq!(seen.failed.values().sum::<u64>(), 1);
            assert_eq!(seen.sent, 2);
            assert_eq!(seen.open(), 1);
        }

        let (near, mut far) = duplex(4096);
        frames.clear();
        frame(&mut frames, HEAD, END_HEADERS, 1, &[0x88]);
        frame(&mut frames, DATA, LAST, 1, &[]);
        frame(&mut frames, GOAWAY, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0]);
        far.write_all(&frames).await.unwrap();
        connection(&client, near, &mut slots).await.unwrap();
        let seen = client.seen.borrow();
        assert_eq!((seen.sent, seen.answered, seen.open()), (2, 1, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_write_sends_no_requests() {
        let client = client(2, 40);
        let mut slots = [Slot::new(Instant::now()); 2].into();
        let (near, far) = duplex(4096);
        drop(far);
        connection(&client, near, &mut slots).await.unwrap();
        let seen = client.seen.borrow();
        assert_eq!((seen.sent, seen.open()), (0, 0));
        assert!(seen.failed.is_empty());
        assert_eq!(seen.connection_errors.values().sum::<u64>(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_does_not_wait_behind_one_that_is_due_later() {
        // The second answer comes before the first one.
        let (arrivals, seen) = run(2, 40, &[30, 1, 1, 1, 1, 1]).await;
        assert_eq!(arrivals, [0, 20, 40, 60, 80, 100]);
        assert_eq!(seen.complete, 6);
        // Only the first one took long.
        assert!((29_000..=31_000).contains(&seen.quantile(1.0)));
        assert!(seen.quantile(0.8) < 3_000, "{:?}", seen.latencies);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_a_slow_answer_held_back_counts_from_when_it_was_due() {
        let (arrivals, seen) = run(1, 20, &[50, 1, 1]).await;
        assert_eq!(arrivals, [0, 50, 51]);
        // 50 ms, 31 ms since 20, and 12 ms since 40.
        assert!((30_000..=32_000).contains(&seen.quantile(0.6)));
        assert!((11_000..=13_000).contains(&seen.quantile(0.3)));
    }
}
