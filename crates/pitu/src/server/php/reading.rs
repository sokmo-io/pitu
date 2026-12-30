//! Reading ahead while there is room for the request, the site and the server.
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, SizeHint};
use pitu_http::Error;
use tokio::time::{Sleep, sleep};

use super::{AHEAD, FOR_ANSWERS, FromPhp, PART, Reading, advance, counted, length, take};

/// How often a reader without room looks again. Its visitor wakes it at once, so this only says
/// how much longer PHP is busy when the room comes from somebody else.
const RETRY: Duration = Duration::from_millis(100);

impl Reading {
    pub(super) async fn read(&mut self) -> bool {
        // A form, a part with an engine or another site can give back room without waking
        // this visitor. Only readers short of shared room need a timer.
        let mut retry = pin!(None::<Sleep>);
        poll_fn(|cx| {
            if let Some(whole) = ready!(self.poll_answer(cx)) {
                return Poll::Ready(whole);
            }
            loop {
                if let Some(timer) = retry.as_mut().as_pin_mut() {
                    ready!(timer.poll(cx));
                }
                retry.set(Some(sleep(RETRY)));
            }
        })
        .await
    }

    fn room(&mut self, most: usize) -> bool {
        let passing = self.gateway.load.passing.count();
        self.ahead
            .reserve(most, FOR_ANSWERS.saturating_sub(passing))
    }

    /// Only a shortage of shared room needs another look without a wake from the visitor.
    pub(super) fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<Option<bool>> {
        loop {
            if self.exchange.is_end_stream() {
                return Poll::Ready(Some(self.end(Ok(()))));
            }
            let mut state = self.waiting.state();
            if state.is_gone {
                return Poll::Ready(Some(false));
            }
            state.reading = Some(cx.waker().clone());
            // What came with the head is here already. Whoever asks for a part always
            // gets it, or nothing would ever go on.
            let direct = state.parts.is_empty() && state.visitor.is_some();
            let mut first = self
                .first
                .take()
                .or_else(|| direct.then(|| self.gateway.load.for_php.hold(0)));
            let most = AHEAD.saturating_sub(state.bytes).min(PART);
            drop(state);
            if first.is_none() && (most == 0 || !self.room(most)) {
                let sent = advance(&mut *self.exchange, &self.transfer, cx, |exchange, cx| {
                    exchange.poll_upload(cx)
                });
                return match sent {
                    Poll::Ready(Err(error)) => Poll::Ready(Some(self.end(Err(error)))),
                    _ if most == 0 => Poll::Pending,
                    _ => Poll::Ready(None),
                };
            }
            self.exchange.limit_parts(most);
            let part = advance(&mut *self.exchange, &self.transfer, cx, |exchange, cx| {
                exchange.poll_data(cx)
            });
            self.report(false);
            if !matches!(part, Poll::Ready(Some(Ok(_)))) {
                self.ahead.clear();
            }
            match ready!(part) {
                Some(Ok(part)) => {
                    self.waiting.change(|state| {
                        if let Some(held) = &mut first {
                            held.shrink(part.len());
                        } else {
                            self.ahead.queue(&mut state.ahead, part.len());
                        }
                        state.bytes += part.len();
                        state.parts.push_back((part, first));
                    });
                }
                Some(Err(error)) => return Poll::Ready(Some(self.end(Err(error)))),
                None => return Poll::Ready(Some(self.end(Ok(())))),
            }
        }
    }

    fn end(&self, end: Result<(), Error>) -> bool {
        let is_whole = end.is_ok();
        self.waiting.change(|state| {
            state.end = Some(end);
        });
        is_whole
    }
}

impl Body for FromPhp {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let mut state = self.waiting.state();
        if let Some((first, held)) = state.parts.front_mut() {
            let part = take(first, self.most);
            let is_gone = first.is_empty();
            if let Some(held) = held {
                held.shrink(first.len());
            } else {
                state.ahead.give_back(part.len());
            }
            state.bytes -= part.len();
            // Room for more is there with whole parts, so the task sleeps until then.
            let reading = if is_gone {
                state.parts.pop_front();
                state.reading.take()
            } else {
                None
            };
            drop(state);
            if let Some(reading) = reading {
                reading.wake();
            }
            if let Some(left) = self.size.exact() {
                self.size.set_exact(left.saturating_sub(length(&part)));
            }
            // An engine can hold it for as long as the visitor takes nothing.
            let held = self.gateway.load.passing.hold(part.len());
            let part = counted(part, held);
            return Poll::Ready(Some(Ok(Frame::data(part))));
        }
        if let Some(end) = &mut state.end {
            return Poll::Ready(std::mem::replace(end, Ok(())).err().map(Err));
        }
        state.visitor = Some(cx.waker().clone());
        // Nothing may be read ahead now, but whoever asks for a part gets it.
        let reading = state.reading.take();
        drop(state);
        if let Some(reading) = reading {
            reading.wake();
        }
        Poll::Pending
    }

    fn is_end_stream(&self) -> bool {
        self.size.exact() == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.size
    }
}

impl Drop for FromPhp {
    fn drop(&mut self) {
        let mut state = self.waiting.state();
        state.is_gone = true;
        state.ahead.clear();
        let parts = std::mem::take(&mut state.parts);
        state.is_dropped = !parts.is_empty();
        let reading = state.reading.take();
        drop(state);
        drop(parts);
        if let Some(reading) = reading {
            reading.wake();
        }
    }
}
