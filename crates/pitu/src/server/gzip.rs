//! Compression below Reply. Only bytes handed to the engine count as progress.

mod copies;
mod encoder;
mod pool;

use std::io;
use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

pub(super) use copies::Copies;
use encoder::Action;
use http::Response;
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, SizeHint};
use tokio::time::Instant;

use super::reply::{Part, poll_data};
use super::{Answer, BoxError, Gateway, php};
use crate::compression::{Encoding, Offer, encoded};
use crate::config::Site;
use crate::files::answer::Facts;
use crate::files::folder::Folder;
use crate::files::path::Wanted;
use crate::load::Gauge;
use crate::watch::Alarm;
use pool::Loan;
pub(super) use pool::Pool;

const TURN: usize = 64 * 1024;
const OUTPUT: usize = 16 * 1024;
const INTERVAL: Duration = Duration::from_millis(100);

impl Gateway {
    pub(super) fn compress(&self, response: &mut Response<Answer>, offer: Option<&Offer>) {
        let Some(offer) = offer else { return };
        let length = response.body().size_hint().exact();
        let Some(encoding) = offer.prepare(response, length) else {
            return;
        };
        if response.body().is_end_stream() {
            return;
        }
        self.encode(response, encoding);
    }

    pub(super) fn compress_file(
        &self,
        response: &mut Response<Answer>,
        offer: &Offer,
        site: &Site,
        folder: &Arc<Folder>,
        wanted: &Wanted,
        facts: Facts,
    ) {
        let length = response.body().size_hint().exact();
        let Some(encoding) = offer.prepare(response, length) else {
            return;
        };
        match self.copies.find(site, folder, wanted, facts, encoding) {
            Some(copies::CopyOf::Plain) => {}
            Some(copies::CopyOf::Encoded(output)) => {
                encoded(response.headers_mut(), encoding, Some(output.len()));
                *response.body_mut() = Answer::Compressed(Box::new(Compressed {
                    source: Answer::Text(Full::default()),
                    stream: None,
                    output,
                    room: usize::MAX,
                }));
            }
            None => self.encode(response, encoding),
        }
    }

    fn encode(&self, response: &mut Response<Answer>, encoding: Encoding) {
        let Some(loan) = self.compressors.take(self.core, encoding) else {
            return;
        };
        let Ok(buffer) = buffer(OUTPUT) else { return };
        let body = mem::replace(response.body_mut(), Answer::Text(Full::default()));
        let flush = !matches!(body, Answer::File(_) | Answer::Text(_));
        let php = matches!(body, Answer::Whole(_) | Answer::Php(_)).then_some(&self.load.passing);
        let (compressed, changed) = Compressed::start(body, loan, buffer, flush, php);
        if changed {
            encoded(response.headers_mut(), encoding, compressed.whole());
        }
        *response.body_mut() = Answer::Compressed(Box::new(compressed));
    }
}

fn buffer(size: usize) -> Result<Vec<u8>, io::Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(io::Error::other)?;
    bytes.resize(size, 0);
    Ok(bytes)
}

pub(super) struct Compressed<B> {
    pub(super) source: B,
    // None for a complete answer, including one that did not get smaller.
    stream: Option<Stream>,
    output: Bytes,
    room: usize,
}

impl<B: Body<Data = Bytes, Error = BoxError> + Unpin> Compressed<B> {
    fn start(
        mut source: B,
        loan: Loan,
        buffer: Vec<u8>,
        flush: bool,
        php: Option<&Arc<Gauge>>,
    ) -> (Self, bool) {
        let mut stream = Stream {
            loan,
            buffer,
            input: Bytes::new(),
            stage: Stage::Read,
            remaining: source.size_hint().exact(),
            flush,
            dirty: false,
            next: None,
            alarm: Alarm::default(),
        };
        // Look only once. Waiting or gathering a second part would delay the head.
        let mut cx = Context::from_waker(Waker::noop());
        if stream.remaining.is_none_or(|n| n <= TURN as u64) {
            match poll_data(&mut source, &mut cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    let input = frame.into_data().unwrap_or_default();
                    if input.len() <= TURN
                        && source.is_end_stream()
                        && stream.remaining.is_none_or(|len| len == input.len() as u64)
                    {
                        let smaller = stream.whole(&input);
                        let changed = smaller.is_some();
                        let output = match (smaller, php) {
                            (Some(bytes), Some(count)) => {
                                php::counted(bytes, count.hold(input.len()))
                            }
                            (Some(bytes), None) => bytes,
                            (None, _) => input,
                        };
                        return (
                            Self {
                                source,
                                stream: None,
                                output,
                                room: usize::MAX,
                            },
                            changed,
                        );
                    }
                    stream.input = input;
                }
                Poll::Ready(Some(Err(error))) => stream.stage = Stage::Failed(Some(error)),
                Poll::Ready(None) if stream.remaining.is_some_and(|len| len > 0) => {
                    stream.stage = Stage::Failed(Some("short source".into()));
                }
                Poll::Ready(None) => {
                    return (
                        Self {
                            source,
                            stream: None,
                            output: Bytes::new(),
                            room: usize::MAX,
                        },
                        false,
                    );
                }
                Poll::Pending => {}
            }
        }
        (
            Self {
                source,
                stream: Some(stream),
                output: Bytes::new(),
                room: usize::MAX,
            },
            true,
        )
    }

    fn whole(&self) -> Option<usize> {
        self.stream.is_none().then_some(self.output.len())
    }

    pub(super) fn limit_parts(&mut self, bytes: usize) {
        self.room = bytes;
    }
}

impl<B: Body<Data = Bytes, Error = BoxError> + Unpin> Body for Compressed<B> {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Part<Self>> {
        let this = self.get_mut();
        if this.output.is_empty() {
            if let Some(stream) = &mut this.stream {
                match ready!(stream.part(&mut this.source, cx)) {
                    Ok(output) => this.output = output,
                    Err(error) => {
                        stream.stage = Stage::Failed(None);
                        return Poll::Ready(Some(Err(error)));
                    }
                }
            }
        }
        if this.output.is_empty() {
            return Poll::Ready(None);
        }
        let bytes = if this.output.len() <= this.room {
            mem::take(&mut this.output)
        } else {
            this.output.split_to(this.room)
        };
        Poll::Ready(Some(Ok(Frame::data(bytes))))
    }

    fn size_hint(&self) -> SizeHint {
        self.whole()
            .map_or_else(SizeHint::default, |n| SizeHint::with_exact(n as u64))
    }

    fn is_end_stream(&self) -> bool {
        self.output.is_empty()
            && self
                .stream
                .as_ref()
                .is_none_or(|s| matches!(s.stage, Stage::Done))
    }
}

enum Stage {
    Read,
    Flush,
    Finish,
    Done,
    Failed(Option<BoxError>),
}

struct Stream {
    loan: Loan,
    input: Bytes,
    buffer: Vec<u8>,
    stage: Stage,
    remaining: Option<u64>,
    flush: bool,
    dirty: bool,
    next: Option<Instant>,
    alarm: Alarm,
}

impl Stream {
    /// The original is still available if encoding fails or saves nothing.
    fn whole(&mut self, input: &[u8]) -> Option<Bytes> {
        if input.len() > self.buffer.len() {
            self.buffer
                .try_reserve_exact(input.len() - self.buffer.len())
                .ok()?;
            self.buffer.resize(input.len(), 0);
        }
        let result = self
            .loan
            .encoder()
            .step(input, &mut self.buffer, Action::Finish)
            .ok()?;
        let size = result.made;
        if !result.complete || result.used != input.len() || size >= input.len() {
            return None;
        }
        Some(Bytes::copy_from_slice(&self.buffer[..size]))
    }

    fn pause(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if !self.flush || !self.dirty {
            return Poll::Pending;
        }
        if let Some(deadline) = self.next {
            if deadline > Instant::now() {
                ready!(self.alarm.poll(cx, deadline));
            }
        }
        self.stage = Stage::Flush;
        Poll::Ready(())
    }

    fn encode(
        &mut self,
        left: usize,
        written: usize,
        how: Action,
    ) -> Result<encoder::Progress, BoxError> {
        if self.buffer.is_empty() {
            self.buffer = buffer(OUTPUT)?;
        }
        let available = left.min(self.input.len());
        let progress =
            self.loan
                .encoder()
                .step(&self.input[..available], &mut self.buffer[written..], how)?;
        let used = progress.used;
        if let Some(remaining) = &mut self.remaining {
            *remaining = remaining
                .checked_sub(used as u64)
                .ok_or("wrong source length")?;
        }
        self.input = if used == self.input.len() {
            Bytes::new()
        } else {
            self.input.slice(used..)
        };
        self.dirty |= used > 0;
        Ok(progress)
    }

    fn part<B: Body<Data = Bytes, Error = BoxError> + Unpin>(
        &mut self,
        source: &mut B,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Bytes, BoxError>> {
        let mut left = TURN;
        let mut written = 0;
        loop {
            if matches!(self.stage, Stage::Read) && self.input.is_empty() {
                if left == 0 {
                    cx.waker().wake_by_ref();
                    break;
                }
                match poll_data(source, cx) {
                    Poll::Ready(Some(Ok(frame))) => {
                        self.input = frame.into_data().unwrap_or_default();
                        if self.input.is_empty() {
                            left -= 1;
                            continue;
                        }
                    }
                    Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
                    Poll::Ready(None) => {
                        if self.remaining.is_some_and(|left| left != 0) {
                            return Poll::Ready(Err("wrong source length".into()));
                        }
                        self.stage = Stage::Finish;
                    }
                    Poll::Pending => {
                        if self.pause(cx).is_pending() {
                            break;
                        }
                    }
                }
            }
            let how = match self.stage {
                Stage::Read => Action::Write,
                Stage::Finish => Action::Finish,
                Stage::Flush => Action::Flush,
                Stage::Done => break,
                Stage::Failed(ref mut error) => {
                    return Poll::Ready(Err(error
                        .take()
                        .unwrap_or_else(|| "compression failed".into())));
                }
            };
            let encoder::Progress {
                used,
                made,
                complete,
            } = self.encode(left, written, how)?;
            left -= used;
            written += made;
            if complete && how == Action::Finish {
                self.stage = Stage::Done;
                break;
            }
            if complete && how == Action::Flush {
                self.stage = Stage::Read;
                self.dirty = false;
                self.next = Some(Instant::now() + INTERVAL);
                break;
            }
            if written == OUTPUT {
                break;
            }
            if used == 0 && made == 0 {
                return Poll::Ready(Err("compressor made no progress".into()));
            }
            if left == 0 {
                cx.waker().wake_by_ref();
                break;
            }
        }
        if written == 0 && !matches!(self.stage, Stage::Done) {
            return Poll::Pending;
        }
        if written < OUTPUT / 2 {
            // A visitor who does not read can leave many flushed parts in the engine. Each would hold
            // the whole buffer.
            return Poll::Ready(Ok(Bytes::copy_from_slice(&self.buffer[..written])));
        }
        self.buffer.truncate(written);
        Poll::Ready(Ok(mem::take(&mut self.buffer).into()))
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod wire;
