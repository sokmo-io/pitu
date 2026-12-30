//! The bytes of an answer over HTTP/2 that the engine has and the client has not.
//!
//! hyper passes a part of an answer on as soon as one byte of it may leave, and forgets
//! the request with the last part. The rest then waits in memory for as long as the client
//! allows no more. This module counts those bytes until they leave, so that they have a
//! limit on their time and keep the place of their request.

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use hyper::body::{Body, Buf, Bytes, Frame, Incoming, SizeHint};
use pitu_http::patience::Patience;
use tokio::time::Instant;

use crate::server::{Place, Transfer};
use crate::streams::Streams;
use crate::watch::{Moment, Watch};

/// The bytes of one answer that wait for the client.
#[derive(Debug)]
pub struct Waiting {
    streams: Arc<Streams>,
    /// The most time that they get.
    longest: Duration,
    state: Mutex<State>,
    /// The upload of the same request, if it has one.
    upload: OnceLock<Weak<Mutex<Held>>>,
    /// Every queued part already keeps this stream's watch alive.
    pub(crate) place: OnceLock<Place>,
}

#[derive(Debug, Default)]
struct State {
    bytes: usize,
    /// By the clock of [`Streams::answer_time`].
    patience: Patience,
    /// The engine forgot the request, so only the connection watches the time.
    is_forgotten: bool,
    /// The request was given up, and only the application could have gone on.
    is_quiet: bool,
    /// Who waits for the last byte.
    waker: Option<Waker>,
}

impl Waiting {
    /// Count the bytes of one answer on this connection.
    pub fn new(streams: Arc<Streams>) -> Self {
        Self {
            longest: streams.patience(),
            streams,
            state: Mutex::default(),
            upload: OnceLock::new(),
            place: OnceLock::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The engine has these bytes now.
    fn began(&self, bytes: usize) {
        let now = self.streams.answer_time(Instant::now());
        let mut state = self.state();
        state.patience.wait(now);
        state.bytes += bytes;
        self.streams.answer_waits(bytes, state.bytes == bytes);
    }

    /// They left, or `is_lost` if nobody wants them any more.
    fn ended(&self, bytes: usize, is_lost: bool) {
        let now = self.streams.answer_time(Instant::now());
        let mut state = self.state();
        state.bytes = state.bytes.saturating_sub(bytes);
        if is_lost {
            self.streams.answer_lost(bytes);
        } else {
            state.patience.moved(bytes, now);
            if state.is_forgotten {
                self.streams.forgotten_moved(bytes);
            }
        }
        if state.bytes > 0 {
            return;
        }
        // The time of the wait stays counted, or else many small parts would each start
        // it again.
        state.patience.pause(now);
        self.streams.answer_left(state.is_forgotten);
        state.is_forgotten = false;
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    /// Keep hold of the upload of this request, so that it can end with the request.
    pub fn hold(&self, body: Incoming) -> Upload {
        #[cfg(test)]
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        let upload = Arc::new(Mutex::new(Held {
            body: Some(body),
            ..Held::default()
        }));
        let _ = self.upload.set(Arc::downgrade(&upload));
        Upload(upload)
    }

    /// Who knows whether the application wants more of the upload, if there is one.
    pub(crate) fn passed_on_by(&self, transfer: &Arc<Transfer>) {
        if let Some(upload) = self.upload.get().and_then(Weak::upgrade) {
            held(&upload).transfer = Arc::downgrade(transfer);
        }
    }

    /// No byte moved for too long until `now`, so the request is given up, and nobody gets
    /// more of its upload. The client could have gone on if a part of the answer waits, or
    /// if it did not send what the application wants.
    pub fn give_up(&self, now: Moment) {
        let mut is_wanted = false;
        let upload = self.upload.get().and_then(Weak::upgrade);
        let upload = upload.map(|upload| {
            let mut upload = held(&upload);
            let transfer = upload.transfer.upgrade();
            is_wanted = transfer.is_some_and(|transfer| transfer.waits_for_client(now));
            std::mem::take(&mut *upload)
        });
        let Held { body, waker, .. } = upload.unwrap_or_default();
        let mut state = self.state();
        state.is_quiet = state.bytes == 0 && !is_wanted;
        drop(state);
        // The engine has a lock of its own, so not under this one.
        drop(body);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Whether the request was given up because its application was quiet.
    pub fn is_quiet(&self) -> bool {
        self.state().is_quiet
    }

    /// The engine forgot the request. What waits belongs to the connection now.
    pub fn forget(&self) {
        let mut state = self.state();
        if state.bytes > 0 && !state.is_forgotten {
            state.is_forgotten = true;
            self.streams.answer_forgotten();
        }
    }

    /// Ready when all bytes left.
    pub fn poll_empty(&self, cx: &Context<'_>) -> Poll<()> {
        let mut state = self.state();
        if state.bytes == 0 {
            return Poll::Ready(());
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// When to give the request up, if the client does not take enough before that.
    pub fn deadline(&self) -> Option<Instant> {
        let deadline = self.state().patience.deadline(self.longest)?;
        Some(self.streams.answer_ends(Instant::now(), deadline))
    }

    /// See [`Streams::has_room`].
    pub fn fits(&self, size: u64) -> bool {
        self.streams.has_room(size)
    }
}

/// The upload of a request that can end before it is complete.
///
/// h2 resets a stream when nobody holds any side of it. An application can answer before
/// it has the whole request, and who passes on the rest would hold the stream.
#[derive(Debug)]
pub struct Upload(Arc<Mutex<Held>>);

#[derive(Debug, Default)]
struct Held {
    /// `None` once the request is given up.
    body: Option<Incoming>,
    /// Who waits for more of it. It stays while the application takes nothing.
    waker: Option<Waker>,
    /// The way to the application. Weak, or it would keep the place of the request.
    transfer: Weak<Transfer>,
}

fn held(upload: &Mutex<Held>) -> MutexGuard<'_, Held> {
    #[cfg(test)]
    LOCKS.set(LOCKS.get() + 1);
    upload.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Body for Upload {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let Held { body, waker, .. } = &mut *held(&self.0);
        let Some(body) = body else {
            return Poll::Ready(Some(Err("the request was given up".into())));
        };
        if !waker.as_ref().is_some_and(|old| old.will_wake(cx.waker())) {
            *waker = Some(cx.waker().clone());
        }
        let frame = ready!(Pin::new(body).poll_frame(cx));
        Poll::Ready(frame.map(|frame| frame.map_err(Into::into)))
    }

    fn is_end_stream(&self) -> bool {
        let held = held(&self.0);
        held.body.as_ref().is_some_and(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        let held = held(&self.0);
        held.body.as_ref().map(Body::size_hint).unwrap_or_default()
    }
}

/// A part of an answer. It counts as waiting until its last byte left.
#[derive(Debug)]
pub struct Part<P> {
    bytes: Bytes,
    watch: Arc<Watch>,
    /// What the request keeps until then.
    _place: P,
}

impl<P> Part<P> {
    /// Count `bytes` of the answer that belongs to `watch`, and keep `place` until they
    /// left.
    pub fn new(bytes: Bytes, watch: Arc<Watch>, place: P) -> Self {
        if let Some(waiting) = watch.waiting().filter(|_| !bytes.is_empty()) {
            waiting.began(bytes.len());
        }
        Self {
            bytes,
            watch,
            _place: place,
        }
    }
}

impl<P> Buf for Part<P> {
    fn remaining(&self) -> usize {
        self.bytes.len()
    }

    fn chunk(&self) -> &[u8] {
        &self.bytes
    }

    /// The engine calls this for the bytes that the socket took.
    fn advance(&mut self, count: usize) {
        self.bytes.advance(count);
        if let Some(waiting) = self.watch.waiting().filter(|_| count > 0) {
            waiting.ended(count, false);
            self.watch.body_sent();
        }
    }
}

impl<P> Drop for Part<P> {
    fn drop(&mut self) {
        if let Some(waiting) = self.watch.waiting().filter(|_| !self.bytes.is_empty()) {
            waiting.ended(self.bytes.len(), true);
        }
    }
}

/// The earlier one of two deadlines.
pub fn earlier(one: Option<Instant>, other: Option<Instant>) -> Option<Instant> {
    one.into_iter().chain(other).min()
}

#[cfg(test)]
mod tests {
    use pitu_http::patience::Longest;
    use tokio::time::advance;

    use super::*;
    use crate::config::Server;
    use crate::watch::Observe;

    const SECOND: Duration = Duration::from_secs(1);

    fn watch(streams: &Arc<Streams>) -> Arc<Watch> {
        Arc::new(Watch::of_answer(&Server::default(), Arc::clone(streams)))
    }

    fn part(watch: &Arc<Watch>, size: usize) -> Part<()> {
        Part::new(vec![0; size].into(), Arc::clone(watch), ())
    }

    /// Seconds until the request is given up.
    fn left(watch: &Watch) -> Option<u64> {
        let deadline = watch.waiting().unwrap().deadline()?;
        Some((deadline - Instant::now()).as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_part_that_waits_uses_up_time() {
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
        let watch = watch(&streams);
        assert_eq!(left(&watch), None);
        drop(part(&watch, 0));
        assert_eq!(left(&watch), None);
        let mut first = part(&watch, 50_000);
        advance(SECOND * 20).await;
        let second = part(&watch, 10);
        assert_eq!(left(&watch), Some(40));
        // A few bytes buy nothing, and 30,000 all of the time.
        first.advance(29_999);
        assert_eq!(left(&watch), Some(40));
        first.advance(1);
        assert_eq!(left(&watch), Some(60));
        advance(SECOND * 10).await;
        first.advance(20_000);
        assert_eq!((first.remaining(), left(&watch)), (0, Some(50)));
        drop(first);
        drop(second);
        assert_eq!(left(&watch), None);
        // The application was quiet for long, and the time before that still counts.
        advance(SECOND * 1_000).await;
        let _third = part(&watch, 10);
        assert_eq!(left(&watch), Some(50));
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_of_a_request_runs_slowly_while_the_connection_is_the_reason() {
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
        let watch = watch(&streams);
        let _part = part(&watch, 10);
        advance(SECOND * 20).await;
        streams.blocked();
        // The connection can go on at once, so this is the least that it still has.
        for expected in [30, 20, 10] {
            advance(SECOND * 100).await;
            assert_eq!(left(&watch), Some(expected));
        }
        streams.caught_up();
        advance(SECOND * 5).await;
        assert_eq!(left(&watch), Some(5));
        streams.blocked();
        advance(SECOND * 49).await;
        assert!(watch.waiting().unwrap().deadline().unwrap() > Instant::now());
        advance(SECOND).await;
        assert!(watch.waiting().unwrap().deadline().unwrap() <= Instant::now());
    }

    #[tokio::test(start_paused = true)]
    async fn only_its_own_bytes_buy_time_for_a_forgotten_answer() {
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
        let left = || {
            let cx = Context::from_waker(Waker::noop());
            let deadline = streams.deadline(&cx, || SECOND, || SECOND)?;
            Some((deadline - Instant::now()).as_secs())
        };
        let forgotten = watch(&streams);
        let mut stuck = part(&forgotten, 50_000);
        forgotten.waiting().unwrap().forget();
        assert_eq!(left(), Some(60));
        advance(SECOND * 50).await;
        part(&watch(&streams), 1 << 20).advance(1 << 20);
        assert_eq!(left(), Some(10));
        stuck.advance(30_000);
        assert_eq!(left(), Some(60));
        // The next one starts again.
        advance(SECOND * 50).await;
        stuck.advance(20_000);
        let _next = part(&forgotten, 10);
        forgotten.waiting().unwrap().forget();
        assert_eq!(left(), Some(60));
    }

    #[tokio::test]
    async fn the_last_byte_wakes_who_waits_for_it() {
        let streams = Arc::new(Streams::new(&Server::default(), Longest::default(), false));
        let watch = watch(&streams);
        let waiting = watch.waiting().unwrap();
        let cx = Context::from_waker(Waker::noop());
        assert!(waiting.poll_empty(&cx).is_ready());
        let mut part = part(&watch, 3);
        assert!(waiting.poll_empty(&cx).is_pending());
        part.advance(2);
        assert!(waiting.poll_empty(&cx).is_pending());
        assert!(waiting.state().waker.is_some());
        part.advance(1);
        assert!(waiting.state().waker.is_none());
        assert!(waiting.poll_empty(&cx).is_ready());
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static LOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
