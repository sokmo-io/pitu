//! What an HTTP/2 connection is doing, for its limits.
//!
//! HTTP/1.1 has one request at a time, and [`Activity`](crate::limits::Activity)
//! describes it. An HTTP/2 connection has many. Each request has an `Activity`
//! of its own, and this module covers what they share.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Waker};
use std::time::Duration;

use pitu_http::patience::{HELD, Longest, Patience};
use tokio::time::Instant;

use crate::config::Server;
use crate::limits::{Hold, LINGER};
use crate::parts::{Waiting, earlier};
use crate::watch::{Observe, Uploads, Watch};

/// Requests that one connection may have open.
pub const MOST_OPEN: u32 = 100;
/// Bytes that Pitu holds for one request in each direction.
pub const BUFFER: u32 = 64 * 1024;
/// Bytes of request bodies that Pitu holds for one connection.
pub const BODIES: u32 = 1024 * 1024;
/// The part of [`BODIES`] that a client has before the first `WINDOW_UPDATE`.
const FIRST_WINDOW: i64 = 65_535;
/// Requests that a client may give up, where each answer of an application makes up for
/// one. Opening and dropping requests costs a client almost nothing, and an application a
/// lot (CVE-2023-44487). A browser that leaves a page drops [`MOST_OPEN`] at most.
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
    /// What the last setting said about the window of each new stream.
    stream_window: u32,
    /// The number and the value of a setting, as far as they were read.
    setting: u64,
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
    const SETTINGS: u8 = 4;
    const WINDOW_UPDATE: u8 = 8;
    const CONTINUATION: u8 = 9;
    const END_HEADERS: u8 = 4;
    /// Two bytes for the number of a setting and four for its value.
    const SETTING: usize = 6;
    /// The number of the one for the window of a stream.
    const INITIAL_WINDOW_SIZE: u64 = 4;
    /// The first bit of a stream and of a window is reserved, and nobody may read it.
    const RESERVED: u32 = 1 << 31;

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
            stream_window: 65_535,
            setting: 0,
        }
    }

    /// What the server sends has no preface.
    fn of_server() -> Self {
        Self {
            left: 0,
            ..Self::new()
        }
    }

    /// The current frame is about the whole connection.
    fn is_for_all(&self) -> bool {
        let [.., one, two, three, four] = self.start;
        u32::from_be_bytes([one, two, three, four]) & !Self::RESERVED == 0
    }

    /// Read a part of the content of a frame.
    fn read_content(&mut self, part: &[u8]) {
        match self.kind {
            // Also the padding, because it uses up the window.
            Self::DATA => self.bodies += i64::try_from(part.len()).unwrap_or(i64::MAX),
            Self::WINDOW_UPDATE if self.is_for_all() => {
                for &byte in part {
                    self.size = self.size << 8 | u32::from(byte);
                }
                if self.left == 0 {
                    let size = std::mem::take(&mut self.size) & !Self::RESERVED;
                    self.windows += i64::from(size);
                }
            }
            Self::SETTINGS => {
                for (behind, &byte) in (0..part.len()).rev().zip(part) {
                    self.setting = self.setting << 8 | u64::from(byte);
                    if (self.left + behind) % Self::SETTING == 0 {
                        let setting = std::mem::take(&mut self.setting);
                        if setting >> 32 == Self::INITIAL_WINDOW_SIZE {
                            self.stream_window = u32::try_from(setting & 0xffff_ffff).unwrap_or(0);
                        }
                    }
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

/// What the client takes of all answers together.
#[derive(Debug, Default)]
struct Taking {
    /// The socket did not take all that it was given.
    behind: bool,
    /// Answers with bytes that the engine has and the client has not.
    waiting: usize,
    /// Those of them whose request the engine forgot.
    forgotten: usize,
    /// All bytes that the engine got for the client.
    given: i64,
    /// The time that all answers wait for the window of the connection.
    window: Patience,
    /// The time that forgotten ones wait. They had room when the engine took them, so
    /// the client made the windows smaller after that.
    shrunk: Patience,
    /// The time that everything waits for the socket.
    socket: Patience,
    /// The most that each of them gets.
    longest: Longest,
    /// The clock for the time of a single answer. It runs slowly while all wait for the
    /// window or for the socket. See [`HELD`].
    hold: Hold,
}

impl Taking {
    fn deadline(&self) -> Option<Instant> {
        let window = self.window.deadline(self.longest.window);
        let shrunk = self.shrunk.deadline(self.longest.window);
        earlier(
            earlier(window, shrunk),
            self.socket.deadline(self.longest.socket),
        )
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
    /// The price of one that it gives up. It is 0 for a proxy with requests of many visitors,
    /// and [`Drops`](crate::drops::Drops) counts them there.
    price: u32,
    /// Since when Pitu wants to close the connection.
    leaving: Option<Instant>,
    /// Since when it sends nothing more.
    shut: Option<Instant>,
    header: Duration,
    idle: Duration,
    /// The last request ended, and `idle` is still the limit from before that.
    new_quiet: bool,
    taking: Taking,
}

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The client has the answer of an application.
    Answered,
    /// The client has an answer of Pitu itself.
    Refused,
    /// The application was quiet for too long.
    Quiet,
    /// The client gave it up, or a limit did.
    Cancelled,
}

impl Requests {
    fn new(now: Instant, server: &Server, longest: Longest, is_shared: bool) -> Self {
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
            price: u32::from(!is_shared),
            leaving: None,
            shut: None,
            header: Duration::from_secs(server.header_seconds.into()),
            idle,
            new_quiet: false,
            taking: Taking {
                longest,
                hold: Hold::slower(HELD),
                ..Taking::default()
            },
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
        self.hold_answers(now);
    }

    /// The client allows no byte of any answer.
    fn is_shut(&self) -> bool {
        FIRST_WINDOW + self.frames.windows <= self.answers.bodies
    }

    fn hold_answers(&mut self, now: Instant) {
        let is_held = self.taking.behind || self.is_shut();
        self.taking.hold.set(now, is_held);
    }

    /// Find out who holds up what. A client that took too little for too long has to go,
    /// also with open requests.
    fn look_at_patience(&mut self, now: Instant) {
        let is_shut = self.is_shut();
        let taking = &mut self.taking;
        // No window can open before the client has what waits in the socket.
        if taking.behind {
            taking.window.pause(now);
        } else if taking.waiting > 0 && is_shut {
            taking.window.wait(now);
        } else if taking.waiting > 0 {
            taking.window.pause(now);
        } else {
            taking.window.end();
        }
        // Nothing but the connection watches their time, and what others take is no
        // progress of theirs.
        if taking.forgotten > 0 && taking.behind {
            taking.shrunk.hold(now);
        } else if taking.forgotten > 0 {
            taking.shrunk.wait(now);
        }
        if taking.behind {
            taking.socket.wait(now);
        } else {
            taking.socket.end();
        }
        if taking.deadline().is_some_and(|deadline| deadline <= now) {
            self.credit = 0;
        }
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

    /// The socket took these `bytes`, and so many `left`.
    fn sent(&mut self, now: Instant, bytes: &[u8], left: usize) {
        let before = self.answers.bodies;
        self.answers.read(bytes);
        let bodies = usize::try_from(self.answers.bodies - before).unwrap_or(0);
        self.taking.window.moved(bodies, now);
        self.taking.socket.moved(left, now);
        self.hold_answers(now);
        if left > 0 {
            self.left(now);
        }
    }

    /// The client took some bytes. That only counts for one that was behind,
    /// or else asking Pitu for a sign of life would keep a connection open.
    fn left(&mut self, now: Instant) {
        if self.blocked.take().is_some() {
            self.since = now;
        }
    }

    fn blocked(&mut self, now: Instant) {
        self.blocked = Some(self.stream);
        self.taking.behind = true;
        self.hold_answers(now);
    }

    fn caught_up(&mut self, now: Instant) {
        self.taking.behind = false;
        self.hold_answers(now);
        self.left(now);
    }

    /// Somebody waits for something. An answer whose request the engine forgot counts until
    /// it left.
    fn is_open(&self) -> bool {
        self.open > 0 || self.taking.waiting > 0
    }

    fn opened(&mut self) {
        self.open += 1;
    }

    /// A request or its upload is over.
    fn closed(&mut self, now: Instant) {
        self.open = self.open.saturating_sub(1);
        self.is_over(now);
    }

    /// The last bytes of an answer left. Returns whether nothing else is open.
    fn answer_left(&mut self, now: Instant, was_forgotten: bool) -> bool {
        let Taking {
            waiting, forgotten, ..
        } = &mut self.taking;
        *waiting = waiting.saturating_sub(1);
        *forgotten = forgotten.saturating_sub(usize::from(was_forgotten));
        if *forgotten == 0 {
            self.taking.shrunk.end();
        }
        let is_quiet = !self.is_open();
        if is_quiet {
            self.is_over(now);
        }
        is_quiet
    }

    /// See [`Streams::has_room`].
    fn has_room(&self, size: u64) -> bool {
        let window = FIRST_WINDOW + self.frames.windows;
        size <= self.frames.stream_window.into() && self.taking.given <= window
    }

    fn is_over(&mut self, now: Instant) {
        self.new_quiet = !self.is_open();
        self.since = now;
    }

    /// A request ended. `stream` is its limit on time without a byte, or zero
    /// if it had no response.
    fn ended(&mut self, now: Instant, end: End, stream: Duration) {
        self.closed(now);
        if !stream.is_zero() {
            self.stream = stream;
        }
        self.credit = match (self.credit, end) {
            // The connection ends, and its time is fixed.
            (0, _) => 0,
            (credit, End::Answered) => (credit + 1).min(MOST_CANCELLED),
            // It costs a client nothing, so it does not make up for dropped requests.
            (credit, End::Refused | End::Quiet) => credit,
            (credit, End::Cancelled) => credit - self.price,
        };
    }

    /// When to act on the connection, if nothing happens before that. The
    /// first time, Pitu tells the client that it is leaving. The second time,
    /// it closes the connection.
    fn deadline(&self) -> Option<Instant> {
        // No answer can leave any more, so an open request is no reason to stay.
        if let Some(shut) = self.shut {
            // The time of a connection without credit is fixed already.
            let fixed = self.leaving.filter(|_| self.credit == 0);
            return Some(fixed.map_or(shut, |leaving| leaving.min(shut)) + LINGER);
        }
        let patience = self.taking.deadline().filter(|_| self.credit > 0);
        earlier(self.deadline_of_requests(), patience)
    }

    fn deadline_of_requests(&self) -> Option<Instant> {
        match self.leaving {
            // Nobody can stay by ignoring that.
            Some(leaving) if self.credit == 0 => Some(leaving + LINGER),
            // The end of the last response can still be on its way.
            Some(leaving) if !self.is_open() => Some(leaving.max(self.since) + LINGER),
            None if self.credit == 0 => Some(self.since),
            // Each open request has its own limits, and what waits has the patience.
            _ if self.is_open() => None,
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
    /// Watch a connection that finished its handshake. Answers wait up to `patience` for
    /// a client that takes too little of them. `is_shared` if a proxy opened it.
    pub fn new(server: &Server, patience: Longest, is_shared: bool) -> Self {
        let requests = Requests::new(Instant::now(), server, patience, is_shared);
        Self {
            requests: Mutex::new(requests),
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
        requests.look_at_patience(Instant::now());
        if std::mem::take(&mut requests.new_head) {
            requests.header = head_time();
        }
        if !requests.is_open() && std::mem::take(&mut requests.new_quiet) {
            requests.idle = idle_time();
        }
        requests.deadline()
    }

    /// How long an answer waits for a client that allows too little of it.
    pub fn patience(&self) -> Duration {
        self.requests().taking.longest.window
    }

    /// Whether an answer of this size leaves with all that the engine has, whatever the
    /// client allows from now on.
    pub fn has_room(&self, size: u64) -> bool {
        self.requests().has_room(size)
    }

    /// The time for a single answer. It runs slowly while the client holds up all.
    pub fn answer_time(&self, now: Instant) -> Instant {
        self.requests().taking.hold.read(now)
    }

    /// When that clock can show `end` at the earliest.
    pub fn answer_ends(&self, now: Instant, end: Instant) -> Instant {
        self.requests().taking.hold.reaches(now, end)
    }

    /// The engine has so many more bytes, and they are the first of an answer or not.
    pub fn answer_waits(&self, bytes: usize, is_first: bool) {
        let mut requests = self.requests();
        requests.taking.given += i64::try_from(bytes).unwrap_or(0);
        if !is_first {
            return;
        }
        requests.taking.waiting += 1;
        // hyper keeps them while they may not leave, and then nobody else tells the
        // connection.
        let is_news = requests.taking.waiting == 1 && requests.is_shut();
        drop(requests);
        if is_news {
            self.wake();
        }
    }

    /// It has bytes of an answer, and nobody watches their time any more.
    pub fn answer_forgotten(&self) {
        self.requests().taking.forgotten += 1;
    }

    /// Bytes of such an answer left.
    pub fn forgotten_moved(&self, bytes: usize) {
        let taking = &mut self.requests().taking;
        taking.shrunk.moved(bytes, Instant::now());
    }

    /// Bytes of an answer are lost, so the client never gets them.
    pub fn answer_lost(&self, bytes: usize) {
        self.requests().taking.given -= i64::try_from(bytes).unwrap_or(0);
    }

    /// The last bytes of an answer left.
    pub fn answer_left(&self, was_forgotten: bool) {
        let is_quiet = self.requests().answer_left(Instant::now(), was_forgotten);
        if is_quiet {
            self.wake();
        }
    }

    /// Pitu asks the client to go. Returns whether it did so before.
    pub fn leave(&self) -> bool {
        let leaving = &mut self.requests().leaving;
        leaving
            .replace(leaving.unwrap_or_else(Instant::now))
            .is_some()
    }

    /// The client dropped too much or took too little, or Pitu sent its last byte. So it
    /// closes the connection soon and starts nothing new for it.
    pub fn is_spent(&self) -> bool {
        let requests = self.requests();
        requests.credit == 0 || requests.shut.is_some()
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

    fn sent(&self, bytes: &[u8], left: usize) {
        let mut requests = self.requests();
        requests.sent(Instant::now(), bytes, left);
        if let Some(is_full) = requests.turned() {
            self.uploads.set_held(is_full);
        }
    }

    fn blocked(&self) {
        self.requests().blocked(Instant::now());
    }

    fn caught_up(&self) {
        self.requests().caught_up(Instant::now());
    }

    fn closing(&self) -> bool {
        self.leave();
        let mut requests = self.requests();
        requests.shut.get_or_insert_with(Instant::now);
        // The rest of a body has limits of its own, but it is on its way too.
        requests.halfway.is_some() || requests.frames.left > 0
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
        let waiting = self.watch.waiting();
        let end = match complete {
            true if self.watch.is_refused() => End::Refused,
            true => End::Answered,
            false if waiting.is_some_and(Waiting::is_quiet) => End::Quiet,
            false => End::Cancelled,
        };
        if let Some(waiting) = waiting {
            waiting.forget();
        }
        let mut requests = self.streams.requests();
        requests.ended(Instant::now(), end, stream);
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

    use pitu_http::patience::SOCKET_PATIENCE;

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
                    requests.sent(now, part, part.len());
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

    #[test]
    fn the_reserved_bit_of_a_window_says_nothing() {
        for (stream, size, expected) in [
            (0_u32, 1_000_u32, 1_000),
            (0, Frames::RESERVED + 1_000, 1_000),
            (1 << 31, 1_000, 1_000),
            (1 << 31, u32::MAX, i64::from(u32::MAX >> 1)),
            (1, 1_000, 0),
            (Frames::RESERVED + 1, 1_000, 0),
            (1 << 24, 1_000, 0),
        ] {
            let frame = [
                &[0, 0, 4, 8, 0],
                &stream.to_be_bytes()[..],
                &size.to_be_bytes(),
            ]
            .concat();
            for part in [1, 2, 5, 13] {
                let mut frames = Frames::of_server();
                for bytes in frame.chunks(part) {
                    frames.read(bytes);
                }
                assert_eq!(frames.windows, expected, "{stream:x} {size:x} {part}");
            }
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
        let streams = Streams::new(&Server::default(), Longest::default(), false);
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
            streams.requests().ended(now, End::Answered, STREAM);
            assert!(!is_asked());
            streams.requests().ended(now, End::Answered, STREAM);
            assert!(is_asked());
            // Another frame does not begin a new one.
            streams.requests().received(now, &frame(8, 6, 0));
            assert!(!is_asked());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_request_does_not_hold_a_connection_that_sends_nothing_more() {
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
        let cx = Context::from_waker(Waker::noop());
        let deadline = || streams.deadline(&cx, || SECOND, || SECOND);
        let _open = streams.upload();
        // Pitu can have asked the client to go long before that.
        streams.leave();
        tokio::time::advance(LINGER * 3).await;
        assert_eq!(deadline(), None);
        assert!(!streams.is_spent());
        let half = frame(50, 0, 0);
        streams.received(&[PREFACE, &half[..30]].concat());
        assert!(streams.closing(), "the client is still sending");
        let shut = Instant::now();
        assert_eq!(deadline(), Some(shut + LINGER));
        assert!(streams.is_spent());
        // Asked again, it has no more time.
        tokio::time::advance(SECOND).await;
        streams.received(&half[30..]);
        assert!(!streams.closing());
        assert_eq!(deadline(), Some(shut + LINGER));
        // Without credit, the time began when Pitu asked the client to go.
        streams.requests().credit = 0;
        assert_eq!(deadline(), Some(shut - LINGER * 2));
    }

    #[tokio::test]
    async fn the_connection_hears_of_the_end_of_an_upload() {
        struct Heard(AtomicBool);
        impl Wake for Heard {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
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
        Refused,
        Cancelled,
        Uploaded,
        /// The engine keeps a part of an answer and forgets its request.
        Kept,
        /// That part left.
        Left,
        Leave,
    }
    use Event::{
        Answered, Blocked, Cancelled, Halfway, Kept, Leave, Left, Opened, Refused, Sent, Uploaded,
        Whole,
    };

    fn apply(requests: &mut Requests, event: Event, now: Instant) {
        match event {
            // A head, and then the rest of it.
            Halfway => requests.received(now, &frame(5, 1, 0)),
            Whole => requests.received(now, &frame(5, 9, 4)),
            Sent => requests.caught_up(now),
            Blocked => requests.blocked(now),
            Opened => requests.opened(),
            Answered => requests.ended(now, End::Answered, STREAM),
            Refused => requests.ended(now, End::Refused, STREAM),
            Cancelled => requests.ended(now, End::Cancelled, STREAM),
            Uploaded => requests.closed(now),
            Kept => {
                requests.taking.waiting += 1;
                requests.taking.forgotten += 1;
            }
            Left if requests.taking.waiting > 0 => {
                requests.answer_left(now, true);
            }
            Left => {}
            Leave => requests.leaving = requests.leaving.or(Some(now)),
        }
        requests.look_at_patience(now);
    }

    fn started(now: Instant) -> Requests {
        let mut requests = Requests::new(now, &Server::default(), Longest::default(), false);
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
            // Also with a request, because nothing can leave for it.
            (vec![Opened, Blocked], Some(2 + 180)),
            (vec![Opened, Blocked, Blocked, Whole], Some(2 + 180)),
            (vec![Opened, Blocked, Sent], None),
            (vec![Opened, Answered, Blocked, Sent], Some(4 + 60)),
            // What the engine has of an answer whose request it forgot.
            (vec![Opened, Kept, Answered], Some(2 + 60)),
            (vec![Opened, Kept, Answered, Left], Some(4 + 60)),
            (vec![Opened, Kept, Answered, Leave], Some(2 + 60)),
            (vec![Opened, Kept, Answered, Leave, Left], Some(5 + 5)),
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

    /// `DATA` of the server with this many bytes.
    fn data(size: usize) -> Vec<u8> {
        let length = u32::try_from(size).unwrap().to_be_bytes();
        let start = [length[1], length[2], length[3], 0, 0, 0, 0, 0, 1];
        [&start[..], &vec![0; size]].concat()
    }

    /// Another window for the whole connection.
    fn update(size: u32) -> Vec<u8> {
        [&[0, 0, 4, 8, 0, 0, 0, 0, 0][..], &size.to_be_bytes()].concat()
    }

    /// What waits while a client takes `bytes` of an answer each second.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Reason {
        /// The client allows so many bytes for all answers.
        Window,
        /// The same, and it asks for many small frames that are no part of an answer.
        Pings,
        /// Its socket takes no more.
        Socket,
        /// It allows no more for one answer.
        Stream,
        /// The same, and the engine forgot the request. The bytes belong to others.
        Forgotten,
        /// The same, and the bytes are its own.
        Trickle,
        /// Nothing, although the window is used up.
        Nothing,
    }

    /// The second in which the connection is asked to go.
    fn holds_out(reason: Reason, bytes: usize) -> Option<u32> {
        let start = Instant::now();
        let mut requests = started(start);
        requests.opened();
        if reason == Reason::Socket {
            requests.blocked(start);
        } else if !matches!(reason, Reason::Stream | Reason::Forgotten | Reason::Trickle) {
            requests.sent(start, &data(65_535), 65_544);
        }
        requests.taking.waiting = usize::from(!matches!(reason, Reason::Socket | Reason::Nothing));
        let is_forgotten = matches!(reason, Reason::Forgotten | Reason::Trickle);
        requests.taking.forgotten = usize::from(is_forgotten);
        requests.look_at_patience(start);
        for second in 1..=600 {
            let now = start + SECOND * second;
            requests.look_at_patience(now);
            if requests.deadline().is_some_and(|deadline| deadline <= now) {
                // From then on it has a fixed time, whatever it takes.
                requests.leaving = Some(now);
                requests.sent(now, &data(1 << 20), 1 << 20);
                requests.look_at_patience(now);
                assert_eq!(requests.deadline(), Some(now + LINGER));
                return Some(second);
            }
            if reason == Reason::Pings {
                requests.sent(now, &frame(200, 6, 1).repeat(10), 2_090);
            }
            if reason == Reason::Trickle {
                requests.taking.shrunk.moved(bytes, now);
            }
            requests.received(now, &update(u32::try_from(bytes).unwrap()));
            requests.sent(now, &data(bytes), bytes + 9);
        }
        None
    }

    #[tokio::test]
    async fn a_client_that_holds_up_all_answers_has_to_take_a_least_amount() {
        use Reason::{Forgotten, Nothing, Pings, Socket, Stream, Trickle, Window};
        for (reason, bytes, end) in [
            (Window, 0, Some(60)),
            (Window, 1, Some(60)),
            (Window, 490, Some(60)),
            (Window, 510, None),
            (Pings, 0, Some(60)),
            (Pings, 1, Some(60)),
            (Socket, 0, Some(180)),
            // With the start of each frame, 150 bytes are not enough and 170 are.
            (Socket, 150, Some(180)),
            (Socket, 170, None),
            (Forgotten, 0, Some(60)),
            (Forgotten, 1 << 20, Some(60)),
            (Trickle, 490, Some(60)),
            (Trickle, 510, None),
            // The request itself has a limit, and the others go on.
            (Stream, 0, None),
            // A quiet stream of events.
            (Nothing, 0, None),
        ] {
            assert_eq!(holds_out(reason, bytes), end, "{reason:?} {bytes}");
        }
    }

    #[tokio::test]
    async fn the_time_for_a_window_stands_still_while_the_socket_is_behind() {
        let start = Instant::now();
        let at = |second: u32| start + SECOND * second;
        let mut requests = started(start);
        requests.opened();
        requests.taking.waiting = 1;
        // The whole window of the connection.
        requests.sent(start, &data(65_535), 65_544);
        requests.look_at_patience(start);
        assert_eq!(requests.deadline(), Some(at(60)));
        requests.blocked(at(50));
        requests.look_at_patience(at(50));
        assert_eq!(requests.deadline(), Some(at(50 + 180)));
        requests.caught_up(at(200));
        requests.look_at_patience(at(200));
        assert_eq!(requests.deadline(), Some(at(200 + 10)));
    }

    #[tokio::test]
    async fn a_forgotten_answer_behind_others_has_ten_times_as_long() {
        // Its own bytes each second, and the second in which the connection is asked to go.
        for (bytes, expected) in [(0, Some(600)), (49, Some(600)), (51, None)] {
            let start = Instant::now();
            let mut requests = started(start);
            requests.opened();
            requests.taking.waiting = 2;
            requests.taking.forgotten = 1;
            requests.blocked(start);
            requests.look_at_patience(start);
            let ended = (1..=2_000).find(|&second| {
                let now = start + SECOND * second;
                requests.look_at_patience(now);
                let is_late = requests.deadline().is_some_and(|deadline| deadline <= now);
                // The visitor slowly takes another one.
                requests.received(now, &update(5_000));
                requests.sent(now, &data(5_000), 5_009);
                requests.taking.shrunk.moved(bytes, now);
                is_late
            });
            assert_eq!(ended, expected, "{bytes}");
        }
    }

    #[test]
    fn the_window_of_a_new_stream_is_the_last_one_that_the_client_named() {
        let setting =
            |number: u16, value: u32| [&number.to_be_bytes()[..], &value.to_be_bytes()].concat();
        let named = |settings: &[Vec<u8>]| {
            let content = settings.concat();
            let length = u8::try_from(content.len()).unwrap();
            [&[0, 0, length, 4, 0, 0, 0, 0, 0][..], &content].concat()
        };
        for (name, frames, window) in [
            ("none", vec![], 65_535),
            ("empty", vec![named(&[])], 65_535),
            ("another one", vec![named(&[setting(3, 9)])], 65_535),
            ("zero", vec![named(&[setting(4, 0)])], 0),
            (
                "between others",
                vec![named(&[setting(3, 9), setting(4, 7), setting(5, 1)])],
                7,
            ),
            ("twice", vec![named(&[setting(4, 7), setting(4, 8)])], 8),
            (
                "in two frames",
                vec![named(&[setting(4, 7)]), named(&[setting(4, 1 << 30)])],
                1 << 30,
            ),
            // The engine ends the connection for these.
            ("too large", vec![named(&[setting(4, u32::MAX)])], u32::MAX),
            ("cut off", vec![frame(5, 4, 0), named(&[])], 65_535),
        ] {
            let bytes = [PREFACE.to_vec(), frames.concat()].concat();
            for size in [1, 2, 5, 6, 7, 9, bytes.len()] {
                let mut frames = Frames::new();
                bytes.chunks(size).for_each(|part| {
                    frames.read(part);
                });
                assert_eq!(frames.stream_window, window, "{name} in parts of {size}");
            }
        }
    }

    #[test]
    fn an_answer_has_room_only_in_both_windows() {
        const MOST: i64 = (1 << 31) - 1;
        // The window of a new stream, what the client added for all, what the engine got
        // with the answer, and its size.
        for (stream, added, given, size, expected) in [
            (65_535, 0, 0, 0, true),
            (65_535, 0, 65_535, 65_535, true),
            (65_535, 0, 65_535, 65_536, false),
            (65_535, 0, 65_536, 100, false),
            (65_535, 1, 65_536, 100, true),
            (0, 1 << 20, 1, 1, false),
            (1, 1 << 20, 1, 1, true),
            (u32::MAX, MOST, 65_535 + MOST, u64::from(u32::MAX), true),
            (u32::MAX, MOST, 65_536 + MOST, 1, false),
            (u32::MAX, i64::MAX / 2, i64::MAX, u64::MAX, false),
            (65_535, 0, -5, 1, true),
        ] {
            let mut requests = started(Instant::now());
            requests.frames.stream_window = stream;
            requests.frames.windows = added;
            requests.taking.given = given;
            let case = (stream, added, given, size);
            assert_eq!(requests.has_room(size), expected, "{case:?}");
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
        // An answer that costs nothing makes up for nothing, and costs no credit.
        let mut requests = started(now);
        for number in 1..=MOST_CANCELLED {
            assert_eq!(requests.credit, MOST_CANCELLED - number + 1);
            for event in [Opened, Refused, Opened, Refused, Opened, Cancelled] {
                apply(&mut requests, event, now);
            }
        }
        assert_eq!(requests.deadline(), Some(now));
        // Leaving one page is far from that.
        let mut requests = started(now);
        (0..MOST_OPEN).for_each(|_| requests.opened());
        (0..MOST_OPEN).for_each(|_| requests.ended(now, End::Cancelled, STREAM));
        assert_eq!(requests.deadline(), Some(now + SECOND * 60));
    }

    #[tokio::test]
    async fn no_order_of_events_leaves_a_connection_without_a_limit() {
        const EVENTS: [Event; 11] = [
            Halfway, Whole, Sent, Blocked, Opened, Answered, Refused, Cancelled, Leave, Kept, Left,
        ];
        let start = Instant::now();
        for number in 0..EVENTS.len().pow(5) {
            let mut requests = started(start);
            let mut rest = number;
            for _ in 0..5 {
                apply(&mut requests, EVENTS[rest % EVENTS.len()], start);
                rest /= EVENTS.len();
            }
            let waits = requests.taking.behind || requests.taking.forgotten > 0;
            assert_eq!(requests.deadline().is_none(), requests.is_open() && !waits);
            assert!(!waits || requests.deadline() <= Some(start + SOCKET_PATIENCE));
            assert!(waits || requests.deadline() <= Some(start + STREAM));
        }
    }
}
