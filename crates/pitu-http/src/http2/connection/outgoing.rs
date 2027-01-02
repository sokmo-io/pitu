//! What leaves for the visitor.
//!
//! All streams write into one batch, so that small answers leave together. A stream
//! whose window is empty can still send the end of its answer.

use std::error::Error as StdError;
use std::io::{self, Write};
use std::pin::Pin;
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
use super::super::output::RECORD;
use super::super::priority::{Candidate, choose, is_fair};
use super::super::streams::{Stream, UPLOAD};
use super::super::work::{Answer, Head, Outgoing, Progress, Word, Work};
use super::{Connection, SMALL, waker};
use crate::visitor::Upload;

/// How much a stream may send before the others are asked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// One frame, because the visitor is behind.
    Frame,
    /// Up to [`TURN`].
    Records,
    /// One frame, and the next one too, because no other stream comes before it.
    Open,
}

/// The largest part of a body in one frame. With its head it is one record.
const MOST_PART: usize = RECORD - HEAD_BYTES;
/// A larger part is cut at the end of a record, if at least this much fits into it.
const LEAST_PART: usize = 4 * 1024;
/// How much one of several answers sends before the next one has its turn, to a visitor who
/// keeps up. With one record, many answers are under way at once and the end of each comes
/// late. With a whole batch, the others wait too long (issue 213). A turn ends with a
/// record, so one that begins inside of a record is shorter.
const TURN: usize = 2 * RECORD;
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

    /// Nothing could leave now but windows that open, and the visitor does not need them
    /// yet: the connection has room for another upload. So this never lasts long.
    pub(super) fn can_hold_windows(&self, before: u32) -> bool {
        let room = self.upload_room();
        room < before
            && room > UPLOAD
            && self.output.has_only_windows()
            && self.next_stream().is_none()
    }

    fn poll_batch(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        taken: &mut usize,
    ) -> Poll<io::Result<()>> {
        ready!(self.output.poll_rest(&mut self.io, cx, taken))?;
        // The last batch left with the end of these.
        self.kept.clear();
        let mut batch = self.output.batch();
        let most = self.output.most();
        while batch.len() + HEAD_BYTES < most {
            let Some((index, goes_on)) = self.next_stream() else {
                break;
            };
            // A turn that begins here would count, and give its stream almost nothing.
            if !goes_on && most > RECORD && most - batch.len() < LEAST_PART + HEAD_BYTES {
                break;
            }
            self.take_turn(index, goes_on, &mut batch, most, now);
        }
        ready!(self.output.poll_batch(batch, &mut self.io, cx, taken))?;
        self.kept.clear();
        Poll::Ready(Ok(()))
    }

    /// Which stream sends next and whether it may supply more than one frame.
    fn next_stream(&self) -> Option<(usize, bool)> {
        let has_window = self.streams.sending.room() > 0;
        if self.streams.len() == 1 {
            return can_send(&self.streams[0], has_window).then_some((0, true));
        }
        let mut count = 0;
        let ready = self
            .streams
            .iter()
            .enumerate()
            .filter(|(_, one)| can_send(one, has_window));
        let candidates = ready.map(|(index, stream)| {
            count += 1;
            Candidate {
                index,
                priority: stream.priority,
                served: stream.served,
            }
        });
        let is_fair = is_fair(self.turns, self.shut_turns, has_window);
        let index = choose(candidates, is_fair, self.has_priorities)?;
        let is_first = self.has_priorities && !self.streams[index].priority.is_incremental;
        Some((index, is_first || count == 1))
    }

    /// Write what one stream sends before the others are asked again. `goes_on` says that none
    /// of them comes before it.
    fn take_turn(
        &mut self,
        index: usize,
        goes_on: bool,
        batch: &mut Vec<u8>,
        most: usize,
        now: Instant,
    ) {
        let turn = if goes_on {
            Turn::Open
        } else if most > RECORD {
            Turn::Records
        } else {
            Turn::Frame
        };
        let end = if turn == Turn::Records {
            most.min(batch.len() / RECORD * RECORD + TURN)
        } else {
            most
        };
        let has_window = self.streams.sending.room() > 0;
        if !self.send(index, turn, batch, end, now) {
            return;
        }
        // However many frames follow, they are one turn. The stream can be gone after them.
        self.turns += 1;
        self.shut_turns = self.shut_turns.wrapping_add(u8::from(!has_window));
        self.streams[index].served = self.turns;
        while turn == Turn::Records
            && batch.len() + HEAD_BYTES < end
            && can_send(&self.streams[index], self.streams.sending.room() > 0)
            && self.send(index, turn, batch, end, now)
        {}
    }

    /// Write one frame of a stream, or find out that it has none. The batch is full with
    /// `most` bytes. Returns whether the frame counts as a turn.
    fn send(
        &mut self,
        index: usize,
        turn: Turn,
        batch: &mut Vec<u8>,
        most: usize,
        now: Instant,
    ) -> bool {
        let shared_room = self.streams.sending.room();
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
                return false;
            }
        }
        match &mut stream.work.answer {
            Answer::Waiting(..) | Answer::Done => return false,
            Answer::Head(head) => {
                write_head(&mut self.encoder, head, id, batch);
                stream.quiet.moved(now);
                if head.is_all() {
                    self.kept.extend(complete(stream, &mut self.resets));
                } else if let Some(body) = head.body.take() {
                    stream.work.answer = Answer::Body(body);
                }
                // The visitor does not expect the word any more.
                stream.work.word = Word::Done;
            }
            Answer::Body(body) => {
                if body.progress() == Progress::Unknown {
                    stream.work.is_awake = false;
                    let waker = waker(&mut self.wakers, &self.news, stream.slot, From::Answer);
                    let room = stream.sending.room().min(shared_room);
                    let room = can_leave(room, batch.len(), most, turn).max(LEAST_ASKED);
                    let mut cx = Context::from_waker(waker);
                    if body.poll(&mut cx, room, self.tell, self.read).is_pending() {
                        return false;
                    }
                    stream.work.is_awake = true;
                    if body.progress() == Progress::Unknown {
                        // Any number of empty parts could follow, so others go first.
                        stream.work.is_awake = false;
                        waker.wake_by_ref();
                        return false;
                    }
                }
                if body.progress() == Progress::Broken {
                    // The visitor has to see that something is missing.
                    write::reset(&mut self.output.control, id, Code::InternalError);
                    self.close(index, now);
                    return false;
                }
                let room = stream.sending.room().min(shared_room);
                // A visitor that opens its window by a few bytes gets no credit for that.
                let is_starved = room < SMALL.min(body.part.len());
                let part = cut(body.part.len().min(room), batch.len(), most, turn);
                let is_end = body.is_last() && part == body.part.len();
                if part == 0 && !is_end {
                    // It was asked for its end, and there is more.
                    return false;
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
                    self.kept.extend(complete(stream, &mut self.resets));
                }
                self.streams.sending.take(length);
                self.window.moved(part, now);
                if !is_starved {
                    self.frames.earn(FOR_DATA);
                }
                if part == 0 {
                    // An empty end must not use the turn of the oldest waiting stream.
                    return false;
                }
            }
        }
        true
    }
}

/// The visitor gets the end of an answer. One of the application makes up for a request that
/// the visitor dropped, whatever becomes of the upload after that. Returns the body if it
/// has to stay until this end left.
fn complete<F, B>(
    stream: &mut Stream<Work<F, B>>,
    resets: &mut Credit,
) -> Option<(u32, Pin<Box<B>>)> {
    let answer = std::mem::replace(&mut stream.work.answer, Answer::Done);
    stream.quiet.end();
    if !stream.work.is_refusal {
        resets.earn(1);
    }
    match answer {
        Answer::Head(head) => head.body,
        Answer::Body(body) => Some(body),
        Answer::Waiting(..) | Answer::Done => None,
    }
    .and_then(Outgoing::into_body)
    .map(|body| (stream.id, body))
}

/// Whether a stream may have a frame that can leave now.
fn can_send<F, B>(stream: &Stream<Work<F, B>>, has_window: bool) -> bool {
    // Counting in release tests would also time the counter in the benchmark.
    #[cfg(all(test, debug_assertions))]
    selection::CHECKS.set(selection::CHECKS.get() + 1);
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

/// Without a length, even the first part may be the end, which needs no window
/// (RFC 9113, section 6.9.1). If bytes come, they wait here until there is room.
fn may_ask<B>(body: &Outgoing<B>, has_window: bool) -> bool {
    has_window || body.has_begun || !body.has_length()
}

/// How much of a part goes into a frame that starts after `filled` bytes of a batch. A batch
/// of one record ends with it, however little fits, because what goes over it could wait too.
fn cut(part: usize, filled: usize, most: usize, turn: Turn) -> usize {
    let room = RECORD - filled % RECORD;
    let part = part.min(MOST_PART);
    let fits_enough = most == RECORD || room >= LEAST_PART + HEAD_BYTES;
    // At the end of a turn even a small part leaves: an answer can end with it.
    let is_last = turn == Turn::Records && filled + room == most;
    if part + HEAD_BYTES > room && (fits_enough || is_last) {
        room.saturating_sub(HEAD_BYTES)
    } else {
        part
    }
}

/// How many bytes of a part can leave with a batch that has `filled` bytes: those of one
/// frame, or of all that follow up to `most`.
fn can_leave(room: usize, filled: usize, most: usize, turn: Turn) -> usize {
    let first = cut(room, filled, most, turn);
    if turn == Turn::Frame {
        return first;
    }
    let left = most.saturating_sub(filled + HEAD_BYTES + first);
    let more = left.saturating_sub(left.div_ceil(RECORD) * HEAD_BYTES);
    (first + more).min(room)
}

fn write_head<B>(encoder: &mut Encoder, head: &Head<B>, id: u32, batch: &mut Vec<u8>) {
    write::headers(batch, id, head.is_all(), MOST_PAYLOAD, |output| {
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
            let mut digits = [0; 20];
            let value = decimal(length, &mut digits);
            block.field(b"content-length", value, Indexing::Without);
        }
    });
}

// HPACK needs the whole value to decide whether to pack it. A u64 has at most 20 digits.
fn decimal(length: u64, digits: &mut [u8; 20]) -> &[u8] {
    let mut rest = &mut digits[..];
    let _ = write!(rest, "{length}");
    let used = 20 - rest.len();
    &digits[..used]
}

#[cfg(test)]
mod selection;

#[cfg(test)]
mod tests {
    use super::super::super::output::BATCH;
    use super::*;

    #[test]
    fn the_length_fits_in_the_given_buffer() {
        for number in [0, 1, 1024, 100_000, u64::MAX] {
            let mut digits = [0; 20];
            let start = digits.as_ptr();
            let value = decimal(number, &mut digits);
            assert_eq!(value, number.to_string().as_bytes());
            assert_eq!(value.as_ptr(), start);
        }
    }

    #[test]
    fn what_can_leave_fits_a_batch() {
        for (room, filled, most, goes_on, expected) in [
            (0, 0, BATCH, true, 0),
            (100, 0, BATCH, true, 100),
            (100, 0, BATCH, false, 100),
            (1 << 20, 0, BATCH, false, 16_375),
            (1 << 20, 0, RECORD, true, 16_375),
            (1 << 20, 13_009, RECORD, true, 3_366),
            (1 << 20, 0, BATCH, true, 4 * 16_375),
            (40_000, 0, BATCH, true, 40_000),
            (1 << 20, RECORD, BATCH, true, 3 * 16_375),
            (1 << 20, 100, BATCH, true, 4 * 16_375 - 100),
            // The last frame goes over the end.
            (1 << 20, BATCH - 10, BATCH, true, 16_375),
            (1 << 20, BATCH - 10, BATCH, false, 16_375),
        ] {
            let turn = if goes_on { Turn::Open } else { Turn::Frame };
            let found = can_leave(room, filled, most, turn);
            assert_eq!(found, expected, "{room} {filled} {most} {goes_on}");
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
            assert_eq!(
                cut(part, filled, BATCH, Turn::Open),
                expected,
                "{part} {filled}"
            );
        }
        // Nothing goes over the end of a batch of one record.
        for (part, filled, expected) in [
            (100_000, 0, 16_375),
            (5_000, RECORD - 4_104, 4_095),
            (5_000, RECORD - 10, 1),
            (1, RECORD - 10, 1),
        ] {
            assert_eq!(
                cut(part, filled, RECORD, Turn::Open),
                expected,
                "{part} {filled}"
            );
        }
    }
}
