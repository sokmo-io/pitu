//! The connection of a visitor over HTTP/1.1. [`http2`](crate::http2) has the other one.
//!
//! Pitu uses it with `visitor_engine = "pitu-http"`, and hyper is the default.
//! [RFC 0007] has the design.
//!
//! ```
//! use bytes::Bytes;
//! use http::{Request, Response};
//! use http_body_util::Full;
//! use pitu_http::request::Limits;
//! use pitu_http::visitor::{Connection, Error, Next, Upload};
//! use tokio::io::{AsyncRead, AsyncWrite};
//!
//! async fn serve<S: AsyncRead + AsyncWrite + Unpin>(io: S) -> Result<(), Error> {
//!     let mut connection = Connection::new(io, Limits::default());
//!     while let Some(head) = connection.head().await? {
//!         let hello = |_: Request<Upload>| async { Response::new(Full::<Bytes>::from("hello")) };
//!         if connection.answer(head, hello).await? != Next::Request {
//!             break;
//!         }
//!     }
//!     connection.close().await
//! }
//! ```
//!
//! Nothing here has a clock, as in the rest of the crate. The caller limits the time
//! of each step, and [`Connection::head`] can be dropped and asked for again without
//! losing a byte.
//!
//! [RFC 0007]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0007-http1-for-visitors.md

pub(crate) mod form;
mod incoming;
mod outgoing;
pub(crate) mod upload;

use std::error::Error as StdError;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker, ready};
use std::{fmt, io};

use bytes::{Buf, Bytes, BytesMut};
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::Body;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::request::{Head, Limits, Reader, status};
use crate::{Refusal, room};
use incoming::Incoming;
use outgoing::{Asked, Framing, Outgoing};
pub use upload::Upload;

/// The most bytes to read at once, and so the largest part of an upload.
const PART: usize = 64 * 1024;
/// How much of an upload that nobody wanted is read so that the connection can go
/// on. Only what is there already counts.
const UNWANTED: usize = 64 * 1024;
/// How much of an upload is read before the application asks for it. Without a look
/// at the stream nobody would notice that the visitor left.
const AHEAD: usize = 4 * 1024;
const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

/// Why a connection ended before its time.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A request breaks a rule. The visitor heard the status that belongs to it, or
    /// got the answer of the application.
    Refused(Refusal),
    /// The visitor left in the middle of a request or its answer.
    Left,
    /// The connection failed.
    Io(io::Error),
    /// The answer cannot be written without a second reading. Nothing was sent, so
    /// [`Connection::refuse`] can still say so.
    Answer(&'static str),
    /// The body of the answer failed, or is not as long as it announces.
    Body(Box<dyn StdError + Send + Sync>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "the request was refused: {refusal}"),
            Self::Left => f.write_str("the visitor left"),
            Self::Io(_) => f.write_str("the connection to the visitor failed"),
            Self::Answer(reason) => write!(f, "the answer is invalid: {reason}"),
            Self::Body(_) => f.write_str("the body of the answer failed"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            Self::Io(error) => Some(error),
            Self::Body(error) => Some(&**error),
            _ => None,
        }
    }
}

/// What a connection is good for after an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Another request.
    Request,
    /// Nothing but its end. See [`Connection::close`].
    Close,
    /// Another protocol. See [`Connection::into_tunnel`].
    Tunnel,
}

/// Tells a connection to end after what it is doing. Any thread can.
#[derive(Debug, Clone, Default)]
pub struct Goodbye(Arc<Mutex<Farewell>>);

#[derive(Debug, Default)]
struct Farewell {
    said: bool,
    /// The connection, while it waits for a request.
    waiting: Option<Waker>,
}

impl Goodbye {
    /// A quiet connection ends now. An answer whose head was not written yet says that
    /// it is the last one, and any other is followed by the end of the connection.
    pub fn say(&self) {
        let mut farewell = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        farewell.said = true;
        let waiting = farewell.waiting.take();
        drop(farewell);
        if let Some(waiting) = waiting {
            waiting.wake();
        }
    }

    fn is_said(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).said
    }

    pub(crate) fn poll_said(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut farewell = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if farewell.said {
            return Poll::Ready(());
        }
        let is_same = |old: &Waker| old.will_wake(cx.waker());
        if !farewell.waiting.as_ref().is_some_and(is_same) {
            farewell.waiting = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// A connection between two answers. It has no buffer of its own then.
#[derive(Debug)]
pub struct Connection<S> {
    io: S,
    limits: Limits,
    reader: Reader,
    /// Bytes from the visitor that nobody looked at yet.
    unread: BytesMut,
    goodbye: Goodbye,
    date: Option<fn() -> HeaderValue>,
    output: Output,
}

/// A final answer rules out another, even if the caller stops waiting for it.
#[derive(Debug)]
enum Output {
    Open,
    /// Bytes of `100 Continue` already accepted by the stream.
    Continue(usize),
    Writing(Box<Outgoing>, Option<Refusal>),
    Done(Option<Refusal>),
    /// The answer left. A new request may follow.
    Between,
}

impl Output {
    fn can_read(&self) -> bool {
        matches!(self, Self::Open | Self::Between)
    }

    fn rest_of_word(&self) -> &'static [u8] {
        match self {
            Self::Continue(sent) => &CONTINUE[*sent..],
            _ => b"",
        }
    }

    fn poll_continue<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), Error>> {
        let mut sent = match self {
            Self::Continue(sent) => *sent,
            _ => 0,
        };
        while sent < CONTINUE.len() {
            let written = Pin::new(&mut *io).poll_write(cx, &CONTINUE[sent..]);
            let written = ready!(written.map_err(Error::Io))?;
            if written == 0 {
                return Poll::Ready(Err(Error::Io(io::ErrorKind::WriteZero.into())));
            }
            sent += written;
            *self = Self::Continue(sent);
        }
        ready!(Pin::new(io).poll_flush(cx).map_err(Error::Io))?;
        *self = Self::Open;
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    /// Any stream of bytes will do.
    pub fn new(io: S, limits: Limits) -> Self {
        Self {
            io,
            limits,
            reader: Reader::default(),
            unread: BytesMut::new(),
            goodbye: Goodbye::default(),
            date: None,
            output: Output::Open,
        }
    }

    /// Put a Date header into each answer that the application does not see. The
    /// application adds its own, because only the caller has a clock.
    #[must_use]
    pub fn dated(mut self, date: fn() -> HeaderValue) -> Self {
        self.date = Some(date);
        self
    }

    /// Change the limits for the heads that follow.
    pub fn limit(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// See [`Goodbye`].
    pub fn goodbye(&self) -> Goodbye {
        self.goodbye.clone()
    }

    /// Whether no byte of the next request arrived and no write is pending.
    pub fn is_quiet(&self) -> bool {
        self.unread.is_empty() && !matches!(self.output, Output::Writing(..) | Output::Continue(_))
    }

    /// Wait for a reason to call [`head`](Self::head): a first byte, the end of the
    /// connection, or [`Goodbye`]. Whatever [`limit`](Self::limit) says after this
    /// counts for the request that begins.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the connection failed.
    pub async fn arrival(&mut self) -> Result<(), Error> {
        if !self.output.can_read() {
            return self.finish_output().await;
        }
        poll_fn(|cx| {
            if self.unread.is_empty() && self.poll_fill(cx)?.is_pending() {
                return self.goodbye.poll_said(cx).map(Ok);
            }
            if !self.unread.is_empty() {
                self.output = Output::Open;
            }
            Poll::Ready(Ok(()))
        })
        .await
    }

    /// Wait for the next request. `None` means that the visitor is done, or that
    /// [`Goodbye`] was said and no byte of a request is there.
    ///
    /// If the wait stops during a refusal, the next call finishes it and
    /// returns the original error without reading another request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Refused`] after the visitor heard about it. Every error is
    /// the end of the connection, and [`close`](Self::close) lets the visitor hear it.
    pub async fn head(&mut self) -> Result<Option<Head>, Error> {
        self.head_with_events(|_| None).await
    }

    /// Like [`Self::head`], also reporting a refused request before its answer leaves. So
    /// each one is reported once, whatever becomes of the answer. The caller can give the
    /// whole answer, and without one it has no body.
    ///
    /// # Errors
    ///
    /// The same as [`Self::head`].
    pub async fn head_with_events(
        &mut self,
        refused: impl FnOnce(Refusal) -> Option<Response<Bytes>>,
    ) -> Result<Option<Head>, Error> {
        if self.output.can_read() {
            self.output = Output::Open;
            match poll_fn(|cx| self.poll_head(cx)).await {
                Err(Error::Refused(refusal)) => {
                    if let Some(status) = status(refusal) {
                        self.start_refusal(status, Some(refusal), refused(refusal));
                    } else {
                        self.output = Output::Done(Some(refusal));
                    }
                }
                result => return result,
            }
        }
        self.finish_output().await?;
        match self.output {
            Output::Done(Some(refusal)) => Err(Error::Refused(refusal)),
            _ => Ok(None),
        }
    }

    /// Give a short answer that is the last one. If an answer has begun, only
    /// finish the bytes already on their way. A retry keeps the original status.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the connection failed.
    pub async fn refuse(&mut self, status: StatusCode) -> Result<(), Error> {
        if matches!(self.output, Output::Open | Output::Continue(_)) {
            self.start_refusal(status, None, None);
        }
        self.finish_output().await
    }

    fn start_refusal(
        &mut self,
        status: StatusCode,
        reason: Option<Refusal>,
        words: Option<Response<Bytes>>,
    ) {
        let date = self.date.map(|date| date());
        let mut outgoing = match words {
            Some(words) => Outgoing::worded(words, date, self.reader.is_head),
            None => Outgoing::refuse(status, date),
        };
        outgoing.follow(self.output.rest_of_word());
        self.output = Output::Writing(Box::new(outgoing), reason);
    }

    async fn finish_output(&mut self) -> Result<(), Error> {
        poll_fn(|cx| self.poll_finish_output(cx)).await
    }

    fn poll_finish_output(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let (result, reason) = match &mut self.output {
            Output::Writing(outgoing, reason) => {
                (ready!(outgoing.poll_write(&mut self.io, cx)), *reason)
            }
            Output::Continue(_) => (ready!(self.output.poll_continue(&mut self.io, cx)), None),
            _ => return Poll::Ready(Ok(())),
        };
        self.output = Output::Done(reason);
        Poll::Ready(result)
    }

    fn poll_head(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Head>, Error>> {
        loop {
            if !self.unread.is_empty() {
                let head = self.reader.read(&mut self.unread, &self.limits);
                if let Some(head) = head.map_err(Error::Refused)? {
                    self.forget_empty();
                    return Poll::Ready(Ok(Some(head)));
                }
            }
            let Poll::Ready(read) = self.poll_fill(cx)? else {
                // What arrived in time still gets its answer.
                if self.unread.is_empty() {
                    ready!(self.goodbye.poll_said(cx));
                    return Poll::Ready(Ok(None));
                }
                return Poll::Pending;
            };
            if read == 0 {
                let nothing = self.unread.is_empty();
                return Poll::Ready(if nothing { Ok(None) } else { Err(Error::Left) });
            }
        }
    }

    /// Read what is there behind the bytes that nobody looked at yet.
    fn poll_fill(&mut self, cx: &mut Context<'_>) -> Poll<Result<usize, Error>> {
        self.poll_fill_up_to(cx, PART)
    }

    fn poll_fill_up_to(&mut self, cx: &mut Context<'_>, most: usize) -> Poll<Result<usize, Error>> {
        let unread = &mut self.unread;
        let read = room::poll_read(&mut self.io, cx, most, |bytes| {
            unread.extend_from_slice(bytes);
            bytes.len()
        });
        read.map_err(Error::Io)
    }

    /// Let the application answer this request, and write what it says. All of it
    /// happens in the task that polls this.
    ///
    /// The answer may start before the upload ends, and even end before it. The
    /// application stops the upload when it drops it. The body of the answer is dropped
    /// when its last part was taken, and not when the visitor has it.
    ///
    /// Dropping this wait also drops the application and the body. Once the answer
    /// starts, [`close`](Self::close) can still send the bytes already queued.
    ///
    /// # Errors
    ///
    /// Every error is the end of the connection.
    pub async fn answer<A, F, B>(&mut self, head: Head, application: A) -> Result<Next, Error>
    where
        A: FnOnce(Request<Upload>) -> F,
        F: Future<Output = Response<B>>,
        B: Body<Data = Bytes>,
        B::Error: Into<Box<dyn StdError + Send + Sync>>,
    {
        if !self.output.can_read() {
            self.finish_output().await?;
            return Ok(Next::Close);
        }
        let asked = Asked::new(&head);
        let (mut incoming, upload) = Incoming::new(head.framing, head.expects_continue);
        let request = head.request.map(|()| upload);
        let (mut keep, upgrade) = (head.keep, head.upgrade);
        let response = {
            let mut answer = pin!(application(request));
            poll_fn(|cx| {
                loop {
                    if let Poll::Ready(response) = answer.as_mut().poll(cx) {
                        return Poll::Ready(Ok(response));
                    }
                    ready!(self.poll_upload(cx, &mut incoming))?;
                }
            })
            .await?
        };
        // A visitor who never hears the word to go on may send its body or not.
        let certain = incoming.end_word(&self.output);
        keep = keep && certain && !incoming.is_broken();
        keep = keep && !self.goodbye.is_said();
        let (parts, body) = response.into_parts();
        let (mut outgoing, stays) = Outgoing::new(&parts, body.size_hint().exact(), &asked, keep)?;
        // A header can hold all that was read from the application with it.
        drop(parts);
        let is_tunnel = outgoing.framing() == Framing::Tunnel;
        if is_tunnel && !(upgrade && incoming.is_end()) {
            return Err(Error::Answer(
                "nobody asked to switch, or the request goes on",
            ));
        }
        outgoing.follow(self.output.rest_of_word());
        self.output = Output::Done(None);
        self.write(outgoing, pin!(Some(body)), &mut incoming)
            .await?;
        if is_tunnel {
            return Ok(Next::Tunnel);
        }
        if certain {
            poll_fn(|cx| self.poll_rest(cx, &mut incoming)).await?;
        }
        let ended = stays && poll_fn(|cx| Poll::Ready(self.skip(cx, &mut incoming))).await;
        Ok(if ended && !self.goodbye.is_said() {
            self.output = Output::Between;
            Next::Request
        } else {
            Next::Close
        })
    }

    async fn write<B>(
        &mut self,
        outgoing: Outgoing,
        mut body: Pin<&mut Option<B>>,
        incoming: &mut Incoming,
    ) -> Result<(), Error>
    where
        B: Body<Data = Bytes>,
        B::Error: Into<Box<dyn StdError + Send + Sync>>,
    {
        let mut failed = None;
        let mut writing = Writing {
            connection: self,
            outgoing,
        };
        let result = poll_fn(|cx| {
            let Writing {
                connection,
                outgoing,
            } = &mut writing;
            loop {
                let mut waits = false;
                while failed.is_none() && outgoing.has_room() {
                    let Some(open) = body.as_mut().as_pin_mut() else {
                        break;
                    };
                    let Poll::Ready(frame) = open.poll_frame(cx) else {
                        waits = true;
                        break;
                    };
                    let added = match frame {
                        None => outgoing.end(),
                        // Trailers are dropped, as in the other direction.
                        Some(Ok(frame)) => match frame.into_data() {
                            Ok(data) => {
                                let is_last = Option::as_ref(&body).is_some_and(B::is_end_stream);
                                outgoing.add(data, is_last)
                            }
                            Err(_) => Ok(()),
                        },
                        Some(Err(error)) => Err(Error::Body(error.into())),
                    };
                    // What came before still leaves.
                    failed = added.err();
                }
                if outgoing.is_complete() {
                    // A slow visitor must not hold up whoever made it.
                    body.set(None);
                }
                let written = outgoing.poll_write(&mut connection.io, cx)?;
                if written.is_ready() {
                    if failed.is_some() || outgoing.is_end() {
                        return Poll::Ready(failed.take().map_or(Ok(()), Err));
                    }
                    if !waits {
                        continue;
                    }
                }
                // The upload can go on beside the answer.
                ready!(connection.poll_upload(cx, incoming))?;
            }
        })
        .await;
        if result.is_err() {
            // A failed write must not be tried again as if the caller had cancelled it.
            writing.outgoing.discard();
        }
        result
    }

    /// Bring the upload one step further. It is only read when the application asks
    /// for more. Without an upload this notices that the visitor leaves.
    fn poll_upload(
        &mut self,
        cx: &mut Context<'_>,
        incoming: &mut Incoming,
    ) -> Poll<Result<(), Error>> {
        if incoming.is_end() {
            // The start of the next request says that the visitor is still there.
            if self.unread.is_empty() && ready!(self.poll_fill(cx))? == 0 {
                return Poll::Ready(Err(Error::Left));
            }
            return Poll::Pending;
        }
        if incoming.poll_wanted(cx).is_pending() {
            // A little of what is there, and no more until somebody wants it.
            while !incoming.is_broken()
                && (self.unread.len() < AHEAD || incoming.is_rest(self.unread.len()))
            {
                if ready!(self.poll_fill_up_to(cx, AHEAD))? == 0 {
                    return Poll::Ready(Err(Error::Left));
                }
            }
            return Poll::Pending;
        }
        if self.unread.is_empty() {
            ready!(incoming.poll_word(&mut self.io, &mut self.output, cx))
                .inspect_err(|_| self.output = Output::Done(None))?;
        } else {
            self.take_unread(incoming);
            return Poll::Ready(Ok(()));
        }
        let unread = &mut self.unread;
        let read = room::poll_read(&mut self.io, cx, PART, |bytes| {
            let left = incoming.take(bytes);
            unread.extend_from_slice(&bytes[bytes.len() - left..]);
            !bytes.is_empty()
        });
        let more = ready!(read.map_err(Error::Io))?;
        Poll::Ready(if more { Ok(()) } else { Err(Error::Left) })
    }

    /// The application can have answered already and still read the upload. Ready when
    /// it has all of it or wants no more.
    fn poll_rest(
        &mut self,
        cx: &mut Context<'_>,
        incoming: &mut Incoming,
    ) -> Poll<Result<(), Error>> {
        while !incoming.is_end() && incoming.poll_unwanted(cx).is_pending() {
            ready!(self.poll_upload(cx, incoming))?;
        }
        Poll::Ready(Ok(()))
    }

    /// Whether the request is over, if need be without the rest of an upload that
    /// nobody wanted.
    fn skip(&mut self, cx: &mut Context<'_>, incoming: &mut Incoming) -> bool {
        incoming.stop();
        let mut skipped = 0;
        while !incoming.is_end() && !incoming.is_broken() && skipped < UNWANTED {
            if self.unread.is_empty() && !matches!(self.poll_fill(cx), Poll::Ready(Ok(1..))) {
                return false;
            }
            skipped += self.take_unread(incoming);
        }
        incoming.is_end()
    }

    /// Returns how many bytes belonged to the upload.
    fn take_unread(&mut self, incoming: &mut Incoming) -> usize {
        let before = self.unread.len();
        if !incoming.take_from(&mut self.unread) {
            let left = incoming.take(&self.unread);
            self.unread.advance(before - left);
        }
        let taken = before - self.unread.len();
        self.forget_empty();
        taken
    }

    /// What was read before holds this memory, and a quiet connection would do so too.
    fn forget_empty(&mut self) {
        if self.unread.is_empty() {
            self.unread = BytesMut::new();
        }
    }

    /// Drain the visitor while finishing any pending write. See RFC 9112, section
    /// 9.6: bytes that nobody read would make the system take the answer back.
    ///
    /// This waits until the visitor is done too, so it needs a limit on time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the connection failed.
    pub async fn close(mut self) -> Result<(), Error> {
        let mut shut = false;
        let mut drained = None;
        poll_fn(|cx| {
            if !shut && self.poll_finish_output(cx)?.is_ready() {
                shut = Pin::new(&mut self.io)
                    .poll_shutdown(cx)
                    .map_err(Error::Io)?
                    .is_ready();
            }
            // The visitor may wait for its whole upload to leave before reading.
            if drained.is_none() {
                if let Poll::Ready(result) = self.poll_drain(cx) {
                    drained = Some(result);
                }
            }
            // A visitor who can no longer be read may still hear the rest.
            if !shut || drained.is_none() {
                return Poll::Pending;
            }
            Poll::Ready(drained.take().unwrap_or(Ok(())))
        })
        .await
    }

    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        // Not without a pause, or a fast visitor would hold up its core.
        for _ in 0..16 {
            let read = room::poll_read(&mut self.io, cx, PART, <[u8]>::len);
            if ready!(read.map_err(Error::Io))? == 0 {
                return Poll::Ready(Ok(()));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// The stream, and what the visitor sent behind its last request. After a 101 both
    /// belong to the other protocol.
    pub fn into_tunnel(self) -> (S, Bytes) {
        (self.io, self.unread.freeze())
    }
}

/// Keep the usual answer on the stack. Only a cancelled write needs a box.
struct Writing<'a, S> {
    connection: &'a mut Connection<S>,
    outgoing: Outgoing,
}

impl<S> Drop for Writing<'_, S> {
    fn drop(&mut self) {
        if let Some(rest) = self.outgoing.take_pending() {
            self.connection.output = Output::Writing(Box::new(rest), None);
        }
    }
}
