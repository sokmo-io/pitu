//! The clock and the sockets that feed [`Activity`].
//!
//! All waiting goes through tokio's clock, which a test can pause.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep, sleep_until};

use crate::config::Server;
use crate::limits::{Activity, LONG_HOLD, Pace, Shared};
use crate::parts::{Waiting, earlier};
use crate::streams::Streams;

/// The activity of an HTTP/1.1 connection, shared by its socket and its bodies.
/// Over HTTP/2, the activity of one request.
#[derive(Debug)]
pub struct Watch {
    expired: AtomicBool,
    activity: Mutex<Activity>,
    /// Only over HTTP/2. The socket belongs to other requests too, so the bodies report
    /// bytes.
    uploads: Option<Arc<Uploads>>,
    /// Only over HTTP/2 with hyper. The other engine watches the time of its answers.
    waiting: Option<Waiting>,
}

/// The clocks shared by all requests on one HTTP/2 connection.
#[derive(Debug, Default)]
pub struct Uploads {
    pace: Mutex<Shared>,
    expired: AtomicBool,
}

impl Uploads {
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> u32 {
        self.shared().waiting()
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.pace.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection alarm cannot identify a single request.
    pub(crate) fn expire_connection(&self) {
        self.expired.store(true, Relaxed);
    }

    fn begin(&self) -> Moment {
        let mut shared = self.shared();
        let now = Instant::now();
        let upload = shared.window.read(now);
        shared.begin(upload);
        Moment { now, upload }
    }

    /// The window that they share is used up, or open again.
    pub fn set_held(&self, is_held: bool) {
        self.shared().window.set(Instant::now(), is_held);
    }
}

/// One pending read. Releasing it also covers cancellation and application backpressure.
#[derive(Debug)]
pub(crate) struct Read {
    pub since: Moment,
    uploads: Option<Arc<Uploads>>,
    counted: bool,
}

impl Read {
    /// The earliest end if no more bytes arrive on the connection.
    pub(crate) fn pace_ends(&self, pace: &Pace) -> Instant {
        let since = self.since.upload;
        let Some(uploads) = &self.uploads else {
            return since + pace.credit();
        };
        let shared = uploads.shared();
        let end = if self.counted {
            shared.deadline(since, pace)
        } else {
            since + pace.credit()
        };
        shared.window.reaches(Instant::now(), end)
    }

    /// A read ahead of a blocked write only counts once the application takes more.
    pub fn wanted(&mut self) {
        if let Some(uploads) = self.uploads.as_ref().filter(|_| !self.counted) {
            self.since = uploads.begin();
            self.counted = true;
        }
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if let Some(uploads) = self.uploads.as_ref().filter(|_| self.counted) {
            let mut shared = uploads.shared();
            let now = shared.window.read(Instant::now());
            shared.leave(now);
        }
    }
}

/// A moment by two clocks.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    now: Instant,
    /// By the clock for the pace of uploads. See [`crate::limits::Hold`].
    pub upload: Instant,
}

impl Moment {
    /// Whether the visitor sent nothing since an `earlier` moment because it was not
    /// allowed to.
    pub fn was_held_since(self, earlier: Self) -> bool {
        let time = self.now - earlier.now;
        let held = time.saturating_sub(self.upload - earlier.upload);
        held > LONG_HOLD.min(time / 2)
    }
}

impl Watch {
    /// Watch a connection that was just accepted.
    pub fn new(server: &Server) -> Self {
        Self {
            expired: AtomicBool::new(false),
            activity: Mutex::new(Activity::new(Instant::now(), server)),
            uploads: None,
            waiting: None,
        }
    }

    // A stream has its own watch. Over HTTP/1.1 expiry ends the connection.
    pub(crate) fn expire(&self) {
        self.expired.store(true, Relaxed);
    }

    pub(crate) fn expired(&self) -> bool {
        self.expired.load(Relaxed)
    }

    pub(crate) fn connection_expired(&self) -> bool {
        self.uploads
            .as_ref()
            .is_some_and(|shared| shared.expired.load(Relaxed))
    }

    /// Watch one request of a connection that has several.
    pub fn of_request(server: &Server, uploads: Arc<Uploads>) -> Self {
        Self {
            uploads: Some(uploads),
            ..Self::new(server)
        }
    }

    /// The same for an engine that does not watch what waits of its answers.
    pub fn of_answer(server: &Server, streams: Arc<Streams>) -> Self {
        let uploads = Arc::clone(streams.uploads());
        Self {
            waiting: Some(Waiting::new(streams)),
            ..Self::of_request(server, uploads)
        }
    }

    /// The bytes of the answer that wait for the client, if somebody counts them.
    pub fn waiting(&self) -> Option<&Waiting> {
        self.waiting.as_ref()
    }

    /// See [`Activity::limit_patience`].
    pub fn limit_patience(&self, longest: Option<Duration>) {
        self.activity().limit_patience(longest);
    }

    fn activity(&self) -> MutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The time for the pace of an upload.
    pub fn upload_time(&self) -> Moment {
        let now = Instant::now();
        let uploads = self.uploads.as_ref();
        Moment {
            now,
            upload: uploads.map_or(now, |uploads| uploads.shared().window.read(now)),
        }
    }

    pub(crate) fn read(&self, collects: bool) -> Read {
        let wanted = self.uploads.as_ref().filter(|_| !collects);
        Read {
            since: wanted.map_or_else(|| self.upload_time(), |uploads| uploads.begin()),
            uploads: self.uploads.clone(),
            counted: wanted.is_some(),
        }
    }

    /// Charge only the part of this wait that the other uploads did not cover.
    pub(crate) fn arrived(&self, mut read: Option<Read>, pace: &mut Pace, bytes: usize) {
        let Some(uploads) = &self.uploads else {
            let waited = read.map_or(Duration::ZERO, |read| read.since.upload.elapsed());
            pace.arrived(waited, bytes);
            return;
        };
        let mut shared = uploads.shared();
        let now = shared.window.read(Instant::now());
        match read.as_mut() {
            Some(read) if !read.counted => pace.arrived(now - read.since.upload, bytes),
            Some(read) => {
                shared.arrived(now, Some(read.since.upload), pace, bytes);
                shared.leave(now);
                read.counted = false;
            }
            None => shared.arrived(now, None, pace, bytes),
        }
    }

    /// A part of the request body arrived.
    pub fn body_received(&self) {
        if self.uploads.is_some() {
            self.activity().received(Instant::now());
        }
    }

    /// The client took a part of the response body.
    pub fn body_sent(&self) {
        if self.uploads.is_some() {
            self.activity().sent(Instant::now(), 0);
        }
    }

    /// See [`Activity::passed_on`].
    pub fn passed_on(&self) {
        self.activity().passed_on();
    }

    /// Whether the last response was complete, and its limit on time without a
    /// byte.
    pub fn result(&self) -> (bool, Duration) {
        self.activity().result()
    }

    /// See [`Activity::is_refused`].
    pub fn is_refused(&self) -> bool {
        self.activity().is_refused()
    }

    /// See [`Activity::deadline`].
    pub fn deadline(&self) -> Option<Instant> {
        let deadline = self.activity().deadline(Instant::now);
        let waiting = self.waiting.as_ref().and_then(Waiting::deadline);
        earlier(deadline, waiting)
    }

    /// The same where a head can arrive. See [`Activity::limit_head`].
    pub fn deadline_with(&self, head_time: impl FnOnce() -> Duration) -> Option<Instant> {
        let mut activity = self.activity();
        activity.limit_head(head_time);
        activity.deadline(Instant::now)
    }

    /// See [`Activity::rest`].
    pub fn rest(&self) -> Option<Instant> {
        self.activity().rest()
    }

    /// See [`Activity::asked`].
    pub fn asked(&self, has_body: bool, server: &Server) {
        self.activity().asked(Instant::now(), has_body, server);
    }

    /// See [`Activity::body_ended`].
    pub fn body_ended(&self) {
        self.activity().body_ended(Instant::now);
    }

    /// See [`Activity::upload_began`].
    pub fn upload_began(&self) -> u32 {
        if let Some(uploads) = &self.uploads {
            uploads.shared().opened();
        }
        self.activity().upload_began()
    }

    /// See [`Activity::upload_ended`].
    pub fn upload_ended(&self, request: u32, is_whole: bool) {
        if let Some(uploads) = &self.uploads {
            uploads.shared().closed();
        }
        self.activity()
            .upload_ended(request, is_whole, Instant::now);
    }

    /// See [`Activity::answering`].
    pub fn answering(&self, stream: Duration) {
        self.activity().answering(Instant::now(), stream);
    }

    /// See [`Activity::refused`].
    pub fn refused(&self) {
        self.activity().refused();
    }

    /// See [`Activity::answered`].
    pub fn answered(&self, complete: bool) {
        self.activity().answered(Instant::now(), complete);
    }
}

/// The socket of a client.
pub trait ClientSocket: AsyncRead + AsyncWrite + Unpin {
    /// All bytes that left until now, if a write does not say it. TLS takes bytes that wait
    /// there for a client who is behind.
    fn left(&self) -> Option<u64> {
        None
    }
}

impl ClientSocket for TcpStream {}

impl<S: ClientSocket + ?Sized> ClientSocket for Box<S> {
    fn left(&self) -> Option<u64> {
        (**self).left()
    }
}

/// Whoever wants to know what happens on a socket.
pub trait Observe {
    /// Bytes from the client arrived.
    fn received(&self, bytes: &[u8]);
    /// The socket took these bytes, and so many `left` for the client since the last call.
    fn sent(&self, bytes: &[u8], left: usize);
    /// The client did not take bytes that are ready.
    fn blocked(&self);
    /// It took all of them after that, also those that waited in TLS.
    fn caught_up(&self);
    /// The connection is about to close. Returns whether the client may still
    /// be sending.
    fn closing(&self) -> bool;
}

impl Observe for Watch {
    fn received(&self, _bytes: &[u8]) {
        self.activity().received(Instant::now());
    }

    fn sent(&self, _bytes: &[u8], left: usize) {
        if left > 0 {
            self.activity().sent(Instant::now(), left);
        }
    }

    fn blocked(&self) {
        self.activity().blocked(Instant::now());
    }

    fn caught_up(&self) {
        self.activity().caught_up(Instant::now());
    }

    fn closing(&self) -> bool {
        self.activity().closing(Instant::now())
    }
}

/// A timer for a deadline that moves with every byte.
///
/// Moving a timer costs more than reading the clock. When the deadline moves
/// back, the timer stays, fires early and is then set again.
#[derive(Debug, Default)]
pub struct Alarm(Option<Pin<Box<Sleep>>>);

impl Alarm {
    /// Ready once `deadline` has passed.
    pub fn poll(&mut self, cx: &mut Context<'_>, deadline: Instant) -> Poll<()> {
        let sleep = self
            .0
            .get_or_insert_with(|| Box::pin(sleep_until(deadline)));
        if deadline < sleep.deadline() {
            sleep.as_mut().reset(deadline);
        }
        loop {
            ready!(sleep.as_mut().poll(cx));
            // A clock that is held says `now` when it is there, which is later each time. A
            // timer for that never ends, because Tokio rounds up to the next millisecond.
            if sleep.deadline() >= deadline || deadline <= Instant::now() {
                return Poll::Ready(());
            }
            sleep.as_mut().reset(deadline);
        }
    }
}

/// A client's socket that reports what happens on it.
#[derive(Debug)]
pub struct Watched<S, W> {
    socket: S,
    watch: Arc<W>,
    /// The client has not taken all bytes. TLS can have some of them.
    behind: bool,
    /// The last answer of [`ClientSocket::left`].
    left: u64,
    /// Pitu has sent everything and only reads to let the client finish.
    lingering: bool,
}

impl<S, W: Observe> Watched<S, W> {
    /// Stop to report what happens on the socket.
    pub fn into_socket(self) -> S {
        self.socket
    }
}

impl<S: ClientSocket, W: Observe> Watched<S, W> {
    /// Report what happens on `socket` to `watch` from now on.
    pub fn new(socket: S, watch: Arc<W>) -> Self {
        Self {
            // An earlier answer can have used the same socket.
            left: socket.left().unwrap_or(0),
            socket,
            watch,
            behind: false,
            lingering: false,
        }
    }

    /// The bytes that left since the last call, if the socket just took `written`.
    fn newly_left(&mut self, written: usize) -> usize {
        let Some(left) = self.socket.left() else {
            return written;
        };
        let before = std::mem::replace(&mut self.left, left);
        usize::try_from(left.saturating_sub(before)).unwrap_or(usize::MAX)
    }

    fn report(
        &mut self,
        parts: &[io::IoSlice<'_>],
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        match &written {
            Poll::Ready(Ok(bytes)) => {
                let mut left = self.newly_left(*bytes);
                let mut rest = *bytes;
                for part in parts {
                    let taken = rest.min(part.len());
                    if taken > 0 {
                        self.watch.sent(&part[..taken], std::mem::take(&mut left));
                    }
                    rest -= taken;
                }
            }
            Poll::Ready(_) => {}
            Poll::Pending => self.waits(),
        }
        written
    }

    /// Report what left without a write.
    fn report_left(&mut self) {
        let left = self.newly_left(0);
        if left > 0 {
            self.watch.sent(&[], left);
        }
    }

    /// The socket holds up bytes. Some of them can have left all the same.
    fn waits(&mut self) {
        self.report_left();
        self.behind = true;
        self.watch.blocked();
    }
}

impl<S: AsyncRead + Unpin, W: Observe> AsyncRead for Watched<S, W> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.socket).poll_read(cx, buffer))?;
        let received = &buffer.filled()[before..];
        if !received.is_empty() {
            self.watch.received(received);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: ClientSocket, W: Observe> AsyncWrite for Watched<S, W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.socket).poll_write(cx, bytes);
        self.report(&[io::IoSlice::new(bytes)], written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.socket).poll_write_vectored(cx, bytes);
        self.report(bytes, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.socket.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flushed = Pin::new(&mut self.socket).poll_flush(cx);
        // An engine flushes when it has nothing left to write. A plain socket keeps
        // nothing back then, and TLS can.
        if flushed.is_pending() {
            self.waits();
        } else if self.behind {
            self.behind = false;
            self.report_left();
            self.watch.caught_up();
        }
        flushed
    }

    /// Tell the client that nothing follows. If it may still be sending, read
    /// on until it stops. The deadline of the watch ends that.
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.lingering {
            ready!(Pin::new(&mut self.socket).poll_shutdown(cx))?;
            if !self.watch.closing() {
                return Poll::Ready(Ok(()));
            }
            self.lingering = true;
        }
        let mut ignored = [0; 4096];
        loop {
            let mut buffer = ReadBuf::new(&mut ignored);
            ready!(Pin::new(&mut self.socket).poll_read(cx, &mut buffer))?;
            if buffer.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::io::IoSlice;
    use std::task::Waker;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
    use tokio::time::sleep;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A socket that takes so many bytes at once, and none after that.
    struct Socket(usize);

    impl AsyncRead for Socket {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl AsyncWrite for Socket {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            match std::mem::take(&mut self.0).min(bytes.len()) {
                0 => Poll::Pending,
                taken => Poll::Ready(Ok(taken)),
            }
        }

        fn poll_write_vectored(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            parts: &[IoSlice<'_>],
        ) -> Poll<io::Result<usize>> {
            let all: Vec<u8> = parts.iter().flat_map(|part| part.to_vec()).collect();
            self.poll_write(cx, &all)
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl ClientSocket for Socket {}

    impl ClientSocket for DuplexStream {}

    /// A socket that keeps all bytes until a flush, as TLS can.
    #[derive(Default)]
    struct Keeping {
        kept: u64,
        left: u64,
        /// The next flush has to wait.
        is_full: bool,
    }

    impl AsyncRead for Keeping {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl AsyncWrite for Keeping {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.kept += bytes.len() as u64;
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if std::mem::take(&mut self.is_full) {
                return Poll::Pending;
            }
            self.left += std::mem::take(&mut self.kept);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl ClientSocket for Keeping {
        fn left(&self) -> Option<u64> {
            Some(self.left)
        }
    }

    #[derive(Default)]
    struct Left(Mutex<Vec<usize>>);

    impl Observe for Left {
        fn received(&self, _: &[u8]) {}

        fn sent(&self, _: &[u8], left: usize) {
            self.0.lock().unwrap().push(left);
        }

        fn blocked(&self) {}

        fn caught_up(&self) {
            self.0.lock().unwrap().push(0);
        }

        fn closing(&self) -> bool {
            false
        }
    }

    #[test]
    fn bytes_count_once_and_before_the_client_caught_up() {
        let cx = &mut Context::from_waker(Waker::noop());
        let heard = Arc::new(Left::default());
        let mut keeping = Keeping::default();
        // An engine that rests gives the socket back, and the next one wraps it again.
        for size in [50_000, 7, 9] {
            keeping.is_full = true;
            let mut socket = Watched::new(keeping, Arc::clone(&heard));
            assert!(
                Pin::new(&mut socket)
                    .poll_write(cx, &vec![0; size])
                    .is_ready()
            );
            assert!(Pin::new(&mut socket).poll_flush(cx).is_pending());
            assert!(Pin::new(&mut socket).poll_flush(cx).is_ready());
            let calls = std::mem::take(&mut *heard.0.lock().unwrap());
            assert_eq!(calls, [0, size, 0]);
            keeping = socket.into_socket();
        }
    }

    #[derive(Default)]
    struct Heard(Mutex<Vec<u8>>);

    impl Observe for Heard {
        fn received(&self, _: &[u8]) {}

        fn sent(&self, bytes: &[u8], _: usize) {
            self.0.lock().unwrap().extend(bytes);
        }

        fn blocked(&self) {}

        fn caught_up(&self) {}

        fn closing(&self) -> bool {
            false
        }
    }

    #[test]
    fn a_visitor_was_held_up_for_long_or_for_most_of_the_time() {
        let now = Instant::now();
        // The time that passed and the part in which the visitor could send, in
        // hundredths of a second.
        for (time, free, was_held) in [
            (0, 0, false),
            (99, 0, true),
            (100, 45, true),
            (100, 50, false),
            (100, 99, false),
            (200, 100, false),
            (600, 0, true),
            (600, 499, true),
            (600, 500, false),
            (600, 600, false),
            (360_000, 1_900, true),
        ] {
            let part = |hundredths: u64| now + Duration::from_millis(hundredths * 10);
            let start = Moment { now, upload: now };
            let end = Moment {
                now: part(time),
                upload: part(free),
            };
            assert_eq!(end.was_held_since(start), was_held, "{free} of {time}");
        }
    }

    #[test]
    fn the_watch_hears_the_bytes_that_the_socket_took() {
        let parts = [&b"ab"[..], b"", b"cde", b"f"].map(IoSlice::new);
        let cx = &mut Context::from_waker(Waker::noop());
        for (room, all, one) in [
            (0, "", ""),
            (1, "a", "x"),
            (2, "ab", "xy"),
            (3, "abc", "xyz"),
            (9, "abcdef", "xyz"),
        ] {
            for (is_vectored, expected) in [(true, all), (false, one)] {
                let heard = Arc::new(Heard::default());
                let mut socket = Watched::new(Socket(room), Arc::clone(&heard));
                let socket = Pin::new(&mut socket);
                let _ = if is_vectored {
                    socket.poll_write_vectored(cx, &parts)
                } else {
                    socket.poll_write(cx, b"xyz")
                };
                assert_eq!(*heard.0.lock().unwrap(), expected.as_bytes(), "{room}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_alarm_follows_its_deadline_in_both_directions() {
        let start = Instant::now();
        for (first, second) in [(10, 5), (5, 10), (5, 5)] {
            let begin = Instant::now();
            let mut alarm = Alarm::default();
            let later = begin + SECOND * first;
            let pending = poll_fn(|cx| Poll::Ready(alarm.poll(cx, later).is_pending()));
            assert!(pending.await);
            poll_fn(|cx| alarm.poll(cx, begin + SECOND * second)).await;
            let rounded = begin.elapsed().as_millis() / 100;
            assert_eq!(rounded, u128::from(second) * 10);
        }
        assert!(start.elapsed() > SECOND * 19);
    }

    /// A clock that is held names the present as its end once it is there, and each look
    /// names a later one. This needs the real clock: a paused one jumps from one whole
    /// millisecond to the next, where Tokio's timers end.
    #[tokio::test]
    async fn an_alarm_rings_while_a_slow_clock_is_held() {
        let start = Instant::now();
        let mut hold = crate::limits::Hold::slower(10);
        hold.set(start, true);
        let end = start + Duration::from_nanos(2_345_678);
        let (mut alarm, mut looks) = (Alarm::default(), 0);
        let rings = poll_fn(|cx| {
            looks += 1;
            alarm.poll(cx, hold.reaches(Instant::now(), end))
        });
        let result = tokio::time::timeout(SECOND, rings).await;
        assert!(result.is_ok(), "it was set again {looks} times");
        assert!(start.elapsed() >= Duration::from_nanos(23_456_780));
        assert!(looks < 10, "{looks}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_socket_reports_reads_writes_and_a_client_that_does_not_read() {
        let (mut client, socket) = duplex(8);
        let watch = Arc::new(Watch::new(&Server::default()));
        let mut socket = Watched::new(socket, Arc::clone(&watch));
        let left = || watch.deadline().unwrap() - Instant::now();
        assert_eq!(left(), SECOND * 60);

        client.write_all(b"GET").await.unwrap();
        socket.read_exact(&mut [0; 3]).await.unwrap();
        sleep(SECOND).await;
        client.write_all(b" /").await.unwrap();
        socket.read_exact(&mut [0; 2]).await.unwrap();
        assert_eq!(left(), SECOND * 9);

        watch.asked(false, &Server::default());
        assert_eq!(watch.deadline(), None);
        watch.answering(SECOND * 100);
        sleep(SECOND).await;
        socket.write_all(b"12345678").await.unwrap();
        assert_eq!(left(), SECOND * 100);
        watch.answered(true);
        assert_eq!(left(), SECOND * 60);
        let more = tokio::time::timeout(SECOND, socket.write_all(b"9")).await;
        assert!(more.is_err());
        assert_eq!(left(), SECOND * 99);
    }

    #[tokio::test(start_paused = true)]
    async fn closing_waits_only_for_a_client_that_is_still_sending() {
        for (has_body, waits) in [(false, false), (true, true)] {
            let (mut client, socket) = duplex(8);
            let watch = Arc::new(Watch::new(&Server::default()));
            let mut socket = Watched::new(socket, Arc::clone(&watch));
            watch.asked(has_body, &Server::default());
            let closing = tokio::spawn(async move { socket.shutdown().await });
            sleep(SECOND).await;
            assert_eq!(closing.is_finished(), !waits);
            if waits {
                // More than fits in between, so somebody reads it.
                client.write_all(&[0; 1000]).await.unwrap();
                assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
                drop(client);
            }
            closing.await.unwrap().unwrap();
        }
    }
}
