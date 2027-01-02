//! One request and its answer.

use std::error::Error as StdError;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Bytes, BytesMut};
use http::request::Parts;
use http::{Method, Request, Response, StatusCode};
use http_body::{Body, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::answer::{self, Asked, Framing, Head};
use crate::chunked::Chunks;
use crate::connection::is_quiet;
use crate::outgoing::Outgoing;
use crate::{Connection, Error, Refusal, Settings, room};

/// How many steps the request may take before it is the turn of the answer.
/// Otherwise a fast upload would keep an early answer waiting.
const STEPS: usize = 32;

/// Which side has to act for the request to move on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The application has to take the next part of the request.
    Sending,
    /// The body of the request has to deliver its next part.
    Receiving,
    /// The application has the whole request, or takes no more of it.
    Sent,
}

/// What comes next from the application.
#[derive(Debug)]
enum Reading {
    Head,
    Length(u64),
    Chunks(Chunks),
    /// Everything until the application closes the connection.
    Rest,
    /// The answer was read to its end.
    Done,
    Tunnel,
    Failed,
}

/// A request on its way, and its answer. Dropping it closes the connection.
///
/// First ask for the [`head`](Self::head), and then for the body with
/// [`data`](Self::data) or as a [`Body`]. Both also send the request, so an
/// application can answer while the request is still going out.
///
/// An application can finish its answer before the request ends. Then either drop
/// the exchange, or let the rest go out with [`upload`](Self::upload). The same
/// function keeps the request going while nobody has room for the answer. An
/// application may wait for the one before it goes on with the other.
#[derive(Debug)]
pub struct Exchange<S, B> {
    io: S,
    settings: Settings,
    asked: Asked,
    /// The request, until its first byte left.
    unsent: Option<Parts>,
    outgoing: Outgoing<B>,
    reader: answer::Reader,
    reading: Reading,
    /// Bytes of interim answers.
    interim: usize,
    /// Bytes from the application that nobody looked at yet.
    unread: BytesMut,
    /// Nothing speaks against another request so far. The start of an answer ends
    /// this if the request was still on its way.
    reusable: bool,
}

impl<S, B> Exchange<S, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    pub(crate) fn new(io: S, request: Request<B>, settings: Settings) -> Result<Self, Error> {
        let (mut parts, body) = request.into_parts();
        let outgoing = Outgoing::new(&mut parts, body)?;
        let asked = Asked::new(&parts.method, &parts.headers);
        // Whatever the application makes of an upgrade, this was the last request.
        let reusable = asked.protocols.is_empty() && !answer::has_option(&parts.headers, "close");
        Ok(Self {
            io,
            settings,
            asked,
            unsent: Some(parts),
            outgoing,
            reader: answer::Reader::default(),
            reading: Reading::Head,
            interim: 0,
            unread: BytesMut::new(),
            reusable,
        })
    }

    /// Send the request and wait for the head of its answer. Interim answers are
    /// dropped, except 101. After that, use [`into_tunnel`](Self::into_tunnel).
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub async fn head(&mut self) -> Result<Response<()>, Error> {
        poll_fn(|cx| self.poll_head(cx)).await
    }

    /// [`head`](Self::head) for a caller that polls.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub fn poll_head(&mut self, cx: &mut Context<'_>) -> Poll<Result<Response<()>, Error>> {
        if !matches!(self.reading, Reading::Head) {
            return Poll::Ready(Err(Error::OutOfTurn));
        }
        let head = ready!(self.poll_answer(cx));
        Poll::Ready(head.map_err(|error| self.fail(error)))
    }

    /// The next part of the answer's body, or `None` after the last one.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange, and `None` follows it.
    pub async fn data(&mut self) -> Option<Result<Bytes, Error>> {
        poll_fn(|cx| self.poll_data(cx)).await
    }

    /// [`data`](Self::data) for a caller that polls. The application is not read
    /// any further until then.
    pub fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Error>>> {
        match self.reading {
            Reading::Head => return Poll::Ready(Some(Err(Error::OutOfTurn))),
            Reading::Done | Reading::Tunnel | Reading::Failed => return Poll::Ready(None),
            Reading::Length(_) | Reading::Chunks(_) | Reading::Rest => {}
        }
        let part = ready!(self.poll_part(cx));
        Poll::Ready(part.map_err(|error| self.fail(error)).transpose())
    }

    /// Read at most this many bytes at once from now on. It replaces
    /// [`Settings::part_bytes`], and so a part never waits for a reader with less room.
    pub fn limit_parts(&mut self, bytes: usize) {
        self.settings.part_bytes = bytes;
    }

    /// Send the rest of the request without a look at the answer.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub async fn upload(&mut self) -> Result<(), Error> {
        poll_fn(|cx| self.poll_upload(cx)).await
    }

    /// [`upload`](Self::upload) for a caller that polls.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub fn poll_upload(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if matches!(self.reading, Reading::Failed) {
            return Poll::Ready(Err(Error::OutOfTurn));
        }
        let sent = ready!(self.poll_send(cx));
        Poll::Ready(sent.map_err(|error| self.fail(error)))
    }

    /// Which side has to act. A caller can use it to pick a limit on time.
    pub fn stage(&self) -> Stage {
        if self.outgoing.is_finished() {
            Stage::Sent
        } else if self.outgoing.is_blocked() {
            Stage::Sending
        } else {
            Stage::Receiving
        }
    }

    /// How many bytes of the request the application's socket took so far, with the head.
    /// While they grow, an application that is slow is not one that stopped.
    pub fn sent_bytes(&self) -> u64 {
        self.outgoing.sent()
    }

    /// On a previously used connection, keep the encoded head of a bodyless
    /// GET or HEAD until the first answer byte. Call before sending, only
    /// if the original request had no transfer coding or upgrade.
    pub fn keep_head(&mut self) {
        if self.asked.protocols.is_empty()
            && self
                .unsent
                .as_ref()
                .is_some_and(|p| matches!(p.method, Method::GET | Method::HEAD))
        {
            self.outgoing.keep_head();
        }
    }

    /// If the whole head left before a close or reset without an answer,
    /// release the socket and return a one-shot sender for a new connection.
    /// The caller keeps the original deadline. See [`Self::keep_head`].
    pub fn into_repeat(mut self) -> Option<impl FnOnce(Connection<S>) -> Self> {
        if !matches!(self.reading, Reading::Failed) || !self.outgoing.rewind() {
            return None;
        }
        drop(self.io);
        Some(move |connection: Connection<S>| Self {
            io: connection.io,
            reading: Reading::Head,
            ..self
        })
    }

    /// The request, if nothing of it left. Send it only
    /// with [`Connection::send`]: its extensions hold what its body gave already.
    pub fn into_request(self) -> Option<Request<B>> {
        let mut parts = self.unsent?;
        let (body, taken) = self.outgoing.into_body()?;
        parts.extensions.insert(taken);
        Some(Request::from_parts(parts, body))
    }

    /// The connection, if another request can use it.
    ///
    /// The whole request was sent before the answer began, the whole answer was
    /// read, nothing follows it, and both sides want to go on. An answer that came
    /// early is no exception: an application that did not wait for a body may take
    /// the rest of it for the next request.
    pub fn into_connection(self) -> Option<Connection<S>> {
        let done = matches!(self.reading, Reading::Done);
        (done && self.reusable).then(|| Connection::new(self.io))
    }

    /// The socket after a 101, and what the application sent on it already.
    pub fn into_tunnel(self) -> Option<(S, Bytes)> {
        matches!(self.reading, Reading::Tunnel).then(|| (self.io, self.unread.freeze()))
    }

    fn fail(&mut self, error: Error) -> Error {
        if !matches!(error, Error::Closed)
            && !matches!(&error, Error::Io(e) if e.kind() == std::io::ErrorKind::ConnectionReset)
        {
            self.outgoing.forget_head();
        }
        self.reading = Reading::Failed;
        self.outgoing.give_up();
        self.unread = BytesMut::new();
        error
    }

    /// Send as much of the request as the application takes. It is ready when
    /// nothing is left to send.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        for _ in 0..STEPS {
            if self.outgoing.is_finished() {
                return Poll::Ready(Ok(()));
            }
            if !self.outgoing.is_blocked() {
                ready!(self.outgoing.poll_parts(cx))?;
                continue;
            }
            // Right before the first byte, and again in every poll until it left.
            // tokio reports nothing on a socket once a task had its share of time,
            // but then it does not take the byte either.
            if self.sent_bytes() == 0 {
                if !is_quiet(&mut self.io, cx) {
                    return Poll::Ready(Err(Error::Unsent));
                }
                self.outgoing.join_head(cx);
            }
            match ready!(self.outgoing.poll_write(&mut self.io, cx)) {
                Ok(()) => self.unsent = None,
                Err(_) if self.sent_bytes() == 0 => return Poll::Ready(Err(Error::Unsent)),
                Err(error) => {
                    if !matches!(
                        error.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ) {
                        self.outgoing.forget_head();
                    }
                    // It can have answered before it closed. A stopped upload
                    // already rules out reuse in begin, but only on this socket.
                    self.outgoing.stop();
                }
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<Result<Response<()>, Error>> {
        if let Poll::Ready(sent) = self.poll_send(cx) {
            sent?;
        }
        loop {
            let before = self.unread.len();
            let head = self
                .reader
                .read(&mut self.unread, &self.asked, &self.settings)?;
            if let Some(head) = head {
                self.reusable &= head.keep;
                let status = head.response.status();
                if !status.is_informational() || status == StatusCode::SWITCHING_PROTOCOLS {
                    return Poll::Ready(self.begin(head));
                }
                self.interim += before - self.unread.len();
                if self.interim > self.settings.head_bytes {
                    return Poll::Ready(Err(Refusal::HeadTooLarge.into()));
                }
                continue;
            }
            let unread = &mut self.unread;
            let arrived = room::poll_read(&mut self.io, cx, self.settings.part_bytes, |bytes| {
                unread.extend_from_slice(bytes);
                bytes.len()
            });
            match ready!(arrived) {
                Ok(1..) => self.outgoing.forget_head(),
                _ if !self.unread.is_empty() || self.interim != 0 => {
                    return Poll::Ready(Err(Error::Cut));
                }
                Ok(0) => return Poll::Ready(Err(Error::Closed)),
                Err(error) => return Poll::Ready(Err(Error::Io(error))),
            }
        }
    }

    /// Get ready for the body.
    fn begin(&mut self, head: Head) -> Result<Response<()>, Error> {
        let sent = self.outgoing.is_sent();
        self.reusable &= sent;
        self.reading = match head.framing {
            // What follows the request would reach the other protocol.
            Framing::Tunnel if !sent => return Err(Refusal::Upgrade.into()),
            Framing::Tunnel => Reading::Tunnel,
            Framing::Empty | Framing::Length(0) => Reading::Done,
            Framing::Length(length) => Reading::Length(length),
            Framing::Chunked => Reading::Chunks(Chunks::default()),
            Framing::Close => Reading::Rest,
        };
        if matches!(self.reading, Reading::Done) {
            self.reusable &= self.unread.is_empty();
            self.unread = BytesMut::new();
        }
        Ok(head.response)
    }

    fn poll_part(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        if let Poll::Ready(sent) = self.poll_send(cx) {
            sent?;
        }
        loop {
            let reading = &mut self.reading;
            let (part, over) = if self.unread.is_empty() {
                let most = self.settings.part_bytes;
                let read = room::poll_read(&mut self.io, cx, most, |bytes| {
                    reading.read(bytes, Bytes::copy_from_slice)
                });
                ready!(read).map_err(Error::Io)??
            } else {
                let bytes = std::mem::take(&mut self.unread).freeze();
                reading.read(&bytes, |piece| bytes.slice_ref(piece))?
            };
            self.reusable &= !over;
            if !part.is_empty() {
                return Poll::Ready(Ok(Some(part)));
            }
            if matches!(self.reading, Reading::Done) {
                return Poll::Ready(Ok(None));
            }
        }
    }
}

impl Reading {
    /// Take the body out of `bytes`, which are empty at the end of the connection.
    /// Also returns whether something follows the body.
    fn read(&mut self, bytes: &[u8], own: impl Fn(&[u8]) -> Bytes) -> Result<(Bytes, bool), Error> {
        if bytes.is_empty() && !matches!(self, Self::Rest) {
            return Err(Error::Cut);
        }
        match self {
            Self::Length(left) => {
                let most = usize::try_from(*left).unwrap_or(usize::MAX);
                let (piece, rest) = bytes.split_at(bytes.len().min(most));
                *left -= piece.len() as u64;
                if *left == 0 {
                    *self = Self::Done;
                }
                Ok((own(piece), !rest.is_empty()))
            }
            Self::Chunks(chunks) => {
                let mut rest = bytes;
                let first = chunks.next(&mut rest)?.unwrap_or_default();
                let mut joined = BytesMut::new();
                while let Some(piece) = chunks.next(&mut rest)? {
                    if joined.is_empty() {
                        joined.reserve(first.len() + piece.len() + rest.len());
                        joined.extend_from_slice(first);
                    }
                    joined.extend_from_slice(piece);
                }
                if chunks.is_end() {
                    *self = Self::Done;
                }
                let part = if joined.is_empty() {
                    own(first)
                } else {
                    joined.freeze()
                };
                Ok((part, !rest.is_empty()))
            }
            Self::Rest => {
                if bytes.is_empty() {
                    *self = Self::Done;
                }
                Ok((own(bytes), false))
            }
            Self::Head | Self::Done | Self::Tunnel | Self::Failed => Err(Error::OutOfTurn),
        }
    }
}

impl<S, B> Body for Exchange<S, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let part = ready!(self.get_mut().poll_data(cx));
        Poll::Ready(part.map(|part| part.map(Frame::data)))
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.reading, Reading::Done | Reading::Tunnel)
    }

    fn size_hint(&self) -> SizeHint {
        match self.reading {
            Reading::Done | Reading::Tunnel => SizeHint::with_exact(0),
            Reading::Length(left) => SizeHint::with_exact(left),
            _ => SizeHint::default(),
        }
    }
}
