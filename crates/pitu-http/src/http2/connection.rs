//! The connection of a visitor over HTTP/2.
//!
//! One task runs it with all of its requests. [`Connection::poll`] takes turns: read
//! what arrived, start and continue requests, and write what they have. `incoming` has
//! the frames that arrive, and `outgoing` those that leave.

mod incoming;
mod outgoing;

use std::error::Error as StdError;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::Body;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

use super::credit::{Credit, Frames, RESETS, SMALL_FRAME};
use super::error::{Error, Limit};
use super::frame::{Code, MOST_31_BITS, Reader, Setting, kind, write};
use super::hpack::{Decoder, Encoder};
use super::news::{From, News, SLOTS};
use super::output::Output;
use super::streams::{MOST_OPEN, Stream, Streams, UPLOAD, UPLOADS, USUAL_WINDOW};
use super::work::{Answer, Head, Incoming, Read, Supply, Tell, Why, Work};
use crate::patience::{Longest, Patience};
use crate::visitor::{Goodbye, Upload};
use crate::{Refusal, room};
use incoming::Block;

/// What kept a new request from reaching the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unserved {
    /// The connection already has the maximum number of open streams.
    Streams,
    /// The outstanding request heads would take too much memory.
    Headers,
    /// The request breaks this rule.
    Rule(Refusal),
}

/// Hears about each request that the application does not see.
type Refused<'a> = &'a dyn Fn(Unserved) -> Option<Response<Bytes>>;

/// After this many bytes that one poll wrote, other connections of the core go first.
const TURN: usize = 64 * 1024;
/// The same for what one poll reads while the connection is open. The last read has room for
/// two [`RECORD`]s, so it is less than 288 KiB. With only a [`TURN`], several uploads on one
/// connection each wait for more turns, and one in a hundred takes much longer (issue 213).
const READ_TURN: usize = 4 * TURN;
/// The most bytes in one TLS record. One read can complete two of them, because the start
/// of the first can be there already. To cut one would cost another read for its rest.
const RECORD: usize = 16 * 1024;
/// The most reads of one poll. tokio lets a task do only so much, and tells every socket
/// after that to come again at once.
const READS: usize = 16;
/// The most rounds of one poll. Reads leave half of them for the work that they brought.
/// Without it the next poll would read more before the application took the last bytes and
/// before answered requests made room for new ones.
const ROUNDS: usize = 2 * READS;
/// While this many bytes of control frames wait, nothing is read. So a visitor who
/// takes no answers cannot make the queue grow.
const MOST_CONTROL: usize = 4 * 1024;
/// A `DATA` frame below this is a small one. It is work, and brings little.
const SMALL: usize = 256;
/// How long a visitor has to answer the first `GOAWAY`, so that no request on its way
/// is lost.
const ROUND_TRIP: Duration = Duration::from_secs(1);
/// How long a connection waits at its end for the visitor to close it too. Closing at
/// once could take the last frames back. See RFC 9112, section 9.6.
const LINGER: Duration = Duration::from_secs(5);

/// Goes with the first `GOAWAY`.
const GOODBYE: [u8; 8] = *b"goodbye!";

/// Which deadline stopped work, reported before the affected answers are dropped.
pub enum Deadline<'a, B> {
    /// Only this answer ran out of time.
    Stream(&'a B),
    /// The connection ran out of time. No single answer can be blamed.
    Connection,
}

/// What a connection allows. The other limits are the same for everybody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes in the headers of a request after unpacking, by the count of
    /// [`fields::Limits`](crate::fields::Limits). Packed they may have twice as many.
    pub head_bytes: usize,
    /// The time for a head, or any other frame but `DATA`, from its first byte.
    pub head_time: Duration,
    /// How long a connection may be open without a request.
    pub idle_time: Duration,
    /// How long the application waits for an upload that stands still, before it has to
    /// bring 500 bytes a second. Then the request is reset. `None` leaves that to an
    /// application that watches its uploads itself and wants to answer.
    pub upload_grace: Option<Duration>,
    /// How long bytes may wait for a visitor who takes less than
    /// [`ENOUGH`](crate::patience::ENOUGH) of them.
    pub patience: Longest,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head_bytes: 32 * 1024,
            head_time: Duration::from_secs(10),
            idle_time: Duration::from_secs(60),
            upload_grace: Some(Duration::from_secs(20)),
            patience: Longest::default(),
        }
    }
}

impl Limits {
    /// When to reset a request if nothing happens before that. An answer and an upload
    /// can wait at the same time.
    fn of_stream<W>(&self, stream: &Stream<W>) -> Option<Instant> {
        let pace = self.upload_grace;
        let pace = pace.and_then(|grace| stream.pace.deadline(grace));
        let patience = stream.patience.deadline(self.patience.window);
        let others = [patience, stream.quiet.deadline()];
        others.into_iter().flatten().chain(pace).min()
    }
}

/// Where a connection is on the way to its end.
#[derive(Debug)]
enum Stage {
    Open,
    /// The visitor was asked to go, and may not know it yet.
    Asked(Instant),
    /// The visitor knows the last request that gets an answer.
    Last,
    /// Nothing but the last frames is left.
    Ending {
        /// How long this side waits for the visitor to close too.
        until: Instant,
        error: Option<Error>,
        is_shut: bool,
    },
}

/// When something with a limit on its time began.
#[derive(Debug, Clone, Copy)]
struct Began {
    at: Instant,
    /// The limit is still the one of something earlier.
    is_new: bool,
}

/// A connection over HTTP/2 with the requests that are open on it.
///
/// `S` is any stream of bytes. `A` makes a future `F` of each request, and its answer
/// has the body `B`.
#[derive(Debug)]
pub struct Connection<S, A, F, B> {
    io: S,
    application: A,
    limits: Limits,
    date: Option<fn() -> HeaderValue>,
    quiet_time: Option<fn(&B) -> Duration>,
    is_refusal: Option<fn(&B) -> bool>,
    tell: Option<Tell<B>>,
    /// Tells an answer that all of it was read. Then it stays until its last byte left.
    read: Option<Read<B>>,
    /// Those whose last bytes are in the output, with their streams.
    kept: Vec<(u32, Pin<Box<B>>)>,
    /// Says how many bytes left, if a write of `io` does not, and the last answer.
    left: Option<fn(&S) -> Option<u64>>,
    was_left: u64,
    goodbye: Goodbye,
    stage: Stage,
    /// The visitor sent `GOAWAY`.
    is_left: bool,

    /// The first frame can follow.
    is_started: bool,
    reader: Reader,
    decoder: Decoder,
    /// The start of a frame whose rest did not arrive.
    unread: Vec<u8>,
    block: Option<Block>,

    encoder: Encoder,
    output: Output,
    /// The turns that the answers had until now.
    turns: u64,
    /// Those that began while the connection had no window. See [`is_fair`](super::priority::is_fair).
    shut_turns: u8,
    /// The visitor said something about priorities.
    has_priorities: bool,

    streams: Streams<Work<F, B>>,
    /// The memory of all requests that wait for an answer.
    head_bytes: usize,
    news: Arc<News>,
    /// Two for each slot, made when somebody needs them.
    wakers: Vec<Option<Waker>>,

    resets: Credit,
    /// The price of a request that its visitor ends early. See [`Self::shared`].
    early: u8,
    frames: Frames,
    /// Since when a frame or a header block is not complete.
    halfway: Option<Began>,
    /// Since when no request is open.
    quiet: Began,
    /// The window of the connection holds up the answers.
    window: Patience,
    /// The socket does.
    socket: Patience,
}

impl<S, A, F, B> Connection<S, A, F, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    A: FnMut(Request<Upload>) -> F,
    F: Future<Output = Response<B>>,
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    /// Start a connection, whose visitor has to start with the preface of HTTP/2.
    pub fn new(io: S, limits: Limits, now: Instant, application: A) -> Self {
        let mut output = Output::default();
        const { assert!(MOST_OPEN <= SLOTS) };
        let most_open = u32::try_from(MOST_OPEN).unwrap_or(u32::MAX);
        let head_bytes = u32::try_from(limits.head_bytes).unwrap_or(u32::MAX);
        let settings = [
            Setting::MaxConcurrentStreams(most_open),
            Setting::InitialWindowSize(UPLOAD),
            Setting::MaxHeaderListSize(head_bytes),
            Setting::NoRfc7540Priorities(true),
        ];
        write::settings(&mut output.control, &settings);
        output.open_window(UPLOADS - USUAL_WINDOW);
        Self {
            io,
            application,
            limits,
            date: None,
            quiet_time: None,
            is_refusal: None,
            tell: None,
            read: None,
            kept: Vec::new(),
            left: None,
            was_left: 0,
            goodbye: Goodbye::default(),
            stage: Stage::Open,
            is_left: false,
            is_started: false,
            reader: Reader::new(limits.head_bytes.saturating_mul(2)),
            decoder: Decoder::default(),
            unread: Vec::new(),
            block: None,
            encoder: Encoder::default(),
            output,
            turns: 0,
            shut_turns: 0,
            has_priorities: false,
            streams: Streams::new(),
            head_bytes: 0,
            news: Arc::default(),
            wakers: Vec::new(),
            resets: Credit::new(RESETS),
            early: 1,
            frames: Frames::new(now),
            halfway: None,
            quiet: Began {
                at: now,
                is_new: false,
            },
            window: Patience::default(),
            socket: Patience::default(),
        }
    }

    /// Put a Date header into each answer that the application does not see. The
    /// application adds its own, because only the caller has a clock.
    #[must_use]
    pub fn dated(mut self, date: fn() -> HeaderValue) -> Self {
        self.date = Some(date);
        self
    }

    /// Ask each answer how long nothing of it may move, whoever is the reason. Then its
    /// request is reset. Bytes of the request that still arrive count too.
    #[must_use]
    pub fn limited(mut self, quiet_time: fn(&B) -> Duration) -> Self {
        self.quiet_time = Some(quiet_time);
        self
    }

    /// Ask each answer whether the caller refused the request. Such an answer does not make up
    /// for a request that the visitor dropped, because the visitor gets it for nothing.
    #[must_use]
    pub fn refusing(mut self, is_refusal: fn(&B) -> bool) -> Self {
        self.is_refusal = Some(is_refusal);
        self
    }

    /// Say that a proxy opened the connection, with requests of many visitors. Then a request
    /// that ends early does not count towards the end of the connection, or one visitor could
    /// end it for all. The caller has to count those, because only the caller knows whose they
    /// are. What breaks the rules of the protocol still counts, because that is the proxy.
    #[must_use]
    pub fn shared(mut self, is_shared: bool) -> Self {
        self.early = u8::from(!is_shared);
        self
    }

    /// Tell each answer how many bytes can leave now, right before it is asked for a part.
    /// One that reads no more than that keeps the rest of itself in the socket of the
    /// application, and not in memory. More is no mistake, and waits here.
    #[must_use]
    pub fn telling(mut self, tell: fn(Pin<&mut B>, usize)) -> Self {
        self.tell = Some(tell);
        self
    }

    /// Keep each answer until its last byte left or its request ended, for a caller who counts
    /// what is open. `read` tells it before that when nobody asks it for more, and why, so that
    /// a slow visitor does not hold up whoever made it. Without this, the answer is dropped
    /// then.
    #[must_use]
    pub fn keeping(mut self, read: fn(Pin<&mut B>, Why)) -> Self {
        self.read = Some(read);
        self
    }

    /// Ask `left` for all bytes that left the socket until now. TLS takes bytes that wait
    /// there for a visitor who is behind, and a write does not tell when they leave.
    #[must_use]
    pub fn leaving(mut self, left: fn(&S) -> Option<u64>) -> Self {
        self.left = Some(left);
        self
    }

    /// Tells the connection to take no more requests, and to end after those that are
    /// open. The visitor can repeat every other one elsewhere.
    pub fn goodbye(&self) -> Goodbye {
        self.goodbye.clone()
    }

    /// Do what can be done now. Ready when the connection is over.
    ///
    /// The caller also has to come back at the [`deadline`](Self::deadline).
    ///
    /// # Errors
    ///
    /// Returns why the connection ended before its time. The visitor heard about it,
    /// unless it left.
    pub fn poll(&mut self, cx: &mut Context<'_>, now: Instant) -> Poll<Result<(), Error>> {
        self.poll_with_deadlines(cx, now, |_| {})
    }

    /// Like [`Self::poll`], reporting stream and connection deadlines before
    /// dropping the affected answers.
    ///
    /// # Errors
    ///
    /// The same as [`Self::poll`].
    pub fn poll_with_deadlines(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        expired: impl FnMut(Deadline<'_, B>),
    ) -> Poll<Result<(), Error>> {
        self.poll_with_events(cx, now, expired, |_| None)
    }

    /// Like [`Self::poll_with_deadlines`], also reporting refused requests
    /// before spending reset credit, even when the reset ends the connection.
    /// The caller can give the whole answer to one that breaks a rule. Without that it
    /// has no body, and most of them are reset without an answer.
    ///
    /// # Errors
    ///
    /// The same as [`Self::poll`].
    pub fn poll_with_events(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        expired: impl FnMut(Deadline<'_, B>),
        refused: impl Fn(Unserved) -> Option<Response<Bytes>>,
    ) -> Poll<Result<(), Error>> {
        self.news.begin(cx.waker());
        let result = self.turn(cx, now, expired, &refused);
        if result.is_pending() {
            self.look_at_time(now);
            self.forget_unused();
        }
        // Nobody woke the task for what came during the turn.
        if self.news.end() && result.is_pending() {
            cx.waker().wake_by_ref();
        }
        result
    }

    fn turn(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        mut expired: impl FnMut(Deadline<'_, B>),
        refused: Refused<'_>,
    ) -> Poll<Result<(), Error>> {
        if matches!(self.stage, Stage::Open) && self.goodbye.poll_said(cx).is_ready() {
            self.leave(now);
        }
        if let Err(error) = self.end_what_is_late(now, |body| expired(Deadline::Stream(body))) {
            expired(Deadline::Connection);
            self.fail(error, now);
        }
        let room = self.upload_room();
        let (mut read, mut written) = (0, 0);
        let (mut can_read, mut can_write) = (true, true);
        for round in 1..=ROUNDS {
            if matches!(self.stage, Stage::Ending { .. }) {
                // Calls for requests that are gone would wake the task forever.
                let _ = self.news.take();
                return self.poll_end(cx, now);
            }
            let mut is_moving = false;
            let may_read = read < READ_TURN && round <= READS;
            if can_read && may_read && self.output.control.len() < MOST_CONTROL {
                match self.poll_read(cx, now, (READ_TURN - read).clamp(2 * RECORD, TURN), refused) {
                    Poll::Ready(Ok(0)) => return Poll::Ready(self.left()),
                    Poll::Ready(Err(error)) => return Poll::Ready(self.broken(error)),
                    Poll::Ready(Ok(bytes)) => {
                        read += bytes;
                        // TLS gives one record at a time, and the next one can be there
                        // too. Work and writes for each of them would cost more than the
                        // bytes. Nothing waits for a visitor here: a read that finds
                        // nothing ends this, and so does the last read.
                        continue;
                    }
                    Poll::Pending => can_read = false,
                }
            }
            is_moving |= self.work(now);
            // The turn ends before the bytes do. If the first uploads of a burst got their
            // windows now, the last ones would fall behind them by a turn, and wait for
            // more of them each time (issue 213).
            let held = if can_read && !may_read && self.can_hold_windows(room) {
                self.output.control.len()
            } else {
                0
            };
            if can_write && written < TURN && held == 0 {
                let before = written;
                can_write = match self.poll_write(cx, now, &mut written) {
                    Poll::Ready(Err(error)) => return Poll::Ready(self.broken(error)),
                    sent => sent.is_ready(),
                };
                is_moving |= written > before;
            }
            self.go_on_with_the_end(now);
            // A frame added since, such as GOAWAY, must leave even with held windows.
            is_moving |= can_write && written < TURN && self.output.control.len() > held;
            let is_ending = matches!(self.stage, Stage::Ending { .. });
            if !is_moving && !is_ending && !self.news.is_there() {
                if can_read && !may_read || written >= TURN {
                    break;
                }
                return Poll::Pending;
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// The visitor closed its side.
    fn left(&self) -> Result<(), Error> {
        if self.streams.is_empty() && self.unread.is_empty() && self.block.is_none() {
            Ok(())
        } else {
            Err(Error::Left)
        }
    }

    /// The socket failed.
    fn broken(&self, error: io::Error) -> Result<(), Error> {
        // A visitor may close at once when it hears the goodbye, or says its own.
        let is_at_end = self.is_left || !matches!(self.stage, Stage::Open);
        if is_at_end && self.streams.is_empty() {
            Ok(())
        } else {
            Err(Error::Io(error))
        }
    }

    /// Go on with the requests that have news. Returns whether one of them did.
    fn work(&mut self, now: Instant) -> bool {
        let calls = self.news.take();
        let (mut index, mut is_moving) = (0, false);
        while index < self.streams.len() {
            let slot = self.streams[index].slot;
            self.streams[index].work.is_awake |= calls.has(slot, From::Answer);
            is_moving |= self.poll_answer(index, now);
            is_moving |= self.poll_upload(index, calls.has(slot, From::Upload));
            // Without an end of its own, the number of the next stream is its place.
            if self.is_over(index) {
                self.finish(index, now);
            } else {
                index += 1;
            }
        }
        is_moving
    }

    /// Ask the application for the head of its answer.
    fn poll_answer(&mut self, index: usize, now: Instant) -> bool {
        let stream = &mut self.streams[index];
        let Answer::Waiting(future, method) = &mut stream.work.answer else {
            return false;
        };
        if !std::mem::take(&mut stream.work.is_awake) {
            return false;
        }
        let waker = waker(&mut self.wakers, &self.news, stream.slot, From::Answer);
        let answer = future.as_mut().poll(&mut Context::from_waker(waker));
        let Poll::Ready(answer) = answer else {
            return false;
        };
        let limit = self.quiet_time.map(|limit| limit(answer.body()));
        stream.quiet.start(limit, now);
        let is_refusal = self.is_refusal.is_some_and(|ask| ask(answer.body()));
        let head = Head::new(answer, method, self.read);
        // Whoever gave an answer that cannot leave, the visitor gets one of this engine.
        stream.work.is_refusal = is_refusal || head.is_err();
        let date = || self.date.map(|date| date());
        let head = head.unwrap_or_else(|body| Head {
            body,
            ..Head::refuse(StatusCode::BAD_GATEWAY, date())
        });
        stream.work.answer = Answer::Head(Box::new(head));
        stream.work.is_awake = true;
        self.head_bytes -= std::mem::take(&mut stream.work.head_bytes);
        true
    }

    /// Every part of the stream did what it had to.
    fn is_over(&self, index: usize) -> bool {
        let work = &self.streams[index].work;
        // Somebody can read the upload after the answer left.
        let upload = work.upload.as_ref();
        matches!(work.answer, Answer::Done) && upload.is_none_or(Incoming::is_complete)
    }

    /// End a stream whose answer left.
    fn finish(&mut self, index: usize, now: Instant) {
        let stream = &self.streams[index];
        if stream.is_arriving {
            // Nobody wants the rest of the request. See RFC 9113, section 8.1.
            write::reset(&mut self.output.control, stream.id, Code::NoError);
        }
        if let Some(upload) = &stream.work.upload {
            self.frames.earn(upload.held().small_frames * SMALL_FRAME);
        }
        self.forget(index, now);
    }

    /// End a stream before its time. Its answer can be in the output while its upload goes on.
    fn close(&mut self, index: usize, now: Instant) {
        let id = self.streams[index].id;
        self.kept.retain(|(stream, _)| *stream != id);
        self.forget(index, now);
    }

    /// Forget a stream, and stop the work for it.
    fn forget(&mut self, index: usize, now: Instant) {
        let stream = self.streams.close(index);
        self.head_bytes -= stream.work.head_bytes;
        let held = stream
            .work
            .upload
            .as_ref()
            .map_or(0, |upload| upload.held().bytes);
        self.open_window(held);
        if self.streams.is_empty() {
            self.quiet = Began {
                at: now,
                is_new: true,
            };
        }
    }

    /// Ask the visitor to take its next requests elsewhere.
    ///
    /// A single `GOAWAY` would name a last request while others are on their way. See
    /// RFC 9113, section 6.8.
    fn leave(&mut self, now: Instant) {
        write::goaway(&mut self.output.control, MOST_31_BITS, Code::NoError);
        write::ping(&mut self.output.control, GOODBYE);
        self.stage = Stage::Asked(now);
    }

    /// Tell the visitor which request is the last one.
    fn name_the_last(&mut self) {
        let last = self.streams.finish();
        write::goaway(&mut self.output.control, last, Code::NoError);
        self.stage = Stage::Last;
    }

    /// Stop everything because of an error.
    fn fail(&mut self, error: Error, now: Instant) {
        let last = self.streams.finish();
        while !self.streams.is_empty() {
            self.close(self.streams.len() - 1, now);
        }
        write::goaway(&mut self.output.control, last, error.code());
        self.end(Some(error), now);
    }

    fn end(&mut self, error: Option<Error>, now: Instant) {
        // While the visitor sends, the system could take back what it did not read yet.
        let is_sending =
            self.halfway.is_some() || !self.unread.is_empty() || self.reader.is_in_data();
        let patience = if is_sending || error.is_some() {
            LINGER
        } else {
            ROUND_TRIP
        };
        self.stage = Stage::Ending {
            until: now + patience,
            error,
            is_shut: false,
        };
    }

    fn go_on_with_the_end(&mut self, now: Instant) {
        if self.is_left && self.streams.is_empty() && matches!(self.stage, Stage::Open) {
            self.name_the_last();
        }
        let is_last = matches!(self.stage, Stage::Last);
        if is_last && self.streams.is_empty() && self.output.is_empty() {
            self.end(None, now);
        }
    }

    /// Send the last frames, close this side and wait for the other one.
    fn poll_end(&mut self, cx: &mut Context<'_>, now: Instant) -> Poll<Result<(), Error>> {
        let Stage::Ending {
            until,
            error,
            is_shut,
        } = &mut self.stage
        else {
            return Poll::Pending;
        };
        let (io, output) = (&mut self.io, &mut self.output);
        let is_late = now >= *until;
        let ended = if is_late {
            Poll::Ready(Ok(()))
        } else {
            poll_last(io, output, &mut self.kept, is_shut, cx)
        };
        // The connection is over already, so an error here changes nothing.
        let _ = ready!(ended);
        Poll::Ready(error.take().map_or(Ok(()), Err))
    }

    /// Give a head or another frame that began since the last call its limit in place of
    /// [`Limits::head_time`]. Without one, nobody asks for the `limit`. Call this between
    /// [`poll`](Self::poll) and [`deadline`](Self::deadline).
    pub fn limit_head(&mut self, limit: impl FnOnce() -> Duration) {
        if let Some(began) = self.halfway.as_mut().filter(|began| began.is_new) {
            began.is_new = false;
            self.limits.head_time = limit();
        }
    }

    /// Give the time without a request its limit in place of [`Limits::idle_time`], if the
    /// last open one ended since the last call. Otherwise nobody asks for the `limit`. Call
    /// this together with [`limit_head`](Self::limit_head).
    pub fn limit_quiet(&mut self, limit: impl FnOnce() -> Duration) {
        if self.quiet.is_new && self.streams.is_empty() {
            self.quiet.is_new = false;
            self.limits.idle_time = limit();
        }
    }

    /// The visitor may send no part of any upload, because this side holds as much as it
    /// can for one connection. That lasts until the visitor could know that it is over.
    pub fn is_full(&self) -> bool {
        self.upload_room() == 0
    }

    /// Only bytes charged to the connection can shrink the window the visitor knows about.
    fn upload_room(&self) -> u32 {
        self.streams
            .receiving
            .room()
            .saturating_sub(self.output.untold())
    }

    /// Whether it is certain that a request follows. The type of a frame is known before
    /// the rest of its start.
    fn is_in_head(&self) -> bool {
        let kind = self.unread.get(3).filter(|_| self.is_started);
        self.block.is_some() || kind == Some(&kind::HEADERS)
    }

    /// When a connection without a request ends. A head that began has its own limit.
    fn idle_deadline(&self) -> Option<Instant> {
        let is_idle = self.streams.is_empty() && !self.is_in_head();
        is_idle.then(|| self.quiet.at + self.limits.idle_time)
    }

    /// When to poll again if nothing happens before that. `None` means that all open
    /// requests wait for the application, which has limits of its own.
    pub fn deadline(&self) -> Option<Instant> {
        let of_stage = match self.stage {
            Stage::Ending { until, .. } => return Some(until),
            Stage::Asked(since) => Some(since + ROUND_TRIP),
            Stage::Open => self.idle_deadline(),
            Stage::Last => None,
        };
        let of_streams = self
            .streams
            .iter()
            .filter_map(|stream| self.limits.of_stream(stream));
        let of_connection = [
            of_stage,
            self.halfway.map(|began| began.at + self.limits.head_time),
            self.window.deadline(self.limits.patience.window),
            self.socket.deadline(self.limits.patience.socket),
        ];
        of_streams.chain(of_connection.into_iter().flatten()).min()
    }

    fn end_what_is_late(&mut self, now: Instant, mut expired: impl FnMut(&B)) -> Result<(), Error> {
        if matches!(self.stage, Stage::Ending { .. }) {
            return Ok(());
        }
        let is_late = |deadline: Option<Instant>| deadline.is_some_and(|at| at <= now);
        let head = self.halfway.map(|began| began.at + self.limits.head_time);
        if is_late(head) {
            return Err(Error::Limit(Limit::Head));
        }
        let longest = self.limits.patience;
        if is_late(self.window.deadline(longest.window))
            || is_late(self.socket.deadline(longest.socket))
        {
            return Err(Error::Limit(Limit::Patience));
        }
        let late = self.streams.iter();
        let late = late.filter(|stream| is_late(self.limits.of_stream(stream)));
        let late = late.map(|stream| (stream.id, waits_for_visitor(stream)));
        let late: Vec<(u32, bool)> = late.collect();
        for (id, is_visitor) in late {
            // An application that is quiet costs the visitor nothing.
            let price = u32::from(is_visitor) * u32::from(self.early);
            self.expired(id, is_visitor, &mut expired);
            self.give_up(id, Code::Cancel, price, now)?;
        }
        match self.stage {
            Stage::Asked(since) if now >= since + ROUND_TRIP => self.name_the_last(),
            Stage::Open if is_late(self.idle_deadline()) => self.leave(now),
            _ => {}
        }
        Ok(())
    }

    fn expired(&mut self, id: u32, is_visitor: bool, expired: impl FnOnce(&B)) {
        let Some(index) = self.streams.find(id) else {
            return;
        };
        let body = match &mut self.streams[index].work.answer {
            Answer::Head(head) => head.body.as_mut(),
            Answer::Body(body) => Some(body),
            Answer::Waiting(..) | Answer::Done => None,
        };
        if let Some(body) = body {
            body.expired(expired, self.read.filter(|_| !is_visitor));
        }
    }

    /// Reset an open stream. The price is 0 if its visitor is not the reason.
    fn give_up(&mut self, id: u32, code: Code, price: u32, now: Instant) -> Result<(), Error> {
        write::reset(&mut self.output.control, id, code);
        if let Some(index) = self.streams.find(id) {
            self.close(index, now);
        }
        let spent = self.resets.spend(price);
        spent.map_err(|_| Error::Limit(Limit::Resets))
    }

    /// Find out who holds up what, at the end of a turn.
    fn look_at_time(&mut self, now: Instant) {
        if matches!(self.stage, Stage::Ending { .. }) {
            return;
        }
        let has_window = self.streams.sending.room() > 0;
        let may_send = !self.is_full();
        // No window can open before the visitor has what waits in the socket.
        let is_blocked = self.output.is_blocked();
        // Somebody who may send has to wait for the window of the connection.
        let is_shut = !has_window
            && (self.streams.iter())
                .any(|one| one.sending.room() > 0 && one.work.supply() == Supply::Ready);
        let mut waits = false;
        for stream in self.streams.iter_mut() {
            let supply = stream.work.supply();
            waits |= supply != Supply::Empty;
            match supply {
                Supply::Empty => stream.patience.end(),
                // With room of its own it only waits for its turn.
                _ if stream.sending.room() > 0 => stream.patience.pause(now),
                // The output is full. That neither buys time nor proves that bytes wait.
                Supply::Unpolled => {}
                Supply::Ready if is_blocked || is_shut => stream.patience.hold(now),
                Supply::Ready => stream.patience.wait(now),
            }
            let is_wanted = stream.work.upload.as_ref().is_some_and(Incoming::is_hungry);
            if is_wanted && stream.is_arriving && stream.receiving.is_open() && may_send {
                stream.pace.wait(now);
            } else {
                stream.pace.pause(now);
            }
        }
        if is_shut && !is_blocked {
            self.window.wait(now);
        } else if waits {
            self.window.pause(now);
        } else {
            self.window.end();
        }
        if is_blocked {
            self.socket.wait(now);
        } else {
            self.socket.end();
        }
    }

    /// A quiet connection keeps its header tables and nothing else.
    fn forget_unused(&mut self) {
        if self.streams.is_empty() {
            self.wakers = Vec::new();
            if self.kept.is_empty() {
                self.kept = Vec::new();
            }
        }
        self.streams.forget_unused();
        if self.output.control.is_empty() {
            self.output.control = Vec::new();
        }
    }

    /// The bytes that the connection has on the heap. What belongs to the application,
    /// the parts of answers and the heads of requests are not in it.
    pub fn memory(&self) -> usize {
        let uploads = self
            .streams
            .iter()
            .filter_map(|one| one.work.upload.as_ref());
        let block = self.block.as_ref().map_or(0, Block::memory);
        let tables = self.decoder.memory() + self.encoder.memory();
        let wakers = self.wakers.capacity() * size_of::<Option<Waker>>();
        let kept = self.kept.capacity() * size_of::<(u32, Pin<Box<B>>)>();
        uploads.map(Incoming::memory).sum::<usize>()
            + self.streams.memory()
            + self.unread.capacity()
            + self.output.memory()
            + block
            + tables
            + wakers
            + kept
    }

    /// How many requests are open.
    pub fn open(&self) -> usize {
        self.streams.len()
    }
}

/// Whether the visitor can make the stream go on: it takes no more of the answer, or sends
/// nothing of an upload that somebody wants. Else only the application can.
fn waits_for_visitor<F, B>(stream: &Stream<Work<F, B>>) -> bool {
    let work = &stream.work;
    matches!(work.answer, Answer::Head(_))
        || work.supply() != Supply::Empty
        || stream.pace.is_waiting()
}

/// The waker for a slot. It stays when the next stream gets the slot, which only means
/// that somebody looks at that one once too often.
fn waker<'a>(
    wakers: &'a mut Vec<Option<Waker>>,
    news: &Arc<News>,
    slot: usize,
    from: From,
) -> &'a Waker {
    let place = 2 * slot + from as usize;
    if wakers.len() <= place {
        wakers.resize(place + 1, None);
    }
    wakers[place].get_or_insert_with(|| news.waker(slot, from))
}

fn poll_last<S: AsyncRead + AsyncWrite + Unpin, K>(
    io: &mut S,
    output: &mut Output,
    kept: &mut Vec<K>,
    is_shut: &mut bool,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    if !*is_shut {
        ready!(output.poll_rest(io, cx, &mut 0))?;
        // All answers left, and what follows is about the connection.
        kept.clear();
        let batch = output.batch();
        ready!(output.poll_batch(batch, io, cx, &mut 0))?;
        ready!(Pin::new(&mut *io).poll_shutdown(cx))?;
        *is_shut = true;
    }
    room::lend(|room| {
        // Not without a pause, or a fast visitor would hold up its core.
        for _ in 0..READS {
            let mut buffer = ReadBuf::new(room);
            ready!(Pin::new(&mut *io).poll_read(cx, &mut buffer))?;
            if buffer.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
}
