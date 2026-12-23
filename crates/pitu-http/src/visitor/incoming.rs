//! Reads the body of a request from the connection.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Bytes, BytesMut};
use tokio::io::AsyncWrite;

use super::Error;
use super::upload::{End, Feed, Upload};
use crate::request::{Body, Framing};

const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

/// `100 Continue`, without which the visitor may never send its body.
#[derive(Debug, Clone, Copy)]
enum Word {
    /// Nobody waits for it, or it left.
    Done,
    Owed,
    /// What is left to write of it. The stream may still hold the rest.
    Leaving(&'static [u8]),
}

/// What is left of a request.
#[derive(Debug)]
pub(super) struct Incoming {
    body: Body,
    /// `None` when nobody gets another part.
    feed: Option<Feed>,
    word: Word,
    broken: bool,
}

impl Incoming {
    pub(super) fn new(framing: Framing, expects_continue: bool) -> (Self, Upload) {
        let length = match framing {
            Framing::Empty => Some(0),
            Framing::Length(length) => Some(length),
            Framing::Chunked => None,
        };
        let (upload, feed) = Upload::new(length);
        let incoming = Self {
            body: Body::new(framing),
            feed,
            word: if expects_continue {
                Word::Owed
            } else {
                Word::Done
            },
            broken: false,
        };
        (incoming, upload)
    }

    /// Every byte of the request was read.
    pub(super) fn is_end(&self) -> bool {
        self.body.is_end()
    }

    pub(super) fn is_broken(&self) -> bool {
        self.broken
    }

    /// Whether this many bytes are all that is missing.
    pub(super) fn is_rest(&self, bytes: usize) -> bool {
        matches!(self.body, Body::Length(left) if left == bytes as u64)
    }

    /// Wait until nobody reads the upload any more.
    pub(super) fn poll_unwanted(&self, cx: &mut Context<'_>) -> Poll<()> {
        let feed = self.feed.as_ref().filter(|_| !self.broken);
        feed.map_or(Poll::Ready(()), |feed| feed.poll_dropped(cx))
    }

    /// The answer begins, and nothing may come between its bytes. Returns what is left
    /// of a word that began, or `None` if the visitor never hears it.
    pub(super) fn end_word(&mut self) -> Option<&'static [u8]> {
        match std::mem::replace(&mut self.word, Word::Done) {
            Word::Done => Some(b""),
            Word::Leaving(rest) if rest.len() < CONTINUE.len() => Some(rest),
            Word::Owed | Word::Leaving(_) => None,
        }
    }

    /// Wait until the application wants a part and has room for it.
    pub(super) fn poll_wanted(&self, cx: &mut Context<'_>) -> Poll<()> {
        let feed = self.feed.as_ref().filter(|_| !self.broken);
        feed.map_or(Poll::Pending, |feed| feed.poll_wanted(cx))
    }

    /// Say `100 Continue` if the visitor waits for it.
    pub(super) fn poll_word<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), Error>> {
        if matches!(self.word, Word::Owed) {
            self.word = Word::Leaving(CONTINUE);
        }
        while let Word::Leaving(rest) = &mut self.word {
            if rest.is_empty() {
                ready!(Pin::new(&mut *io).poll_flush(cx).map_err(Error::Io))?;
                self.word = Word::Done;
                break;
            }
            let written = Pin::new(&mut *io).poll_write(cx, rest);
            let written = ready!(written.map_err(Error::Io))?;
            if written == 0 {
                return Poll::Ready(Err(Error::Io(io::ErrorKind::WriteZero.into())));
            }
            *rest = &rest[written..];
        }
        Poll::Ready(Ok(()))
    }

    /// Take what belongs to the body from the start of `bytes`, and hand it over. An
    /// empty slice means that the visitor left. Returns how many bytes are left.
    pub(super) fn take(&mut self, bytes: &[u8]) -> usize {
        self.word = Word::Done;
        let mut rest = bytes;
        let mut part = BytesMut::new();
        let end = loop {
            match self.body.next(&mut rest) {
                Ok(Some(piece)) if part.is_empty() && rest.is_empty() => {
                    part = BytesMut::from(piece);
                }
                Ok(Some(piece)) => {
                    // At most as much as was read, so one allocation is enough.
                    part.reserve(piece.len() + rest.len());
                    part.extend_from_slice(piece);
                }
                Ok(None) if self.body.is_end() => break Some(End::Whole),
                Ok(None) if bytes.is_empty() => break Some(End::Left),
                Ok(None) => break None,
                Err(refusal) => {
                    self.broken = true;
                    part.clear();
                    break Some(End::Refused(refusal));
                }
            }
        };
        self.hand_over(part.freeze(), end);
        rest.len()
    }

    /// The same without a copy, for a body with a length.
    pub(super) fn take_from(&mut self, bytes: &mut BytesMut) -> bool {
        let Body::Length(left) = &mut self.body else {
            return false;
        };
        let most = usize::try_from(*left).unwrap_or(usize::MAX);
        let part = bytes.split_to(bytes.len().min(most)).freeze();
        *left -= part.len() as u64;
        let end = (*left == 0).then_some(End::Whole);
        self.word = Word::Done;
        self.hand_over(part, end);
        true
    }

    fn hand_over(&self, part: Bytes, end: Option<End>) {
        if let Some(feed) = &self.feed {
            feed.give(part, end);
        }
    }

    /// Nobody gets another part, also when somebody still holds the upload.
    pub(super) fn stop(&mut self) {
        self.feed = None;
    }
}
