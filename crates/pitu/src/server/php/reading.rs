//! Reading ahead while there is room for the request, the site and the server.
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, SizeHint};
use pitu_http::Error;
use tokio::time::{Sleep, sleep};

use super::{AHEAD, FOR_ANSWERS, FromPhp, PART, Reading, State, advance, counted, length, take};
use crate::load::{Ahead, Held, Load};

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
            let first = self
                .first
                .take()
                .or_else(|| state.direct(&self.gateway.load));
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
                    self.waiting
                        .change(|state| state.queue(part, first, &mut self.ahead));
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

impl State {
    fn direct(&self, load: &Load) -> Option<Held> {
        (self.parts.is_empty() && self.visitor.is_some()).then(|| load.passing.hold(0))
    }

    fn queue(&mut self, part: Bytes, mut first: Option<Held>, ahead: &mut Ahead) {
        if let Some(held) = &mut first {
            // A part on demand has no size until PHP gives it to us.
            held.set(part.len());
        } else {
            ahead.queue(&mut self.ahead, part.len());
        }
        self.bytes += part.len();
        self.parts.push_back((part, first));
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
            let held = if let Some(held) = held {
                Some(held.split(part.len()))
            } else {
                state.ahead.give_back(part.len());
                None
            };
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
            let held = held.unwrap_or_else(|| self.gateway.load.passing.hold(part.len()));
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::task::Waker;

    use super::*;
    use crate::server::gateway::tests::gateway_at;

    #[test]
    fn a_part_on_demand_counts_once_across_the_queue_and_the_engine() {
        let (gateway, _, route) = gateway_at("", 8001);
        let gateway = Arc::new(gateway);
        let load = &gateway.load;
        let _forms = load.for_php.hold(FOR_ANSWERS);
        let mut visitor = FromPhp {
            waiting: Arc::default(),
            most: 1024,
            size: SizeHint::default(),
            gateway: Arc::clone(&gateway),
            owner: route.owner,
        };
        let mut cx = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut visitor).poll_frame(&mut cx).is_pending());
        visitor.waiting.change(|state| {
            let direct = state.direct(load).unwrap();
            state.queue(
                vec![0; 32 * 1024].into(),
                Some(direct),
                &mut Ahead::default(),
            );
        });
        assert_eq!(load.passing.count(), 32 * 1024);
        let Poll::Ready(Some(Ok(frame))) = Pin::new(&mut visitor).poll_frame(&mut cx) else {
            panic!("the visitor asked for a part");
        };
        assert_eq!(frame.data_ref().unwrap().len(), 1024);
        assert_eq!(load.passing.count(), 32 * 1024);
        drop(frame);
        assert_eq!(load.passing.count(), 31 * 1024);
        drop(visitor);
        assert_eq!(load.passing.count(), 0);
        assert_eq!(load.for_php.count(), FOR_ANSWERS);
    }
}
