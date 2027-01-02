//! What arrives from the visitor.

use std::cell::Cell;
use std::error::Error as StdError;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use http::{Method, Request, Response, Version};
use http_body::Body;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

use super::super::credit::{FOR_REQUEST, FRAME, SMALL_FRAME};
use super::super::error::{Error, Fault, Limit, Rule};
use super::super::frame::{
    self, Code, Data, Frame, HEAD_BYTES, PREFACE, Setting, kind, read_preface, write,
};
use super::super::news::From;
use super::super::priority::Priority;
use super::super::streams::Headers;
use super::super::work::{Answer, Head, Incoming, Word, Work};
use super::{Began, Connection, GOODBYE, Refused, SMALL, Stage, Unserved, waker};
use crate::fields::request::{self, Gather, check_trailer};
use crate::fields::{self, Excess};
use crate::request::status;
use crate::visitor::Upload;
use crate::visitor::upload::End;
use crate::{Refusal, room};

/// The most headers of a request while each part of a cookie is one. Together they may
/// be [`MOST_HEADERS`](request::MOST_HEADERS).
const MOST_FIELDS: usize = 300;
/// The most memory for requests that wait for their answer.
const MOST_HEADS: usize = 2 * 1024 * 1024;

/// A header block that goes on in the next frame.
#[derive(Debug)]
pub(super) struct Block {
    stream: u32,
    ends_stream: bool,
    bytes: Vec<u8>,
}

impl Block {
    pub(super) fn memory(&self) -> usize {
        self.bytes.capacity()
    }
}

/// Memory for one header block at a time.
#[derive(Default)]
struct Room {
    unpacked: Vec<u8>,
    fields: Gather,
}

thread_local! {
    static ROOM: Cell<Room> = Cell::default();
}

impl<S, A, F, B> Connection<S, A, F, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    A: FnMut(Request<Upload>) -> F,
    F: Future<Output = Response<B>>,
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    /// Read once, at most `most` bytes, and handle every frame that is complete. 0 is
    /// the end.
    pub(super) fn poll_read(
        &mut self,
        cx: &mut Context<'_>,
        now: Instant,
        most: usize,
        refused: Refused<'_>,
    ) -> Poll<io::Result<usize>> {
        room::lend(|room| {
            let most = room.len().min(most);
            let mut buffer = ReadBuf::new(&mut room[..most]);
            ready!(Pin::new(&mut self.io).poll_read(cx, &mut buffer))?;
            if let Err(error) = self.read(buffer.filled(), now, refused) {
                self.fail(error, now);
            }
            Poll::Ready(Ok(buffer.filled().len()))
        })
    }

    fn read(&mut self, mut bytes: &[u8], now: Instant, refused: Refused<'_>) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        // Only what the first frame needs is copied behind its start.
        while !self.unread.is_empty() && !bytes.is_empty() {
            let mut start = std::mem::take(&mut self.unread);
            let missing = self.missing(&start);
            let (more, rest) = bytes.split_at(missing.min(bytes.len()));
            // The reader checked the frame size before asking for any payload.
            let most = start.len() + missing;
            append(&mut start, more, most);
            bytes = rest;
            let left = self.read_frames(&start, now, refused)?.len();
            start.drain(..start.len() - left);
            self.unread = start;
        }
        if self.unread.is_empty() {
            self.unread = self.read_frames(bytes, now, refused)?.to_vec();
        }
        let is_halfway =
            !self.unread.is_empty() || self.block.is_some() || self.reader.is_skipping();
        let began = Began {
            at: now,
            is_new: true,
        };
        self.halfway = is_halfway.then(|| self.halfway.unwrap_or(began));
        Ok(())
    }

    /// How many bytes the start of a frame needs at least to go on.
    fn missing(&self, start: &[u8]) -> usize {
        if !self.is_started {
            return PREFACE.len() - start.len();
        }
        let Some((head, payload)) = start.split_first_chunk::<HEAD_BYTES>() else {
            return HEAD_BYTES - start.len();
        };
        let head = frame::Head::read(*head);
        if head.kind == kind::DATA {
            // Its bytes go on their way as they arrive. Only its padding was not there.
            return 1;
        }
        (head.length as usize).saturating_sub(payload.len()).max(1)
    }

    /// Handle all complete frames, and return what is behind them.
    fn read_frames<'a>(
        &mut self,
        mut bytes: &'a [u8],
        now: Instant,
        refused: Refused<'_>,
    ) -> Result<&'a [u8], Error> {
        if !self.is_started {
            let read = read_preface(&mut bytes);
            let read = read.map_err(|error| Error::Refused(Rule::Frame(rule(error))))?;
            if !read {
                return Ok(bytes);
            }
            self.is_started = true;
            self.halfway = None;
        }
        loop {
            if self.reader.skip(&mut bytes) {
                self.halfway = None;
            }
            let handled = match self.reader.next(&mut bytes) {
                Ok(None) => return Ok(bytes),
                Ok(Some(frame)) => self.handle(frame, now, refused),
                Err(error) => Err(error.into()),
            };
            match handled {
                Ok(()) => {}
                Err(Fault::Connection(error)) => return Err(error),
                Err(Fault::Stream(id, rule)) => self.refuse(id, rule, now)?,
            }
            if self.block.is_none() && !self.reader.is_skipping() {
                // The time for the next frame starts with its own first byte.
                self.halfway = None;
            }
        }
    }

    /// End a stream because its visitor broke a rule.
    fn refuse(&mut self, id: u32, rule: Rule, now: Instant) -> Result<(), Error> {
        let Some(index) = self.streams.find(id) else {
            // `PRIORITY` may name a stream that nobody opened.
            if rule != Rule::Frame(frame::Rule::Size) {
                self.streams.known(id).map_err(|_| Error::Refused(rule))?;
            }
            // No RST_STREAM, because the stream is over or was never there.
            let spent = self.resets.spend(2);
            return spent.map_err(|_| Error::Limit(Limit::Resets));
        };
        if let (Rule::Request(refusal), Some(upload)) = (rule, &mut self.streams[index].work.upload)
        {
            upload.end(End::Refused(refusal));
            self.poll_upload(index, true);
        }
        self.give_up(id, rule.code(), 2, now)
    }

    /// Take the price of a frame that brought little or nothing.
    fn charge(&mut self, price: u32, now: Instant) -> Result<(), Fault> {
        let spent = self.frames.spend(price, now);
        spent.map_err(|_| Limit::Frames.into())
    }

    fn handle(
        &mut self,
        frame: Frame<'_>,
        now: Instant,
        refused: Refused<'_>,
    ) -> Result<(), Fault> {
        match frame {
            Frame::Data(data) => return self.data(&data, now),
            Frame::Headers {
                stream,
                block,
                ends_block: false,
                ends_stream,
            } => {
                self.block = Some(Block {
                    stream,
                    ends_stream,
                    bytes: block.to_vec(),
                });
                return Ok(());
            }
            Frame::Headers {
                stream,
                block,
                ends_stream,
                ..
            } => return self.headers(stream, ends_stream, block, now, refused),
            Frame::Continuation {
                block, ends_block, ..
            } => return self.go_on_with_block(block, ends_block, now, refused),
            Frame::Reset { stream, .. } => {
                if let Some(index) = self.streams.known(stream)? {
                    return self.reset(index, now);
                }
            }
            Frame::Settings(settings) => {
                for setting in settings.iter() {
                    match setting {
                        Setting::HeaderTableSize(size) => self.encoder.set_limit(size),
                        Setting::InitialWindowSize(size) => self.streams.resize(size)?,
                        // The rest is about what Pitu never does.
                        _ => {}
                    }
                }
                write::settings_ack(&mut self.output.control);
            }
            Frame::Ping(bytes) => write::ping_ack(&mut self.output.control, bytes),
            Frame::PingAck(bytes) => {
                if bytes == GOODBYE && matches!(self.stage, Stage::Asked(_)) {
                    self.name_the_last();
                }
            }
            Frame::Goaway { .. } => self.is_left = true,
            Frame::WindowUpdate { stream, increment } => {
                self.streams.grow(stream, increment)?;
            }
            // One that comes before its request is dropped, and only says that the visitor
            // has priorities.
            Frame::PriorityUpdate { stream, value } => {
                self.has_priorities = true;
                if let Some(index) = self.streams.find(stream) {
                    self.streams[index].priority = Priority::read(value);
                }
            }
            Frame::Priority { .. } | Frame::SettingsAck | Frame::Unknown { .. } => {}
        }
        self.charge(FRAME, now)
    }

    fn data(&mut self, data: &Data<'_>, now: Instant) -> Result<(), Fault> {
        let place = self.streams.data(data);
        let Ok(Some(index)) = place else {
            // Nobody else will open the window for these bytes.
            self.open_window(data.counted);
            place?;
            // The rest of an upload that Pitu answered early can be on its way.
            let price = if data.frame_text == 0 {
                FRAME
            } else {
                SMALL_FRAME
            };
            return self.charge(if data.ends_frame { price } else { 0 }, now);
        };
        let text = u32::try_from(data.text.len()).unwrap_or(u32::MAX);
        let stream = &mut self.streams[index];
        stream.pace.arrived(text, now);
        if text > 0 {
            stream.quiet.moved(now);
        }
        // The visitor did not wait for the word.
        stream.work.word = Word::Done;
        // A frame in several parts counts once, with its last one. Before that, its price
        // could come back while its bytes still wait.
        let is_small = data.frame_text < SMALL && data.ends_frame && !data.ends_stream;
        let is_idle = data.frame_text == 0 && !stream.had_bytes;
        if data.ends_frame {
            stream.had_bytes = data.frame_text > 0;
        }
        if let Some(upload) = &mut stream.work.upload {
            if text > 0 {
                upload.add(data.text);
            }
            if is_small && !is_idle {
                upload.count_small();
            }
            if data.ends_stream {
                upload.end(End::Whole);
            }
            // The padding is of no use to anybody.
            self.open_windows(index, data.counted - text);
        } else {
            // The window of the stream stays as it is, so that the rest never comes.
            self.open_window(data.counted);
        }
        match is_small {
            true if is_idle => self.charge(FRAME, now),
            true => self.charge(SMALL_FRAME, now),
            false => Ok(()),
        }
    }

    fn go_on_with_block(
        &mut self,
        more: &[u8],
        ends_block: bool,
        now: Instant,
        refused: Refused<'_>,
    ) -> Result<(), Fault> {
        // The reader passes on nothing else while a block is open.
        let Some(mut block) = self.block.take() else {
            return Ok(());
        };
        append(
            &mut block.bytes,
            more,
            self.limits.head_bytes.saturating_mul(2),
        );
        if ends_block {
            return self.headers(block.stream, block.ends_stream, &block.bytes, now, refused);
        }
        self.block = Some(block);
        Ok(())
    }

    /// Read a whole header block. Its headers go into the table of the decoder also when
    /// nobody wants them, or the next block could not be read.
    fn headers(
        &mut self,
        id: u32,
        ends_stream: bool,
        block: &[u8],
        now: Instant,
        refused: Refused<'_>,
    ) -> Result<(), Fault> {
        let headers = self.streams.headers(id, ends_stream);
        let mut room = ROOM.try_with(Cell::take).unwrap_or_default();
        let limits = fields::Limits {
            bytes: self.limits.head_bytes,
            fields: MOST_FIELDS,
        };
        let is_request = matches!(headers, Ok(Headers::Request));
        let is_trailer = matches!(headers, Ok(Headers::Trailers(_)));
        let mut trailers = Ok(());
        let unpacked = &mut room.unpacked;
        let count = self.decoder.read(block, &limits, unpacked, |field| {
            if is_request {
                let is_secret = field.is_never_indexed;
                room.fields.add(field.name, field.value, is_secret);
            } else if is_trailer && trailers.is_ok() {
                trailers = check_trailer(field.name, field.value);
            }
        });
        let over = count.map(|count| count.over(&limits));
        let is_head = room.fields.is_head();
        let head = match over {
            Ok(Some(Excess::Bytes)) => Err(Refusal::HeadTooLarge),
            Ok(Some(Excess::Fields)) => Err(Refusal::TooManyHeaders),
            _ if is_request => room.fields.finish(Version::HTTP_2),
            // Nobody looks at it.
            _ => Err(Refusal::Pseudo),
        };
        room.fields.clear();
        let _ = ROOM.try_with(|slot| slot.set(room));
        let over = over?;
        match headers? {
            Headers::Request => match head {
                Ok(head) => self.begin(id, ends_stream, head, refused),
                Err(refusal) => self.refuse_request(id, ends_stream, refusal, is_head, refused),
            },
            Headers::TooMany => self.turn_away(id, Unserved::Streams, refused),
            Headers::Late => self.charge(FRAME, now),
            Headers::Trailers(index) => {
                let broken = |refusal| Fault::Stream(id, Rule::Request(refusal));
                if over.is_some() {
                    return Err(broken(Refusal::TrailersTooLarge));
                }
                trailers.map_err(broken)?;
                self.streams.end(index)?;
                if let Some(upload) = &mut self.streams[index].work.upload {
                    upload.end(End::Whole);
                }
                Ok(())
            }
        }
    }

    /// Give a request to the application.
    fn begin(
        &mut self,
        id: u32,
        ends_stream: bool,
        head: request::Head,
        refused: Refused<'_>,
    ) -> Result<(), Fault> {
        if ends_stream && head.length.is_some_and(|length| length > 0) {
            let is_head = Some(head.request.method() == Method::HEAD);
            return self.refuse_request(id, ends_stream, Refusal::Length, is_head, refused);
        }
        if self.head_bytes + head.memory > MOST_HEADS {
            return self.turn_away(id, Unserved::Headers, refused);
        }
        self.head_bytes += head.memory;
        self.frames.earn(FOR_REQUEST);
        let length = if ends_stream { Some(0) } else { head.length };
        let (upload, feed) = Upload::new(length);
        let request = head.request;
        let priority = request.headers().get("priority");
        let priority = priority.map(|value| Priority::read(value.as_bytes()));
        self.has_priorities |= priority.is_some();
        let method = request.method().clone();
        let answer = (self.application)(request.map(|()| upload));
        let work = Work {
            answer: Answer::Waiting(Box::pin(answer), method),
            word: match &feed {
                Some(_) if head.expects_continue => Word::Owed,
                _ => Word::Done,
            },
            upload: feed.map(Incoming::new),
            is_awake: true,
            head_bytes: head.memory,
            is_refusal: false,
        };
        let served = self.turns;
        let stream = self.streams.open(id, head.length, !ends_stream, work);
        stream.priority = priority.unwrap_or_default();
        stream.served = served;
        Ok(())
    }

    /// There is no room for another request. The visitor may send it again.
    fn turn_away(&mut self, id: u32, limit: Unserved, refused: Refused<'_>) -> Result<(), Fault> {
        refused(limit);
        write::reset(&mut self.output.control, id, Code::RefusedStream);
        let spent = self.resets.spend(1);
        spent.map_err(|_| Limit::Resets.into())
    }

    /// Answer a request that is too large, or reset one that breaks a rule.
    fn refuse_request(
        &mut self,
        id: u32,
        ends_stream: bool,
        refusal: Refusal,
        is_head: Option<bool>,
        refused: Refused<'_>,
    ) -> Result<(), Fault> {
        let words = refused(Unserved::Rule(refusal));
        let status = match refusal {
            Refusal::HeadTooLarge
            | Refusal::TooManyHeaders
            | Refusal::TargetTooLong
            | Refusal::Method => status(refusal),
            _ => None,
        };
        let Some(status) = status else {
            write::reset(&mut self.output.control, id, Code::ProtocolError);
            let spent = self.resets.spend(2);
            return spent.map_err(|_| Limit::Resets.into());
        };
        let date = self.date.map(|date| date());
        // To a request that can be a HEAD, words would be a body that must not be there.
        let head = match words.zip(is_head) {
            Some((words, is_head)) => Head::worded(words, date, is_head),
            None => Head::refuse(status, date),
        };
        self.answer_with(id, ends_stream, head);
        Ok(())
    }

    fn answer_with(&mut self, id: u32, ends_stream: bool, head: Head<B>) {
        let work = Work {
            answer: Answer::Head(Box::new(head)),
            upload: None,
            word: Word::Done,
            is_awake: false,
            head_bytes: 0,
            is_refusal: true,
        };
        let served = self.turns;
        self.streams.open(id, None, !ends_stream, work).served = served;
    }

    /// The visitor gave up a request.
    fn reset(&mut self, index: usize, now: Instant) -> Result<(), Fault> {
        let is_answered = matches!(self.streams[index].work.answer, Answer::Done);
        self.close(index, now);
        if is_answered {
            return Ok(());
        }
        let spent = self.resets.spend(self.early.into());
        spent.map_err(|_| Limit::Resets.into())
    }

    /// Pass on what arrived of an upload, and open the windows for what was taken.
    /// Returns whether the word to go on has to leave.
    pub(super) fn poll_upload(&mut self, index: usize, is_called: bool) -> bool {
        let stream = &mut self.streams[index];
        let Some(upload) = &mut stream.work.upload else {
            return false;
        };
        if !is_called && !upload.is_new() {
            return false;
        }
        let waker = waker(&mut self.wakers, &self.news, stream.slot, From::Upload);
        let (taken, ended) = upload.poll(&mut Context::from_waker(waker));
        if ended.is_ready() {
            // The window of the stream stays as it is, so that no more of it comes.
            stream.work.upload = None;
            self.open_window(taken.bytes);
            self.frames.earn(taken.small_frames * SMALL_FRAME);
            return false;
        }
        let is_due = upload.is_hungry()
            && stream.work.word == Word::Owed
            && matches!(stream.work.answer, Answer::Waiting(..));
        if is_due {
            stream.work.word = Word::Due;
        }
        self.open_windows(index, taken.bytes);
        self.frames.earn(taken.small_frames * SMALL_FRAME);
        is_due
    }

    /// Bytes of a stream were taken, so the visitor can send more.
    fn open_windows(&mut self, index: usize, bytes: u32) {
        let stream = &mut self.streams[index];
        if stream.is_arriving {
            if let Some(by) = stream.receiving.took(bytes) {
                write::window_update(&mut self.output.control, stream.id, by);
            }
        }
        self.open_window(bytes);
    }

    /// The same for bytes that belong to no open stream.
    pub(super) fn open_window(&mut self, bytes: u32) {
        if let Some(by) = self.streams.receiving.took(bytes) {
            self.output.open_window(by);
        }
    }
}

/// Double only as far as the reader allows, even for a part of one byte.
fn append(bytes: &mut Vec<u8>, more: &[u8], most: usize) {
    let size = bytes.len() + more.len();
    if size > bytes.capacity() {
        let room = (2 * bytes.capacity()).clamp(size, most.max(size));
        bytes.reserve_exact(room - bytes.len());
    }
    bytes.extend_from_slice(more);
}

fn rule(error: frame::Error) -> frame::Rule {
    let (frame::Error::Connection(rule) | frame::Error::Stream(_, rule)) = error;
    rule
}
