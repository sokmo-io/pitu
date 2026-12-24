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
use crate::limits::Activity;

/// The activity of an HTTP/1.1 connection, shared by its socket and its bodies.
/// Over HTTP/2, the activity of one request.
#[derive(Debug)]
pub struct Watch {
    activity: Mutex<Activity>,
    /// The socket belongs to other requests too, so the bodies report bytes.
    shares_socket: bool,
}

impl Watch {
    /// Watch a connection that was just accepted.
    pub fn new(server: &Server) -> Self {
        Self {
            activity: Mutex::new(Activity::new(Instant::now(), server)),
            shares_socket: false,
        }
    }

    /// Watch one request of a connection that has several.
    pub fn of_request(server: &Server) -> Self {
        Self {
            shares_socket: true,
            ..Self::new(server)
        }
    }

    fn activity(&self) -> MutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A part of the request body arrived.
    pub fn body_received(&self) {
        if self.shares_socket {
            self.activity().received(Instant::now());
        }
    }

    /// The client took a part of the response body.
    pub fn body_sent(&self) {
        if self.shares_socket {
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
        self.activity().deadline()
    }

    /// The same where a head can arrive. See [`Activity::limit_head`].
    pub fn deadline_with(&self, head_time: impl FnOnce() -> Duration) -> Option<Instant> {
        let mut activity = self.activity();
        activity.limit_head(head_time);
        activity.deadline()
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
        self.activity().body_ended();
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
    /// The client took some bytes.
    fn sent(&self);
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

    fn sent(&self) {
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

    fn report(&self, written: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        match &written {
            Poll::Ready(Ok(bytes)) if *bytes > 0 => self.watch.sent(),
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
        self.report(written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.socket).poll_write_vectored(cx, bytes);
        self.report(written)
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
            self.watch.sent();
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

    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
    use tokio::time::sleep;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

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
