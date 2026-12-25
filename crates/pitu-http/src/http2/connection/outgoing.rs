//! What leaves for the visitor.
//!
//! All streams write into one batch, so that small answers leave together. A stream
//! whose window is empty is skipped, and holds up nobody else.

use std::error::Error as StdError;
use std::io;
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use http::{Request, Response, StatusCode, header};
use http_body::Body;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

use super::super::credit::{Credit, FOR_DATA};
use super::super::frame::{Code, HEAD_BYTES, MOST_PAYLOAD, write};
use super::super::hpack::{Encoder, Indexing};
use super::super::news::From;
use super::super::output::{BATCH, RECORD};
use super::super::priority::{Candidate, choose};
use super::super::streams::Stream;
use super::super::work::{Answer, Head, Outgoing, Progress, Word, Work};
use super::{Connection, SMALL, waker};
use crate::visitor::Upload;

/// The largest part of a body in one frame. With its head it is one record.
const MOST_PART: usize = RECORD - HEAD_BYTES;
/// A larger part is cut at the end of a record, if at least this much fits into it.
const LEAST_PART: usize = 4 * 1024;
/// An answer may always give this much, also when only its end could leave. Reading a
/// few bytes at a time would cost more than keeping these.
const LEAST_ASKED: usize = 1024;

impl<S, A, F, B> Connection<S, A, F, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    A: FnMut(Request<Upload>) -> F,
    F: Future<Output = Response<B>>,
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    /// Send one batch. Nothing is prepared while the socket holds up the last one. Adds
    /// what the socket took to `written`.
    pub(super) fn poll_write(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        written: &mut usize,
    ) -> Poll<io::Result<()>> {
        let mut taken = 0;
        let sent = self.poll_batch(cx, now, &mut taken);
        let left = self.newly_left(taken);
        self.socket.moved(left, now);
        self.output.left(taken);
        *written += taken;
        sent
    }

    /// The bytes that left since the last call, if the socket just took `taken`.
    fn newly_left(&mut self, taken: usize) -> usize {
        let Some(left) = self.left.and_then(|left| left(&self.io)) else {
            return taken;
        };
        let before = std::mem::replace(&mut self.was_left, left);
        usize::try_from(left.saturating_sub(before)).unwrap_or(usize::MAX)
    }

    fn poll_batch(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        taken: &mut usize,
    ) -> Poll<io::Result<()>> {
        ready!(self.output.poll_rest(&mut self.io, cx, taken))?;
        let mut batch = self.output.batch();
        while batch.len() < BATCH {
            let Some(index) = self.next_stream() else {
                break;
            };
            self.send(index, &mut batch, now);
        }
        self.output.poll_batch(batch, &mut self.io, cx, taken)
    }

    fn next_stream(&self) -> Option<usize> {
        let has_window = self.streams.sending.room() > 0;
        let ready = self.streams.iter().filter(|one| can_send(one, has_window));
        let candidates = ready.map(|stream| Candidate {
            stream: stream.id,
            priority: stream.priority,
            served: stream.served,
        });
        let id = choose(candidates, self.sent + 1, self.has_priorities)?;
        self.streams.find(id)
    }

    /// Whether the next frames of a batch are from this stream too.
    fn goes_on(&self, index: usize) -> bool {
        let has_window = self.streams.sending.room() > 0;
        let is_first = self.has_priorities && !self.streams[index].priority.is_incremental;
        let mut ready = self.streams.iter().filter(|one| can_send(one, has_window));
        is_first || ready.nth(1).is_none()
    }

    /// Write one frame of a stream, or find out that it has none.
    fn send(&mut self, index: usize, batch: &mut Vec<u8>, now: Instant) {
        let shared_room = self.streams.sending.room();
        let goes_on = self.goes_on(index);
        let stream = &mut self.streams[index];
        let id = stream.id;
        if stream.work.word == Word::Due {
            stream.work.word = Word::Done;
            // Nobody needs it when the answer is there.
            if matches!(stream.work.answer, Answer::Waiting(..)) {
                let encoder = &mut self.encoder;
                write::headers(batch, id, false, MOST_PAYLOAD, |output| {
                    encoder.block(output).status(StatusCode::CONTINUE);
                });
                return;
            }
        }
        match &mut stream.work.answer {
            Answer::Waiting(..) | Answer::Done => return,
            Answer::Head(head) => {
                write_head(&mut self.encoder, head, id, batch);
                stream.quiet.moved(now);
                match head.body.take() {
                    Some(body) => stream.work.answer = Answer::Body(body),
                    None => complete(stream, &mut self.resets),
                }
                // The visitor does not expect the word any more.
                stream.work.word = Word::Done;
            }
            Answer::Body(body) => {
                if body.progress() == Progress::Unknown {
                    stream.work.is_awake = false;
                    let waker = waker(&mut self.wakers, &self.news, stream.slot, From::Answer);
                    let room = stream.sending.room().min(shared_room);
                    let room = can_leave(room, batch.len(), goes_on).max(LEAST_ASKED);
                    let mut cx = Context::from_waker(waker);
                    if body.poll(&mut cx, room, self.tell).is_pending() {
                        return;
                    }
                    stream.work.is_awake = true;
                    if body.progress() == Progress::Unknown {
                        // Any number of empty parts could follow, so others go first.
                        stream.work.is_awake = false;
                        waker.wake_by_ref();
                        return;
                    }
                }
                if body.progress() == Progress::Broken {
                    // The visitor has to see that something is missing.
                    write::reset(&mut self.output.control, id, Code::InternalError);
                    self.close(index, now);
                    return;
                }
                let room = stream.sending.room().min(shared_room);
                // A visitor that opens its window by a few bytes gets no credit for that.
                let is_starved = room < SMALL.min(body.part.len());
                let part = cut(body.part.len().min(room), batch.len());
                let is_end = body.is_last() && part == body.part.len();
                if part == 0 && !is_end {
                    // It was asked for its end, and there is more.
                    return;
                }
                let length = u32::try_from(part).unwrap_or(u32::MAX);
                write::data(batch, id, length, is_end);
                batch.extend_from_slice(&body.part[..part]);
                body.part.advance(part);
                if body.part.is_empty() {
                    // Not one that is empty and still holds the memory of the last.
                    body.part = Bytes::new();
                }
                body.has_begun = true;
                stream.sending.take(length);
                stream.patience.moved(part, now);
                stream.quiet.moved(now);
                if is_end {
                    complete(stream, &mut self.resets);
                }
                self.streams.sending.take(length);
                self.window.moved(part, now);
                if !is_starved {
                    self.frames.earn(FOR_DATA);
                }
            }
        }
        self.sent += 1;
        let stream = &mut self.streams[index];
        stream.served = self.sent;
    }
}

/// The visitor gets the end of an answer. One of the application makes up for a request that
/// the visitor dropped, whatever becomes of the upload after that.
fn complete<F, B>(stream: &mut Stream<Work<F, B>>, resets: &mut Credit) {
    stream.work.answer = Answer::Done;
    stream.quiet.end();
    if !stream.work.is_refusal {
        resets.earn(1);
    }
}

/// Whether a stream may have a frame that can leave now.
fn can_send<F, B>(stream: &Stream<Work<F, B>>, has_window: bool) -> bool {
    let work = &stream.work;
    if work.word == Word::Due {
        return true;
    }
    match &work.answer {
        Answer::Waiting(..) | Answer::Done => false,
        Answer::Head(_) => true,
        Answer::Body(body) => {
            let has_window = has_window && stream.sending.room() > 0;
            match body.progress() {
                Progress::Part => has_window,
                Progress::Unknown => work.is_awake && may_ask(body, has_window),
                // The end needs no window.
                Progress::End | Progress::Broken => true,
            }
        }
    }
}

/// An application whose answer has no window is not asked for more. But the answer may
/// be over just where the window is, and the visitor cannot know that.
fn may_ask<B>(body: &Outgoing<B>, has_window: bool) -> bool {
    has_window || body.has_begun
}

/// How much of a part goes into a frame that starts after `filled` bytes of a batch.
fn cut(part: usize, filled: usize) -> usize {
    let room = RECORD - filled % RECORD;
    let part = part.min(MOST_PART);
    if part + HEAD_BYTES > room && room >= LEAST_PART + HEAD_BYTES {
        room - HEAD_BYTES
    } else {
        part
    }
}

/// How many bytes of a part can leave with a batch that has `filled` bytes: those of one
/// frame, or of all that follow if the stream `goes_on`.
fn can_leave(room: usize, filled: usize, goes_on: bool) -> usize {
    let first = cut(room, filled);
    if !goes_on {
        return first;
    }
    let left = BATCH.saturating_sub(filled + HEAD_BYTES + first);
    let more = left.saturating_sub(left.div_ceil(RECORD) * HEAD_BYTES);
    (first + more).min(room)
}

fn write_head<B>(encoder: &mut Encoder, head: &Head<B>, id: u32, batch: &mut Vec<u8>) {
    write::headers(batch, id, head.body.is_none(), MOST_PAYLOAD, |output| {
        let mut block = encoder.block(output);
        block.status(head.parts.status);
        for (name, value) in &head.parts.headers {
            // The length is stated below, and a visitor over HTTP/2 refuses the others.
            // See RFC 9113, section 8.2.2.
            let is_left_out = [
                header::CONTENT_LENGTH,
                header::CONNECTION,
                header::TRANSFER_ENCODING,
                header::UPGRADE,
                header::TE,
            ];
            if is_left_out.contains(name)
                || ["keep-alive", "proxy-connection"].contains(&name.as_str())
            {
                continue;
            }
            let (name, bytes) = (name.as_str().as_bytes(), value.as_bytes());
            block.field(name, bytes, Indexing::of(name, bytes, value.is_sensitive()));
        }
        if let Some(length) = head.length {
            let length = length.to_string();
            block.field(b"content-length", length.as_bytes(), Indexing::Without);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_leave_fits_a_batch() {
        for (room, filled, goes_on, expected) in [
            (0, 0, true, 0),
            (100, 0, true, 100),
            (100, 0, false, 100),
            (1 << 20, 0, false, 16_375),
            (1 << 20, 0, true, 4 * 16_375),
            (40_000, 0, true, 40_000),
            (1 << 20, RECORD, true, 3 * 16_375),
            (1 << 20, 100, true, 4 * 16_375 - 100),
            // The last frame goes over the end.
            (1 << 20, BATCH - 10, true, 16_375),
            (1 << 20, BATCH - 10, false, 16_375),
        ] {
            let found = can_leave(room, filled, goes_on);
            assert_eq!(found, expected, "{room} {filled} {goes_on}");
        }
    }

    #[test]
    fn a_frame_fits_a_record() {
        for (part, filled, expected) in [
            (0, 0, 0),
            (1, 0, 1),
            (16_375, 0, 16_375),
            (16_376, 0, 16_375),
            (100_000, 0, 16_375),
            (100_000, RECORD, 16_375),
            // Up to the end of the record that has begun.
            (100_000, 1_000, 16_384 - 1_000 - 9),
            (5_000, RECORD - 4_105, 4_096),
            // Too little is left, so it goes over the end.
            (5_000, RECORD - 4_104, 5_000),
            (100_000, RECORD - 1, 16_375),
        ] {
            assert_eq!(cut(part, filled), expected, "{part} {filled}");
        }
    }
}
