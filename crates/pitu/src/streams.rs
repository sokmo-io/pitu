//! What an HTTP/2 connection is doing, for its limits.
//!
//! HTTP/1.1 has one request at a time, and [`Activity`](crate::limits::Activity)
//! describes it. An HTTP/2 connection has many. Each request has an `Activity`
//! of its own, and this module covers what they share.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Waker};
use std::time::Duration;

use tokio::time::Instant;

use crate::config::Server;
use crate::limits::LINGER;
use crate::watch::{Observe, Uploads, Watch};

/// Requests that one connection may have open.
pub const MOST_OPEN: u32 = 100;
/// Bytes that Pitu holds for one request in each direction.
pub const BUFFER: u32 = 64 * 1024;
/// Bytes of request bodies that Pitu holds for one connection.
pub const BODIES: u32 = 1024 * 1024;
/// The part of [`BODIES`] that a client has before the first `WINDOW_UPDATE`.
const FIRST_WINDOW: i64 = 65_535;
/// Requests that a client may give up in a row. Opening and dropping requests
/// costs a client almost nothing, and an application a lot (CVE-2023-44487). A
/// browser that leaves a page drops [`MOST_OPEN`] at most.
pub const MOST_CANCELLED: u32 = 200;

/// Finds out whether a client is halfway through a frame or a request head, and how much
/// it may send.
///
/// The engine only reports complete requests. This reads nothing but the start of each
/// frame and the size of a window, so it cannot disagree with the engine about a request.
#[derive(Debug)]
struct Frames {
    /// The start of the next frame, as far as it arrived.
    start: [u8; Self::START],
    filled: usize,
    /// Bytes of the current frame that are still to come.
    left: usize,
    /// The type of the current frame.
    kind: u8,
    /// The current frame is a part of a request head.
    is_head: bool,
    /// A request head continues in the next frame.
    head_open: bool,
    /// Bytes of `DATA` frames.
    bodies: i64,
    /// What `WINDOW_UPDATE` frames for the whole connection added.
    windows: i64,
    /// The size in such a frame, as far as it was read.
    size: u32,
}

impl Frames {
    /// Length, type, flags and stream. See RFC 9113, section 4.1.
    const START: usize = 9;
    /// The place of the type in it.
    const TYPE: usize = 3;
    /// Every connection starts with these bytes. See RFC 9113, section 3.4.
    const PREFACE: usize = 24;
    /// Stands for the preface, which is no frame.
    const PREFACE_KIND: u8 = u8::MAX;
    const DATA: u8 = 0;
    const HEADERS: u8 = 1;
    const WINDOW_UPDATE: u8 = 8;
    const CONTINUATION: u8 = 9;
    const END_HEADERS: u8 = 4;

    fn new() -> Self {
        Self {
            start: [0; Self::START],
            filled: 0,
            left: Self::PREFACE,
            kind: Self::PREFACE_KIND,
            is_head: false,
            head_open: false,
            bodies: 0,
            windows: 0,
            size: 0,
        }
    }

    /// What the server sends has no preface.
    fn of_server() -> Self {
        Self {
            left: 0,
            ..Self::new()
        }
    }

    /// Read a part of the content of a frame.
    fn read_content(&mut self, part: &[u8]) {
        match self.kind {
            // Also the padding, because it uses up the window.
            Self::DATA => self.bodies += i64::try_from(part.len()).unwrap_or(i64::MAX),
            Self::WINDOW_UPDATE if self.start[5..] == [0; 4] => {
                for &byte in part {
                    self.size = self.size << 8 | u32::from(byte);
                }
                if self.left == 0 {
                    self.windows += i64::from(std::mem::take(&mut self.size));
                }
            }
            _ => {}
        }
    }

    /// Returns whether the client was at the end of something before the last byte.
    fn read(&mut self, mut bytes: &[u8]) -> bool {
        let mut ended = false;
        while !bytes.is_empty() {
            ended |= !self.halfway();
            if self.left > 0 {
                let (part, rest) = bytes.split_at(self.left.min(bytes.len()));
                self.left -= part.len();
                self.read_content(part);
                bytes = rest;
                continue;
            }
            let (next, rest) = bytes.split_at(bytes.len().min(Self::START - self.filled));
            self.start[self.filled..][..next.len()].copy_from_slice(next);
            self.filled += next.len();
            bytes = rest;
            if self.filled < Self::START {
                break;
            }
            self.filled = 0;
            let [high, middle, low, kind, flags, ..] = self.start;
            self.left = usize::from(high) << 16 | usize::from(middle) << 8 | usize::from(low);
            self.kind = kind;
            // A `CONTINUATION` only goes on with a head that is open.
            self.is_head = kind == Self::HEADERS || (kind == Self::CONTINUATION && self.head_open);
            if self.is_head {
                self.head_open = flags & Self::END_HEADERS == 0;
            }
        }
        ended
    }

    /// The rest of a request body does not count, because it has limits of its own.
    fn halfway(&self) -> bool {
        self.head_open || self.filled > 0 || (self.left > 0 && self.kind != Self::DATA)
    }

    /// Whether it is certain that a request follows. The type of a frame is known
    /// before the rest of its start.
    fn in_head(&self) -> bool {
        self.head_open
            || (self.left > 0 && self.is_head)
            || (self.filled > Self::TYPE && self.start[Self::TYPE] == Self::HEADERS)
    }
}

/// The requests of one connection, without a clock.
#[derive(Debug)]
struct Requests {
    frames: Frames,
    /// What the server sent.
    answers: Frames,
    /// The client may send no part of a body, because it used up the window of the
    /// connection.
    is_full: bool,
    /// Since when the client is halfway through something.
    halfway: Option<Instant>,
    /// That began, and `header` is still the limit of something earlier.
    new_head: bool,
    /// Requests without an end of their answer, and uploads that somebody passes on.
    open: usize,
    /// The last time a request ended, or a client that was behind took some
    /// bytes.
    since: Instant,
    /// The idle limit of the last response, while the client does not take it.
    blocked: Option<Duration>,
    stream: Duration,
    /// Requests that the client may still give up.
    credit: u32,
    /// Since when Pitu wants to close the connection.
    leaving: Option<Instant>,
    header: Duration,
    idle: Duration,
    /// The last request ended, and `idle` is still the limit from before that.
    new_quiet: bool,
}

impl Requests {
    fn new(now: Instant, server: &Server) -> Self {
        let idle = Duration::from_secs(server.idle_seconds.into());
        Self {
            frames: Frames::new(),
            answers: Frames::of_server(),
            is_full: false,
            halfway: None,
            new_head: false,
            open: 0,
            since: now,
            blocked: None,
            stream: idle,
            credit: MOST_CANCELLED,
            leaving: None,
            header: Duration::from_secs(server.header_seconds.into()),
            idle,
            new_quiet: false,
        }
    }

    fn received(&mut self, now: Instant, bytes: &[u8]) {
        // The time of a frame ends with it. What comes behind has its own, however the
        // bytes arrive.
        if self.frames.read(bytes) {
            self.halfway = None;
        }
        // The limit counts from the first byte, so more bytes buy no time.
        let since = self.halfway;
        self.halfway = self.frames.halfway().then(|| since.unwrap_or(now));
        self.new_head |= since.is_none() && self.halfway.is_some();
    }

    /// Whether the window of the connection is used up or open again since the last call.
    ///
    /// The client knows a window only from the frames on the wire, so they say it best.
    /// Bytes count when they arrive and not when a frame announces them, or else a client
    /// could announce much and send nothing. A frame that opens the window counts when TLS
    /// took it. It can still wait there for a client that does not read.
    fn turned(&mut self) -> Option<bool> {
        let window = FIRST_WINDOW + self.answers.windows - self.frames.bodies;
        let is_full = window <= 0;
        let before = std::mem::replace(&mut self.is_full, is_full);
        (before != is_full).then_some(is_full)
    }

    /// The client took some bytes. That only counts for one that was behind,
    /// or else asking Pitu for a sign of life would keep a connection open.
    fn sent(&mut self, now: Instant, bytes: &[u8]) {
        self.answers.read(bytes);
        if self.blocked.take().is_some() {
            self.since = now;
        }
    }

    fn opened(&mut self) {
        self.open += 1;
    }

    /// A request or its upload is over.
    fn closed(&mut self, now: Instant) {
        self.open = self.open.saturating_sub(1);
        self.new_quiet = self.open == 0;
        self.since = now;
    }

    /// A request ended. `stream` is its limit on time without a byte, or zero
    /// if it had no response.
    fn ended(&mut self, now: Instant, complete: bool, stream: Duration) {
        self.closed(now);
        if !stream.is_zero() {
            self.stream = stream;
        }
        self.credit = match self.credit {
            // The connection ends, and its time is fixed.
            0 => 0,
            credit if complete => (credit + 1).min(MOST_CANCELLED),
            credit => credit - 1,
        };
    }

    /// When to act on the connection, if nothing happens before that. The
    /// first time, Pitu tells the client that it is leaving. The second time,
    /// it closes the connection.
    fn deadline(&self) -> Option<Instant> {
        match self.leaving {
            // Nobody can stay by ignoring that.
            Some(leaving) if self.credit == 0 => Some(leaving + LINGER),
            // The end of the last response can still be on its way.
            Some(leaving) if self.open == 0 => Some(leaving.max(self.since) + LINGER),
            None if self.credit == 0 => Some(self.since),
            // Each open request has its own limits.
            _ if self.open > 0 => None,
            _ => {
                let quiet = self.since + self.blocked.unwrap_or(self.idle);
                Some(match self.halfway.map(|since| since + self.header) {
                    Some(head) if self.frames.in_head() => head,
                    // Pieces of other frames do not keep a connection open.
                    Some(frame) => frame.min(quiet),
                    None => quiet,
                })
            }
        }
    }
}

/// The requests of one HTTP/2 connection, shared by its socket and its tasks.
#[derive(Debug)]
pub struct Streams {
    requests: Mutex<Requests>,
    uploads: Arc<Uploads>,
    /// The task of the connection. Requests end in tasks of their own.
    waker: Mutex<Option<Waker>>,
}

impl Streams {
    /// Watch a connection that finished its handshake.
    pub fn new(server: &Server) -> Self {
        Self {
            requests: Mutex::new(Requests::new(Instant::now(), server)),
            uploads: Arc::default(),
            waker: Mutex::new(None),
        }
    }

    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The time of the uploads on this connection.
    pub fn uploads(&self) -> &Arc<Uploads> {
        &self.uploads
    }

    /// When to act on the connection. The task that asks is woken when a
    /// request ends, because that can change the answer. A head or another frame
    /// that began since the last call gets the `head_time`, and the time without a
    /// request the `idle_time`. Without them, nobody asks for those.
    pub fn deadline(
        &self,
        cx: &Context<'_>,
        head_time: impl FnOnce() -> Duration,
        idle_time: impl FnOnce() -> Duration,
    ) -> Option<Instant> {
        let mut waker = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
        if !waker.as_ref().is_some_and(|old| old.will_wake(cx.waker())) {
            *waker = Some(cx.waker().clone());
        }
        drop(waker);
        let mut requests = self.requests();
        if std::mem::take(&mut requests.new_head) {
            requests.header = head_time();
        }
        if requests.open == 0 && std::mem::take(&mut requests.new_quiet) {
            requests.idle = idle_time();
        }
        requests.deadline()
    }

    /// Pitu asks the client to go. Returns whether it did so before.
    pub fn leave(&self) -> bool {
        let leaving = &mut self.requests().leaving;
        leaving
            .replace(leaving.unwrap_or_else(Instant::now))
            .is_some()
    }

    /// Count a request until the result is dropped.
    pub fn open(self: &Arc<Self>, watch: Arc<Watch>) -> Open {
        self.requests().opened();
        Open {
            streams: Arc::clone(self),
            watch,
        }
    }

    /// Keep the connection in use until the result is dropped, because an upload can go
    /// on after the answer.
    pub fn upload(self: &Arc<Self>) -> Uploading {
        self.requests().opened();
        Uploading(Arc::clone(self))
    }

    /// Let the task of the connection ask for the deadline again.
    fn wake(&self) {
        let waker = &self.waker;
        let waker = waker.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Observe for Streams {
    fn received(&self, bytes: &[u8]) {
        let mut requests = self.requests();
        requests.received(Instant::now(), bytes);
        if let Some(is_full) = requests.turned() {
            self.uploads.set_held(is_full);
        }
    }

    fn sent(&self, bytes: &[u8]) {
        let mut requests = self.requests();
        requests.sent(Instant::now(), bytes);
        if let Some(is_full) = requests.turned() {
            self.uploads.set_held(is_full);
        }
    }

    fn blocked(&self) {
        let mut requests = self.requests();
        requests.blocked = Some(requests.stream);
    }

    fn closing(&self) -> bool {
        self.leave();
        self.requests().halfway.is_some()
    }
}

/// One open request of a connection.
#[derive(Debug)]
pub struct Open {
    streams: Arc<Streams>,
    watch: Arc<Watch>,
}

impl Drop for Open {
    fn drop(&mut self) {
        let (complete, stream) = self.watch.result();
        let mut requests = self.streams.requests();
        requests.ended(Instant::now(), complete, stream);
        drop(requests);
        self.streams.wake();
    }
}

/// One upload that somebody passes on.
#[derive(Debug)]
pub struct Uploading(Arc<Streams>);

impl Drop for Uploading {
    fn drop(&mut self) {
        self.0.requests().closed(Instant::now());
        self.0.wake();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Wake;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    const STREAM: Duration = Duration::from_secs(100);

    fn frame(length: u8, kind: u8, flags: u8) -> Vec<u8> {
        let mut frame = vec![0, 0, length, kind, flags, 0, 0, 0, 1];
        frame.resize(9 + usize::from(length), 7);
        frame
    }

    #[test]
    fn a_client_is_halfway_until_the_last_byte_of_a_head() {
        let cut = |mut bytes: Vec<u8>, by: usize| {
            bytes.truncate(bytes.len() - by);
            bytes
        };
        for (name, parts, halfway) in [
            ("nothing else", vec![], false),
            ("settings", vec![frame(6, 4, 0)], false),
            ("half a frame start", vec![vec![0, 0, 6, 4]], true),
            ("half of the settings", vec![cut(frame(6, 4, 0), 1)], true),
            ("a head", vec![frame(5, 1, 4)], false),
            ("half a head", vec![cut(frame(5, 1, 4), 1)], true),
            ("a head without its end", vec![frame(5, 1, 0)], true),
            (
                "a continued head",
                vec![frame(5, 1, 0), frame(5, 9, 0)],
                true,
            ),
            (
                "the end of a continued head",
                vec![frame(5, 1, 0), frame(5, 9, 4)],
                false,
            ),
            ("an empty head", vec![frame(0, 1, 4)], false),
            // The rest of a body is a matter of the request.
            ("half a body", vec![cut(frame(50, 0, 0), 20)], false),
            (
                "half a start after a body",
                vec![frame(50, 0, 0), vec![0]],
                true,
            ),
        ] {
            let bytes = [PREFACE.to_vec(), parts.concat()].concat();
            for size in [1, 2, 3, 7, 9, 10, bytes.len()] {
                let mut frames = Frames::new();
                for part in bytes.chunks(size) {
                    frames.read(part);
                }
                assert_eq!(frames.halfway(), halfway, "{name} in parts of {size}");
            }
        }
        let mut frames = Frames::new();
        frames.read(&PREFACE[..23]);
        assert!(frames.halfway());
    }

    #[tokio::test]
    async fn the_window_is_what_the_frames_say() {
        let grow = |stream: u8, by: u32| {
            let mut frame = vec![0, 0, 4, 8, 0, 0, 0, 0, stream];
            frame.extend(by.to_be_bytes());
            frame
        };
        let data = |length: usize| {
            let mut frame = vec![0, 0, 0, 0, 0, 0, 0, 0, 1];
            frame[..3].copy_from_slice(&u32::try_from(length).unwrap().to_be_bytes()[1..]);
            frame.resize(9 + length, 7);
            frame
        };
        for size in [1, 2, 3, 5, 9, 13, usize::MAX] {
            let now = Instant::now();
            let mut requests = started(now);
            let mut go = |from_client: &[u8], from_server: &[u8]| {
                for part in from_client.chunks(size) {
                    requests.received(now, part);
                }
                for part in from_server.chunks(size) {
                    requests.sent(now, part);
                }
                requests.turned()
            };
            let most = data(16_384);
            assert_eq!(go(&[], &grow(0, 100_000)), None, "{size}");
            for _ in 0..10 {
                assert_eq!(go(&most, &[]), None, "{size}");
            }
            let last = data(65_535 + 100_000 - 10 * 16_384);
            let (start, end) = last.split_at(last.len() - 1);
            // Announced, and not there.
            assert_eq!(go(start, &[]), None, "{size}");
            assert_eq!(go(end, &[]), Some(true), "{size}");
            // Other frames, and the window of one request.
            let other = [frame(8, 6, 1), grow(1, 500), frame(5, 1, 4)].concat();
            assert_eq!(go(&grow(0, 500), &other), None, "{size}");
            assert_eq!(go(&[], &grow(0, 1)), Some(false), "{size}");
            assert_eq!(go(&data(1), &[]), Some(true), "{size}");
        }
    }

    /// Seconds until the deadline after these bytes, one part each second.
    fn left(parts: &[&[u8]]) -> u64 {
        let start = Instant::now();
        let mut requests = started(start);
        let mut now = start;
        for part in parts {
            now += SECOND;
            requests.received(now, part);
        }
        (requests.deadline().unwrap() - start).as_secs()
    }

    #[tokio::test]
    async fn each_frame_has_its_own_time_however_the_bytes_are_split() {
        let ping = frame(8, 6, 0);
        let (start, end) = ping.split_at(10);
        let both = [end, start].concat();
        // The second frame begins in the second or the third read.
        assert_eq!(left(&[start, &both]), 2 + 10);
        assert_eq!(left(&[start, end, start]), 3 + 10);
        assert_eq!(left(&[start, &[end, &ping, start].concat()]), 2 + 10);
        // One frame, and one head in several frames, get no more time.
        assert_eq!(left(&[start, &end[..1], &end[1..2]]), 1 + 10);
        let head = [frame(5, 1, 0), frame(5, 9, 0)].concat();
        assert_eq!(left(&[&head[..3], &head[3..15], &head[15..]]), 1 + 10);
        // The start of a head after a whole one.
        let next = [&frame(5, 1, 4)[8..], &head[..3]].concat();
        assert_eq!(left(&[&frame(5, 1, 4)[..8], &next]), 2 + 10);
    }

    #[tokio::test]
    async fn pieces_of_frames_without_a_request_buy_no_time() {
        let ping = frame(8, 6, 0);
        let start = Instant::now();
        for cut in [3, 10] {
            let (first, last) = ping.split_at(cut);
            let both = [last, first].concat();
            let mut requests = started(start);
            requests.received(start, first);
            for second in 1..=55 {
                requests.received(start + SECOND * second, &both);
            }
            assert_eq!(requests.deadline(), Some(start + SECOND * 60), "{cut}");
        }
        // A head that began in time may still arrive.
        let mut requests = started(start);
        requests.received(start + SECOND * 55, &frame(5, 1, 0));
        assert_eq!(requests.deadline(), Some(start + SECOND * 65));
    }

    #[tokio::test]
    async fn a_head_has_its_own_time_from_the_byte_that_names_it() {
        let ping = frame(8, 6, 0);
        let long = [frame(5, 1, 0), frame(5, 9, 0), frame(5, 9, 4)].concat();
        for (name, bytes) in [("short", frame(5, 1, 4)), ("long", long)] {
            for cut in 1..=bytes.len() {
                let start = Instant::now();
                let mut requests = started(start);
                // A frame before it changes nothing.
                requests.received(start, &ping);
                requests.received(start + SECOND * 55, &bytes[..cut]);
                let is_head = cut > 3 && cut < bytes.len();
                let expected = SECOND * if is_head { 65 } else { 60 };
                assert_eq!(requests.deadline(), Some(start + expected), "{name} {cut}");
            }
        }
        // Only a head that is open can go on, and nothing else can turn into one.
        let stray = [frame(5, 9, 0), frame(5, 9, 4)].concat();
        for cut in 1..=stray.len() {
            let start = Instant::now();
            let mut requests = started(start);
            requests.received(start, &frame(5, 1, 4));
            requests.received(start + SECOND * 55, &stray[..cut]);
            assert_eq!(requests.deadline(), Some(start + SECOND * 60), "{cut}");
        }
        // The type of a whole head says nothing about the frame behind it.
        for cut in 1..ping.len() {
            let start = Instant::now();
            let mut requests = started(start);
            requests.received(start, &frame(5, 1, 4));
            requests.received(start + SECOND * 55, &ping[..cut]);
            assert_eq!(requests.deadline(), Some(start + SECOND * 60), "{cut}");
        }
    }

    #[tokio::test]
    async fn each_time_without_a_request_gets_its_limit_once() {
        let streams = Streams::new(&Server::default());
        let is_asked = || {
            let mut is_asked = false;
            let idle_time = || {
                is_asked = true;
                SECOND
            };
            let cx = Context::from_waker(Waker::noop());
            streams.deadline(&cx, || SECOND, idle_time);
            is_asked
        };
        let now = Instant::now();
        // The first one has the limit from the start of the connection.
        assert!(!is_asked());
        for _ in 0..2 {
            streams.requests().opened();
            streams.requests().opened();
            streams.requests().ended(now, true, STREAM);
            assert!(!is_asked());
            streams.requests().ended(now, true, STREAM);
            assert!(is_asked());
            // Another frame does not begin a new one.
            streams.requests().received(now, &frame(8, 6, 0));
            assert!(!is_asked());
        }
    }

    #[tokio::test]
    async fn the_connection_hears_of_the_end_of_an_upload() {
        struct Heard(AtomicBool);
        impl Wake for Heard {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let streams = Arc::new(Streams::new(&Server::default()));
        let heard = Arc::new(Heard(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&heard));
        let uploading = streams.upload();
        let deadline = || streams.deadline(&Context::from_waker(&waker), || SECOND, || SECOND);
        assert_eq!(deadline(), None);
        drop(uploading);
        assert!(heard.0.load(Ordering::Relaxed));
        assert!(deadline().is_some());
    }

    /// One thing that happens to a connection.
    #[derive(Debug, Clone, Copy)]
    enum Event {
        Halfway,
        Whole,
        Sent,
        Blocked,
        Opened,
        Answered,
        Cancelled,
        Uploaded,
        Leave,
    }
    use Event::{Answered, Blocked, Cancelled, Halfway, Leave, Opened, Sent, Uploaded, Whole};

    fn apply(requests: &mut Requests, event: Event, now: Instant) {
        match event {
            // A head, and then the rest of it.
            Halfway => requests.received(now, &frame(5, 1, 0)),
            Whole => requests.received(now, &frame(5, 9, 4)),
            Sent => requests.sent(now, &[]),
            Blocked => requests.blocked = Some(requests.stream),
            Opened => requests.opened(),
            Answered => requests.ended(now, true, STREAM),
            Cancelled => requests.ended(now, false, STREAM),
            Uploaded => requests.closed(now),
            Leave => requests.leaving = requests.leaving.or(Some(now)),
        }
    }

    fn started(now: Instant) -> Requests {
        let mut requests = Requests::new(now, &Server::default());
        requests.received(now, PREFACE);
        requests
    }

    /// Seconds from the start to the deadline, for events a second apart.
    #[tokio::test]
    async fn only_a_connection_without_a_request_has_a_deadline() {
        for (events, expected) in [
            (vec![], Some(60)),
            // Header time counts from the first byte only.
            (vec![Halfway], Some(1 + 10)),
            (vec![Halfway, Halfway, Halfway], Some(1 + 10)),
            // Complete frames without a request are worth nothing.
            (vec![Whole, Whole, Whole], Some(60)),
            (vec![Halfway, Whole, Opened], None),
            (vec![Opened, Opened, Answered], None),
            (vec![Opened, Opened, Answered, Answered], Some(4 + 60)),
            (vec![Opened, Halfway], None),
            (vec![Opened, Halfway, Answered], Some(2 + 10)),
            (vec![Opened, Cancelled], Some(2 + 60)),
            // An upload goes on after its answer.
            (vec![Opened, Opened, Answered, Whole], None),
            (vec![Opened, Opened, Answered, Uploaded], Some(4 + 60)),
            (vec![Opened, Opened, Uploaded, Answered], Some(4 + 60)),
            (vec![Opened, Answered, Sent], Some(2 + 60)),
            (vec![Opened, Answered, Blocked], Some(2 + 100)),
            (vec![Opened, Answered, Blocked, Sent], Some(4 + 60)),
            (vec![Leave], Some(1 + 5)),
            (vec![Leave, Leave, Halfway], Some(1 + 5)),
            (vec![Leave, Sent], Some(1 + 5)),
            (vec![Leave, Blocked, Sent], Some(3 + 5)),
            (vec![Leave, Opened], None),
            (vec![Leave, Opened, Answered], Some(3 + 5)),
        ] {
            let start = Instant::now();
            let mut requests = started(start);
            let mut now = start;
            for &event in &events {
                now += SECOND;
                apply(&mut requests, event, now);
            }
            let deadline = requests.deadline().map(|at| (at - start).as_secs());
            assert_eq!(deadline, expected, "{events:?}");
        }
    }

    #[tokio::test]
    async fn giving_up_requests_again_and_again_ends_the_connection() {
        let now = Instant::now();
        // Requests that are answered, for each one that is given up.
        for (answered, survives) in [(0, false), (1, true), (3, true)] {
            let mut requests = started(now);
            requests.opened();
            for _ in 0..MOST_CANCELLED * 2 {
                for event in [Opened, Cancelled] {
                    apply(&mut requests, event, now);
                }
                for _ in 0..answered {
                    apply(&mut requests, Opened, now);
                    apply(&mut requests, Answered, now);
                }
            }
            assert_eq!(requests.deadline(), (!survives).then_some(now));
            apply(&mut requests, Leave, now);
            // Also with a request that never ends.
            let last = (!survives).then_some(now + LINGER);
            assert_eq!(requests.deadline(), last);
            // Nothing that follows changes that.
            apply(&mut requests, Opened, now);
            apply(&mut requests, Answered, now + SECOND);
            assert_eq!(requests.deadline(), last);
        }
        // Leaving one page is far from that.
        let mut requests = started(now);
        (0..MOST_OPEN).for_each(|_| requests.opened());
        (0..MOST_OPEN).for_each(|_| requests.ended(now, false, STREAM));
        assert_eq!(requests.deadline(), Some(now + SECOND * 60));
    }

    #[tokio::test]
    async fn no_order_of_events_leaves_a_connection_without_a_limit() {
        const EVENTS: [Event; 8] = [
            Halfway, Whole, Sent, Blocked, Opened, Answered, Cancelled, Leave,
        ];
        let start = Instant::now();
        for number in 0..EVENTS.len().pow(5) {
            let mut requests = started(start);
            let mut rest = number;
            for _ in 0..5 {
                apply(&mut requests, EVENTS[rest % EVENTS.len()], start);
                rest /= EVENTS.len();
            }
            assert_eq!(requests.deadline().is_none(), requests.open > 0);
            assert!(requests.deadline() <= Some(start + STREAM));
        }
    }
}
