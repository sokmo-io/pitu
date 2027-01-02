//! One write for the answers of many requests.
//!
//! An HTTP/2 engine flushes each part of a body by itself, and over TLS that is
//! a record and a system call each time. This socket gathers what the engine
//! writes while it is polled. The task that polls the engine sends it after that.
//!
//! It does not hide a slow client. While the socket is full it takes nothing
//! more, and whoever watches the socket sees only what really left.

use std::cell::Cell;
use std::io::{self, ErrorKind, IoSlice};
use std::mem;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::thread::LocalKey;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One full TLS record.
const RECORD: usize = 16 * 1024;
/// The most that waits to be sent, which is what TLS takes at once.
const MOST: usize = 4 * RECORD;
/// A visitor keeps up once the socket took this much without a wait. The system takes 128 KiB
/// before it sends anything, so less than that says nothing about the visitor.
const KEEPS_UP: usize = 4 * MOST;

thread_local! {
    // A core fills one batch at a time. A slow visitor must never borrow four records.
    static ONE: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    static FOUR: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    #[cfg(test)]
    static RESERVES: Cell<usize> = const { Cell::new(0) };
}

fn spare(size: usize) -> &'static LocalKey<Cell<Vec<u8>>> {
    if size <= RECORD { &ONE } else { &FOUR }
}

/// A visitor who keeps up may use either, so that small answers find the one that the last of them gave back.
fn borrow(most: usize) -> Vec<u8> {
    let take =
        |slot: &'static LocalKey<Cell<Vec<u8>>>| slot.try_with(Cell::take).unwrap_or_default();
    let bytes = take(spare(most));
    if bytes.capacity() == 0 {
        take(&ONE)
    } else {
        bytes
    }
}

/// Give both buffers back when the core has no more work.
pub(crate) fn release() {
    ONE.set(Vec::new());
    FOUR.set(Vec::new());
}

/// A socket that gathers bytes until somebody calls [`Batch::poll_send`].
#[derive(Debug)]
pub struct Batch<S>(Arc<Mutex<Gathered<S>>>);

#[derive(Debug)]
struct Gathered<S> {
    socket: S,
    bytes: Vec<u8>,
    /// How many of `bytes` the socket took.
    sent: usize,
    /// What the socket took since it last held something up.
    at_once: usize,
    /// Not everything has left yet, so nothing may be added.
    sending: bool,
    /// The engine has more to write, and waits until the socket has room.
    refused: bool,
}

impl<S> Clone for Batch<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S> Batch<S> {
    /// Gather what is written to `socket`.
    pub fn new(socket: S) -> Self {
        Self(Arc::new(Mutex::new(Gathered {
            socket,
            bytes: Vec::new(),
            sent: 0,
            at_once: 0,
            sending: false,
            refused: false,
        })))
    }

    fn gathered(&self) -> MutexGuard<'_, Gathered<S>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: AsyncWrite + Unpin> Batch<S> {
    /// Send what was gathered. A task has to call this each time after it polled
    /// the engine, because flushing does not.
    ///
    /// # Errors
    ///
    /// Returns the error of the socket.
    pub fn poll_send(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.gathered().poll_send(cx)
    }
}

impl<S> Gathered<S> {
    /// How many bytes may wait now.
    ///
    /// What the socket has no room for stays in memory until the visitor takes it. So one
    /// record has to be enough for a visitor who is behind, or who did not show yet that it
    /// keeps up.
    fn most(&self) -> usize {
        if self.at_once < KEEPS_UP {
            RECORD
        } else {
            MOST
        }
    }

    fn give_back(&mut self) {
        let mut bytes = mem::take(&mut self.bytes);
        if (1..=MOST).contains(&bytes.capacity()) {
            bytes.clear();
            let _ = spare(bytes.capacity()).try_with(|slot| slot.set(bytes));
        }
    }

    /// Append `part`, for which there is room below [`Self::most`].
    fn add(&mut self, part: &[u8]) {
        if self.bytes.capacity() == 0 && !part.is_empty() {
            self.bytes = borrow(self.most());
        }
        let size = self.bytes.len() + part.len();
        if size > self.bytes.capacity() {
            // A vector that grows by itself doubles, also to twice of what may wait.
            let size = size.max(2 * self.bytes.capacity()).min(self.most());
            #[cfg(test)]
            RESERVES.set(RESERVES.get() + 1);
            self.bytes.reserve_exact(size - self.bytes.len());
        }
        self.bytes.extend_from_slice(part);
    }
}

impl<S> Drop for Gathered<S> {
    fn drop(&mut self) {
        // The visitor may leave with part of a batch still waiting.
        self.give_back();
    }
}

impl<S: AsyncWrite + Unpin> Gathered<S> {
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.sending = true;
        // Zero again if this has to wait.
        let before = mem::take(&mut self.at_once);
        let left = self.bytes.len() - self.sent;
        while self.sent < self.bytes.len() {
            let rest = &self.bytes[self.sent..];
            let taken = ready!(Pin::new(&mut self.socket).poll_write(cx, rest))?;
            if taken == 0 {
                return Poll::Ready(Err(ErrorKind::WriteZero.into()));
            }
            self.sent += taken;
        }
        // A quiet connection keeps no memory for this.
        self.give_back();
        self.sent = 0;
        // TLS takes bytes that the socket below it has no room for. More of them
        // would only wait there.
        ready!(Pin::new(&mut self.socket).poll_flush(cx))?;
        self.at_once = before.saturating_add(left);
        self.sending = false;
        // `poll_send` can find room after the engine did not.
        if mem::take(&mut self.refused) {
            cx.waker().wake_by_ref();
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Batch<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.gathered().socket).poll_read(cx, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Batch<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[IoSlice::new(bytes)])
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let mut gathered = self.gathered();
        if gathered.sending || gathered.bytes.len() >= gathered.most() {
            let sent = gathered.poll_send(cx);
            gathered.refused = sent.is_pending();
            ready!(sent)?;
        }
        let (before, most) = (gathered.bytes.len(), gathered.most());
        for part in parts {
            let room = most - gathered.bytes.len();
            gathered.add(&part[..part.len().min(room)]);
        }
        Poll::Ready(Ok(gathered.bytes.len() - before))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    /// The engine asks for this after each part. [`Batch::poll_send`] does it.
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut gathered = self.gathered();
        ready!(gathered.poll_send(cx))?;
        Pin::new(&mut gathered.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::timeout;

    use super::*;

    /// A socket that takes at most `room` bytes and remembers each write.
    #[derive(Debug, Default)]
    struct Socket {
        room: usize,
        writes: Vec<Vec<u8>>,
        /// It took bytes that the client has not, as TLS does.
        behind: bool,
        closed: bool,
    }

    impl AsyncWrite for Socket {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            let taken = bytes.len().min(self.room);
            if taken == 0 {
                return Poll::Pending;
            }
            self.room -= taken;
            self.writes.push(bytes[..taken].to_vec());
            Poll::Ready(Ok(taken))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.behind {
                return Poll::Pending;
            }
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.closed = true;
            Poll::Ready(Ok(()))
        }
    }

    fn batch(room: usize) -> Batch<Socket> {
        Batch::new(Socket {
            room,
            ..Socket::default()
        })
    }

    async fn send(batch: &Batch<Socket>) -> bool {
        poll_fn(|cx| Poll::Ready(batch.poll_send(cx).is_ready())).await
    }

    async fn write(batch: &mut Batch<Socket>, bytes: &[u8]) -> Option<usize> {
        let written = poll_fn(|cx| Poll::Ready(Pin::new(&mut *batch).poll_write(cx, bytes)));
        match written.await {
            Poll::Ready(written) => Some(written.unwrap()),
            Poll::Pending => None,
        }
    }

    #[tokio::test]
    async fn a_download_reuses_the_room_of_each_full_batch() {
        let mut batch = batch(usize::MAX);
        let answer = vec![b'x'; 100 * 1024];
        batch.write_all(&answer).await.unwrap();
        assert!(send(&batch).await);
        let gathered = batch.gathered();
        assert_eq!(gathered.socket.writes.concat(), answer);
        assert_eq!(gathered.socket.writes.len(), 7);
        assert_eq!(gathered.bytes.capacity(), 0);
        assert_eq!(RESERVES.get(), 1);
    }

    #[tokio::test]
    async fn a_dropped_connection_returns_only_empty_room() {
        let mut first = batch(1);
        first.write_all(&vec![b'x'; RECORD]).await.unwrap();
        assert!(!send(&first).await);
        let mut next = batch(usize::MAX);
        next.write_all(b"one").await.unwrap();
        assert!(send(&next).await);
        drop(first);

        RESERVES.set(0);
        next.write_all(b"again").await.unwrap();
        assert!(send(&next).await);
        assert_eq!(next.gathered().socket.writes.concat(), b"oneagain");
        assert_eq!(RESERVES.get(), 0);
    }

    #[tokio::test]
    async fn small_answers_reuse_the_room_when_the_visitor_keeps_up() {
        let mut batch = batch(usize::MAX);
        batch.write_all(&vec![b'x'; KEEPS_UP]).await.unwrap();
        assert!(send(&batch).await);
        RESERVES.set(0);
        for _ in 0..3 {
            batch.write_all(b"small").await.unwrap();
            assert!(send(&batch).await);
        }
        assert_eq!(RESERVES.get(), 0);
    }

    #[test]
    fn a_core_gives_both_buffers_back_when_it_parks() {
        let runtime = crate::cores::runtime().start_paused(true).build().unwrap();
        runtime.block_on(async {
            let mut batch = batch(usize::MAX);
            let answer = vec![b'x'; KEEPS_UP + 2 * MOST];
            batch.write_all(&answer).await.unwrap();
            assert!(send(&batch).await);
            assert_eq!(RESERVES.get(), 2);

            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            assert_eq!(ONE.take().capacity(), 0);
            assert_eq!(FOUR.take().capacity(), 0);
        });
    }

    #[tokio::test]
    async fn parts_leave_together_and_only_when_they_are_sent() {
        let mut batch = batch(usize::MAX);
        for part in ["one ", "two ", "three"] {
            batch.write_all(part.as_bytes()).await.unwrap();
            batch.flush().await.unwrap();
        }
        assert_eq!(batch.gathered().socket.writes.len(), 0);
        assert!(send(&batch).await);
        assert_eq!(batch.gathered().socket.writes, [b"one two three"]);
        assert_eq!(batch.gathered().bytes.capacity(), 0);
        assert!(send(&batch).await);
        assert_eq!(batch.gathered().socket.writes.len(), 1);
    }

    #[tokio::test]
    async fn a_full_socket_stops_the_engine_and_loses_nothing() {
        let mut batch = batch(3);
        assert_eq!(write(&mut batch, b"12345").await, Some(5));
        assert!(!send(&batch).await);
        // Room for more, but the client is behind already.
        assert_eq!(write(&mut batch, b"67").await, None);
        batch.gathered().socket.room = 100;
        assert_eq!(write(&mut batch, b"67").await, Some(2));
        assert!(send(&batch).await);
        assert_eq!(batch.gathered().socket.writes.concat(), b"1234567");
    }

    #[tokio::test]
    async fn bytes_that_tls_took_count_until_they_left() {
        let mut batch = batch(usize::MAX);
        batch.gathered().socket.behind = true;
        assert_eq!(write(&mut batch, b"1").await, Some(1));
        assert!(!send(&batch).await);
        assert_eq!(batch.gathered().socket.writes, [b"1"]);
        assert_eq!(write(&mut batch, b"2").await, None);
        batch.gathered().socket.behind = false;
        assert_eq!(write(&mut batch, b"2").await, Some(1));
        assert!(send(&batch).await);
        assert_eq!(batch.gathered().socket.writes, [b"1", b"2"]);
    }

    #[tokio::test]
    async fn an_engine_that_was_refused_is_asked_again() {
        let mut batch = batch(1);
        assert_eq!(write(&mut batch, b"12").await, Some(2));
        let mut polls = 0;
        // Nothing but the batch itself wakes this task.
        let rest = poll_fn(|cx| {
            polls += 1;
            if polls == 1 {
                assert!(batch.poll_send(cx).is_pending());
            }
            let written = Pin::new(&mut batch).poll_write(cx, b"3");
            batch.gathered().socket.room = 100;
            assert!(batch.poll_send(cx).is_ready());
            written
        });
        let second = std::time::Duration::from_secs(1);
        assert_eq!(timeout(second, rest).await.unwrap().unwrap(), 1);
        assert_eq!(batch.gathered().socket.writes.concat(), b"123");
    }

    #[tokio::test]
    async fn no_more_waits_than_one_record() {
        let mut batch = batch(0);
        let large = vec![b'.'; MOST * 2];
        assert_eq!(write(&mut batch, &large).await, Some(RECORD));
        assert_eq!(write(&mut batch, &large).await, None);
        assert_eq!(batch.gathered().bytes.len(), RECORD);
    }

    #[tokio::test]
    async fn a_visitor_who_keeps_up_gets_more_at_once_until_the_next_wait() {
        let mut batch = batch(KEEPS_UP + 1000);
        let large = vec![b'.'; MOST * 2];
        for _ in 0..KEEPS_UP / RECORD {
            assert_eq!(write(&mut batch, &large).await, Some(RECORD));
            assert!(send(&batch).await);
        }
        assert_eq!(write(&mut batch, &large).await, Some(MOST));
        assert_eq!(batch.gathered().bytes.capacity(), MOST);
        // The socket has room for a small part of this.
        assert!(!send(&batch).await);
        assert_eq!(write(&mut batch, &large).await, None);
        batch.gathered().socket.room = usize::MAX;
        // What left before the wait does not count.
        let mut taken = MOST - 1000;
        while taken < KEEPS_UP {
            assert_eq!(write(&mut batch, &large).await, Some(RECORD), "{taken}");
            assert_eq!(batch.gathered().bytes.capacity(), RECORD);
            assert!(send(&batch).await);
            taken += RECORD;
        }
        assert_eq!(write(&mut batch, &large).await, Some(MOST));
    }

    #[tokio::test]
    async fn no_more_memory_is_taken_than_may_wait() {
        let mut batch = batch(0);
        // Nearly full, and then a little more.
        let large = vec![b'.'; RECORD - 100];
        assert_eq!(write(&mut batch, &large).await, Some(RECORD - 100));
        assert_eq!(write(&mut batch, &large).await, Some(100));
        assert_eq!(batch.gathered().bytes.capacity(), RECORD);
    }

    #[tokio::test]
    async fn closing_sends_the_rest_first() {
        let mut batch = batch(2);
        batch.write_all(b"bye").await.unwrap();
        let closed = poll_fn(|cx| Poll::Ready(Pin::new(&mut batch).poll_shutdown(cx).is_ready()));
        assert!(!closed.await);
        assert!(!batch.gathered().socket.closed);
        batch.gathered().socket.room = 1;
        batch.shutdown().await.unwrap();
        assert!(batch.gathered().socket.closed);
        assert_eq!(batch.gathered().socket.writes.concat(), b"bye");
    }

    #[tokio::test]
    async fn reading_goes_on_while_bytes_wait() {
        let (mut client, socket) = tokio::io::duplex(1);
        let mut batch = Batch::new(socket);
        batch.write_all(b"more than fits").await.unwrap();
        let pending = poll_fn(|cx| Poll::Ready(batch.poll_send(cx).is_pending()));
        assert!(pending.await);
        client.write_all(b"?").await.unwrap();
        let second = std::time::Duration::from_secs(1);
        let read = timeout(second, batch.read_u8()).await;
        assert_eq!(read.unwrap().unwrap(), b'?');
    }
}
