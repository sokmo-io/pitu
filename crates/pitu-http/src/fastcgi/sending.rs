//! A request on its way to PHP-FPM.

use std::error::Error as StdError;
use std::io::{self, ErrorKind, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use http_body::Body;
use tokio::io::AsyncWrite;

use super::{MOST, Params, STDIN, header};
use crate::Error;

/// The empty record that ends a body.
const LAST: &[u8] = &header(STDIN, 0);

/// The records that go out next, and the body that delivers the rest.
#[derive(Debug)]
pub(super) struct Sending<B> {
    /// The names and values, or the start of a record.
    framing: Vec<u8>,
    /// How much of `framing` left.
    written: usize,
    /// The content of a record.
    content: Bytes,
    /// The end of the body, after its last byte.
    tail: &'static [u8],
    /// What arrived and is in no record yet.
    ready: Bytes,
    body: Option<B>,
    /// Bytes of the body that are in no record yet.
    left: u64,
    /// The sending side of the connection is closed, or nothing more is sent.
    closed: bool,
    /// All bytes that the socket took so far.
    sent: u64,
}

impl<B> Sending<B> {
    /// Write everything that is there into the first records, so that they leave together.
    pub fn new(params: Params, ready: Bytes, body: Option<B>, length: u64) -> Result<Self, Error> {
        let is_there = u64::try_from(ready.len()).unwrap_or(u64::MAX);
        if is_there > length || (body.is_none() && is_there < length) {
            return Err(Error::UploadLength);
        }
        let mut sending = Self {
            framing: params.finish(),
            written: 0,
            content: Bytes::new(),
            tail: b"",
            ready,
            body,
            left: length,
            closed: false,
            sent: 0,
        };
        sending.fill();
        Ok(sending)
    }

    /// Put what arrived into the next record.
    fn fill(&mut self) {
        self.content = self.ready.split_to(self.ready.len().min(MOST));
        if !self.content.is_empty() {
            let start = header(STDIN, self.content.len());
            self.framing.extend_from_slice(&start);
            // What arrives is never more than what is left.
            self.left -= u64::try_from(self.content.len()).unwrap_or(self.left);
        }
        if self.left == 0 {
            self.tail = LAST;
            self.body = None;
        }
    }

    pub fn has_bytes(&self) -> bool {
        self.written < self.framing.len() || !self.content.is_empty() || !self.tail.is_empty()
    }

    /// Not all of the body has arrived.
    pub fn is_uploading(&self) -> bool {
        self.body.is_some()
    }

    /// PHP-FPM has the whole request, or gets no more of it.
    pub fn is_finished(&self) -> bool {
        self.closed
    }

    /// How many bytes left so far.
    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// Send nothing more.
    pub fn stop(&mut self) {
        self.give_up();
        self.closed = true;
    }

    /// Send nothing more, and close the sending side with the next step.
    pub fn give_up(&mut self) {
        self.framing = Vec::new();
        self.written = 0;
        self.content = Bytes::new();
        self.tail = b"";
        self.ready = Bytes::new();
        self.body = None;
        self.left = 0;
    }

    /// The body as it came, with what arrived of it, if no byte of the request left.
    pub fn into_body(self) -> Option<(Bytes, Option<B>)> {
        (self.sent == 0).then_some(())?;
        // `fill` took one from the front of the other.
        let ready = [self.content, self.ready].concat();
        Some((ready.into(), self.body))
    }

    fn poll_write<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        // A socket without vectored writes takes the first one that is not empty.
        let slices = [
            IoSlice::new(&self.framing[self.written..]),
            IoSlice::new(&self.content),
            IoSlice::new(self.tail),
        ];
        let taken = ready!(Pin::new(io).poll_write_vectored(cx, &slices))?;
        if taken == 0 {
            return Poll::Ready(Err(ErrorKind::WriteZero.into()));
        }
        self.sent = self.sent.saturating_add(taken as u64);
        let framing = taken.min(self.framing.len() - self.written);
        self.written += framing;
        let content = (taken - framing).min(self.content.len());
        self.content.advance(content);
        if self.content.is_empty() {
            // An empty part still holds its memory, and an answer can go on for hours.
            self.content = Bytes::new();
        }
        let tail = (taken - framing - content).min(self.tail.len());
        self.tail = &self.tail[tail..];
        if self.written == self.framing.len() {
            // The next one is only the start of a record.
            self.framing.clear();
            self.framing.shrink_to(32);
            self.written = 0;
        }
        Poll::Ready(Ok(()))
    }
}

impl<B> Sending<B>
where
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    /// Do the next step. An error of the socket is inside the other one.
    pub fn poll_step<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<Result<io::Result<()>, Error>> {
        if self.has_bytes() {
            return self.poll_write(io, cx).map(Ok);
        }
        if self.left > 0 {
            if self.ready.is_empty() {
                self.ready = ready!(self.poll_body(cx))?;
            }
            self.fill();
            return Poll::Ready(Ok(Ok(())));
        }
        // With this PHP goes on at once after its answer. Otherwise it waits until the whole
        // connection is closed.
        let closed = ready!(Pin::new(io).poll_shutdown(cx));
        self.closed = true;
        Poll::Ready(Ok(closed))
    }

    /// The next part of the body. It ends exactly where the length says.
    fn poll_body(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bytes, Error>> {
        let Some(body) = &mut self.body else {
            return Poll::Ready(Err(Error::UploadLength));
        };
        let part = match ready!(Pin::new(body).poll_frame(cx)) {
            Some(Ok(frame)) => frame.into_data().unwrap_or_default(),
            Some(Err(error)) => return Poll::Ready(Err(Error::Upload(error.into()))),
            None => return Poll::Ready(Err(Error::UploadLength)),
        };
        if u64::try_from(part.len()).is_ok_and(|size| size <= self.left) {
            Poll::Ready(Ok(part))
        } else {
            Poll::Ready(Err(Error::UploadLength))
        }
    }
}
