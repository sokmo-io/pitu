//! The answer on its way to the visitor.

use std::io::{self, ErrorKind, IoSlice, Write};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use http::header;
use http::response::Parts;
use http::{HeaderValue, Method, Response, StatusCode, Version};
use tokio::io::AsyncWrite;

use super::Error;
use super::form::{Extent, Form};
use crate::answer::Reason;
use crate::lines::has_option;
use crate::request::Head;

/// Parts up to this size are copied behind each other, so that they leave in one
/// write. A larger one leaves from where it is.
const SMALL: usize = 4 * 1024;
/// With this many bytes a write is worth it, even if more could join them.
const ENOUGH: usize = 16 * 1024;
/// Room for the head of a usual answer.
const HEAD: usize = 512;
const LAST_CHUNK: &[u8] = b"0\r\n\r\n";
const CHUNK_END: &[u8] = b"\r\n";
const CHUNK_END_AND_LAST: &[u8] = b"\r\n0\r\n\r\n";

/// What the request says about the form of its answer.
#[derive(Debug)]
pub(super) struct Asked {
    method: Method,
    /// HTTP/1.0, which has no chunks.
    old: bool,
}

impl Asked {
    pub(super) fn new(head: &Head) -> Self {
        Self {
            method: head.request.method().clone(),
            old: head.request.version() == Version::HTTP_10,
        }
    }
}

/// How the visitor sees where the answer ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Framing {
    /// There is no body, whatever the headers say.
    Empty,
    /// So many bytes are left.
    Length(u64),
    Chunked,
    /// The end of the connection.
    Close,
    /// Another protocol begins.
    Tunnel,
}

/// Bytes on their way: `head`, then `part`, then `tail`.
#[derive(Debug)]
pub(super) struct Outgoing {
    head: Vec<u8>,
    written: usize,
    part: Bytes,
    tail: &'static [u8],
    framing: Framing,
    ended: bool,
    unflushed: bool,
}

impl Outgoing {
    /// The short answer to a request that was refused.
    pub(super) fn refuse(status: StatusCode, date: Option<HeaderValue>) -> Self {
        let mut outgoing = Self::with(Framing::Empty);
        outgoing.ended = true;
        status_line(&mut outgoing.head, status, None);
        if let Some(date) = date {
            line(&mut outgoing.head, "date", date.as_bytes());
        }
        let rest = b"connection: close\r\ncontent-length: 0\r\n\r\n";
        outgoing.head.extend_from_slice(rest);
        outgoing
    }

    /// The same with the words of the caller, which do not follow a HEAD.
    pub(super) fn worded(
        answer: Response<Bytes>,
        date: Option<HeaderValue>,
        is_head: bool,
    ) -> Self {
        let (mut parts, text) = answer.into_parts();
        if let Some(date) = date.clone() {
            parts.headers.entry(header::DATE).or_insert(date);
        }
        let method = if is_head { Method::HEAD } else { Method::GET };
        let asked = Asked { method, old: false };
        let made = Self::new(&parts, Some(text.len() as u64), &asked, false);
        let made = made.and_then(|(mut outgoing, _)| {
            outgoing.add(text, true)?;
            Ok(outgoing)
        });
        made.unwrap_or_else(|_| Self::refuse(parts.status, date))
    }

    fn with(framing: Framing) -> Self {
        Self {
            head: Vec::new(),
            written: 0,
            part: Bytes::new(),
            tail: b"",
            framing,
            ended: false,
            unflushed: true,
        }
    }

    pub(super) fn discard(&mut self) {
        self.unflushed = false;
    }

    pub(super) fn take_pending(&mut self) -> Option<Self> {
        self.unflushed
            .then(|| std::mem::replace(self, Self::with(Framing::Empty)))
    }

    /// Write the head. `exact` is the length of the body if it is known. Also returns
    /// whether the connection can go on after the answer.
    pub(super) fn new(
        answer: &Parts,
        exact: Option<u64>,
        asked: &Asked,
        keep: bool,
    ) -> Result<(Self, bool), Error> {
        let (status, headers) = (answer.status, &answer.headers);
        let is_switch = status == StatusCode::SWITCHING_PROTOCOLS;
        let (framing, length) = if is_switch {
            (Framing::Tunnel, None)
        } else {
            let form = Form::of(answer, exact, &asked.method)?;
            let framing = match form.extent {
                Extent::Nothing => Framing::Empty,
                Extent::Length(length) => Framing::Length(length),
                Extent::Unknown if asked.old => Framing::Close,
                Extent::Unknown => Framing::Chunked,
            };
            (framing, form.length)
        };
        let stays = keep
            && !matches!(framing, Framing::Close | Framing::Tunnel)
            && !has_option(headers, "close");

        let mut outgoing = Self::with(framing);
        let head = &mut outgoing.head;
        // A small body leaves with the head.
        let small = exact.and_then(|exact| usize::try_from(exact).ok());
        head.reserve(HEAD + small.filter(|&small| small <= SMALL).unwrap_or(0));
        status_line(head, status, answer.extensions.get());
        for (name, value) in headers {
            // Where the answer ends and what happens then is decided here.
            let is_ours = [
                header::CONTENT_LENGTH,
                header::TRANSFER_ENCODING,
                header::CONNECTION,
            ];
            if !is_ours.contains(name) {
                line(head, name.as_str(), value.as_bytes());
            }
        }
        if is_switch {
            line(head, "connection", b"upgrade");
        } else if !stays {
            line(head, "connection", b"close");
        } else if asked.old {
            line(head, "connection", b"keep-alive");
        }
        if let Some(length) = length {
            // Writing to a vector cannot fail.
            let _ = write!(head, "content-length: {length}\r\n");
        } else if framing == Framing::Chunked {
            line(head, "transfer-encoding", b"chunked");
        }
        head.extend_from_slice(b"\r\n");
        outgoing.ended = matches!(
            framing,
            Framing::Empty | Framing::Length(0) | Framing::Tunnel
        );
        Ok((outgoing, stays))
    }

    pub(super) fn framing(&self) -> Framing {
        self.framing
    }

    /// Whether another part of the body can join the bytes that wait. It would leave before
    /// the part and the tail.
    pub(super) fn has_room(&self) -> bool {
        let is_next = self.part.is_empty() && self.tail.is_empty();
        !self.ended && is_next && self.waiting() < ENOUGH
    }

    /// Bytes in `head` that were not written.
    fn waiting(&self) -> usize {
        self.head.len() - self.written
    }

    /// Let `rest` leave before anything else.
    pub(super) fn follow(&mut self, rest: &[u8]) {
        self.head.splice(..0, rest.iter().copied());
    }

    /// Whether there are bytes to write.
    pub(super) fn has_more(&self) -> bool {
        self.waiting() > 0 || !self.part.is_empty() || !self.tail.is_empty()
    }

    /// Whether every part of the body is here, and maybe still on its way.
    pub(super) fn is_complete(&self) -> bool {
        self.ended
    }

    /// Whether the whole answer left.
    pub(super) fn is_end(&self) -> bool {
        self.ended && !self.has_more() && !self.unflushed
    }

    /// Add a part of the body. `is_last` saves a write when it is known.
    pub(super) fn add(&mut self, data: Bytes, is_last: bool) -> Result<(), Error> {
        if data.is_empty() {
            return if is_last { self.end() } else { Ok(()) };
        }
        match &mut self.framing {
            Framing::Empty | Framing::Tunnel => {}
            Framing::Close => self.put(data, b""),
            Framing::Length(left) => {
                let after = left.checked_sub(data.len() as u64);
                *left = after.ok_or_else(|| Error::Body("it is longer than announced".into()))?;
                self.ended = *left == 0;
                self.put(data, b"");
            }
            Framing::Chunked => {
                // Writing to memory does not fail.
                let _ = write!(self.head, "{:x}\r\n", data.len());
                self.ended = is_last;
                self.put(
                    data,
                    if is_last {
                        CHUNK_END_AND_LAST
                    } else {
                        CHUNK_END
                    },
                );
            }
        }
        self.unflushed = true;
        Ok(())
    }

    fn put(&mut self, data: Bytes, tail: &'static [u8]) {
        if data.len() <= SMALL {
            self.head.extend_from_slice(&data);
            self.head.extend_from_slice(tail);
        } else {
            self.part = data;
            self.tail = tail;
        }
    }

    /// The body has no more parts.
    pub(super) fn end(&mut self) -> Result<(), Error> {
        if self.ended {
            return Ok(());
        }
        match self.framing {
            Framing::Length(_) => return Err(Error::Body("it is shorter than announced".into())),
            Framing::Chunked => self.head.extend_from_slice(LAST_CHUNK),
            Framing::Empty | Framing::Close | Framing::Tunnel => {}
        }
        self.ended = true;
        self.unflushed = true;
        Ok(())
    }

    /// Write everything that waits, and see to it that it leaves.
    pub(super) fn poll_write<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), Error>> {
        while self.has_more() {
            let slices = [
                IoSlice::new(&self.head[self.written..]),
                IoSlice::new(&self.part),
                IoSlice::new(self.tail),
            ];
            let first = slices.iter().position(|slice| !slice.is_empty());
            let slices = &slices[first.unwrap_or(0)..];
            let taken = Pin::new(&mut *io).poll_write_vectored(cx, slices);
            let taken = ready!(taken.map_err(Error::Io))?;
            if taken == 0 {
                return Poll::Ready(Err(Error::Io(io::Error::from(ErrorKind::WriteZero))));
            }
            self.advance(taken);
        }
        if self.unflushed {
            ready!(Pin::new(&mut *io).poll_flush(cx).map_err(Error::Io))?;
            self.unflushed = false;
        }
        Poll::Ready(Ok(()))
    }

    fn advance(&mut self, mut taken: usize) {
        let head = taken.min(self.waiting());
        self.written += head;
        // A visitor who is always a little behind never takes all of it. Less than this is not
        // worth moving the rest.
        if self.waiting() == 0 || self.written >= ENOUGH {
            self.head.drain(..self.written);
            self.written = 0;
        }
        taken -= head;
        let part = taken.min(self.part.len());
        self.part.advance(part);
        if self.part.is_empty() {
            // Without a byte left it would still hold its memory.
            self.part = Bytes::new();
        }
        self.tail = &self.tail[taken - part..];
    }
}

fn status_line(head: &mut Vec<u8>, status: StatusCode, reason: Option<&Reason>) {
    head.extend_from_slice(b"HTTP/1.1 ");
    head.extend_from_slice(status.as_str().as_bytes());
    head.push(b' ');
    let usual = status.canonical_reason().unwrap_or_default().as_bytes();
    head.extend_from_slice(reason.map_or(usual, Reason::as_bytes));
    head.extend_from_slice(b"\r\n");
}

fn line(head: &mut Vec<u8>, name: &str, value: &[u8]) {
    head.extend_from_slice(name.as_bytes());
    head.extend_from_slice(b": ");
    head.extend_from_slice(value);
    head.extend_from_slice(b"\r\n");
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;

    #[test]
    fn a_known_length_needs_no_more_room_for_the_answer() {
        let asked = Asked {
            method: Method::GET,
            old: false,
        };
        let (answer, ()) = http::Response::new(()).into_parts();
        // Only small bodies share the 512-byte head. Larger ones leave in place.
        for (size, limit) in [(1024, 1536), (100_000, 512)] {
            let exact = Some(size as u64);
            let (mut sent, _) = Outgoing::new(&answer, exact, &asked, true).unwrap();
            let head = sent.head.as_ptr();
            let body = Bytes::from(vec![0; size]);
            let data = body.as_ptr();
            sent.add(body, true).unwrap();
            assert_eq!(sent.head.as_ptr(), head);
            assert!(sent.head.capacity() <= limit);
            if size > limit {
                assert_eq!(sent.part.as_ptr(), data);
            }
        }
    }

    /// A socket that has room for a few bytes now and then.
    #[derive(Default)]
    struct Narrow {
        room: usize,
        got: Vec<u8>,
    }

    impl AsyncWrite for Narrow {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            let taken = bytes.len().min(self.room);
            if taken == 0 {
                return Poll::Pending;
            }
            self.room -= taken;
            self.got.extend_from_slice(&bytes[..taken]);
            Poll::Ready(Ok(taken))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn bytes_that_left_are_not_kept_behind_a_visitor_who_never_catches_up() {
        for (size, room) in [(1, 100), (1_000, 900), (1_000, 7_001), (SMALL, 30_000)] {
            let mut outgoing = Outgoing::with(Framing::Close);
            let mut socket = Narrow::default();
            let mut added = 0;
            for _ in 0..3_000 {
                while outgoing.has_room() {
                    let part = Bytes::from(vec![u8::try_from(added % 251).unwrap(); size]);
                    outgoing.add(part, false).unwrap();
                    added += 1;
                }
                // Something always waits.
                socket.room = room.min(outgoing.waiting() - 1);
                let mut cx = Context::from_waker(Waker::noop());
                assert!(outgoing.poll_write(&mut socket, &mut cx).is_pending());
                assert!(outgoing.head.capacity() <= 4 * ENOUGH, "{size} {room}");
            }
            outgoing.end().unwrap();
            socket.room = usize::MAX;
            let mut cx = Context::from_waker(Waker::noop());
            assert!(outgoing.poll_write(&mut socket, &mut cx).is_ready());
            let expected =
                (0..added).flat_map(|part| vec![u8::try_from(part % 251).unwrap(); size]);
            assert!(socket.got.into_iter().eq(expected), "{size} {room}");
        }
    }
}
