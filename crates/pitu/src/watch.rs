//! The clock and the sockets that feed [`Activity`].
//!
//! All waiting goes through tokio's clock, which a test can pause.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep, sleep_until};

use crate::config::Server;
use crate::limits::{Activity, Hold, LONG_HOLD};

/// The activity of an HTTP/1.1 connection, shared by its socket and its bodies.
/// Over HTTP/2, the activity of one request.
#[derive(Debug)]
pub struct Watch {
    activity: Mutex<Activity>,
    /// Only over HTTP/2. The socket belongs to other requests too, so the bodies report
    /// bytes.
    uploads: Option<Arc<Uploads>>,
}

/// The time of all uploads of one HTTP/2 connection. See [`Hold`].
#[derive(Debug, Default)]
pub struct Uploads(Mutex<Hold>);

impl Uploads {
    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The window that they share is used up, or open again.
    pub fn set_held(&self, is_held: bool) {
        self.hold().set(Instant::now(), is_held);
    }
}

/// A moment by two clocks.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    now: Instant,
    /// By the clock for the pace of uploads. See [`Hold`].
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
            activity: Mutex::new(Activity::new(Instant::now(), server)),
            uploads: None,
        }
    }

    /// Watch one request of a connection that has several.
    pub fn of_request(server: &Server, uploads: Arc<Uploads>) -> Self {
        Self {
            uploads: Some(uploads),
            ..Self::new(server)
        }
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
            upload: uploads.map_or(now, |uploads| uploads.hold().read(now)),
        }
    }

    /// When that clock can show `end` at the earliest.
    pub fn upload_ends(&self, end: Instant) -> Instant {
        let uploads = self.uploads.as_ref();
        uploads.map_or(end, |uploads| uploads.hold().reaches(Instant::now(), end))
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
            self.activity().sent(Instant::now());
        }
    }

    /// Whether the last response was complete, and its limit on time without a
    /// byte.
    pub fn result(&self) -> (bool, Duration) {
        self.activity().result()
    }

    /// See [`Activity::deadline`].
    pub fn deadline(&self) -> Option<Instant> {
        self.activity().deadline(Instant::now)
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
        self.activity().upload_began()
    }

    /// See [`Activity::upload_ended`].
    pub fn upload_ended(&self, request: u32, is_whole: bool) {
        self.activity()
            .upload_ended(request, is_whole, Instant::now);
    }

    /// See [`Activity::answering`].
    pub fn answering(&self, stream: Duration) {
        self.activity().answering(Instant::now(), stream);
    }

    /// See [`Activity::answered`].
    pub fn answered(&self, complete: bool) {
        self.activity().answered(Instant::now(), complete);
    }
}

/// Whoever wants to know what happens on a socket.
pub trait Observe {
    /// Bytes from the client arrived.
    fn received(&self, bytes: &[u8]);
    /// The client took these bytes, or all that waited below them.
    fn sent(&self, bytes: &[u8]);
    /// The client did not take bytes that are ready.
    fn blocked(&self);
    /// The connection is about to close. Returns whether the client may still
    /// be sending.
    fn closing(&self) -> bool;
}

impl Observe for Watch {
    fn received(&self, _bytes: &[u8]) {
        self.activity().received(Instant::now());
    }

    fn sent(&self, _bytes: &[u8]) {
        self.activity().sent(Instant::now());
    }

    fn blocked(&self) {
        self.activity().blocked();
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
            if sleep.deadline() >= deadline {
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
    /// TLS took bytes that the client has not.
    flushing: bool,
    /// Pitu has sent everything and only reads to let the client finish.
    lingering: bool,
}

impl<S, W: Observe> Watched<S, W> {
    /// Report what happens on `socket` to `watch`.
    pub fn new(socket: S, watch: Arc<W>) -> Self {
        Self {
            socket,
            watch,
            flushing: false,
            lingering: false,
        }
    }

    /// Stop to report what happens on the socket.
    pub fn into_socket(self) -> S {
        self.socket
    }

    fn report(
        &self,
        parts: &[io::IoSlice<'_>],
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        match &written {
            Poll::Ready(Ok(bytes)) => {
                let mut left = *bytes;
                for part in parts {
                    let taken = left.min(part.len());
                    if taken > 0 {
                        self.watch.sent(&part[..taken]);
                    }
                    left -= taken;
                }
            }
            Poll::Ready(_) => {}
            Poll::Pending => self.watch.blocked(),
        }
        written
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

impl<S: AsyncRead + AsyncWrite + Unpin, W: Observe> AsyncWrite for Watched<S, W> {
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
        // A plain socket keeps nothing back, so this is about TLS only.
        if flushed.is_pending() {
            self.flushing = true;
            self.watch.blocked();
        } else if self.flushing {
            self.flushing = false;
            self.watch.sent(&[]);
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

    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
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

    #[derive(Default)]
    struct Heard(Mutex<Vec<u8>>);

    impl Observe for Heard {
        fn received(&self, _: &[u8]) {}

        fn sent(&self, bytes: &[u8]) {
            self.0.lock().unwrap().extend(bytes);
        }

        fn blocked(&self) {}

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
