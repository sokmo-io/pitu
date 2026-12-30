//! A socket for hyper that says when the application does not take its bytes, and when
//! it takes some again.
//!
//! hyper asks for the next part of a request while it still holds the last one,
//! and tells nobody. Without this, the time of a slow application would count
//! against the client.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::Transfer;

/// The request that uses a connection now, if there is one. The connection does not keep
/// it, because an unused one would keep the place of its last request too.
#[derive(Debug, Clone, Default)]
pub(super) struct Current(Arc<State>);

#[derive(Debug, Default)]
struct State {
    transfer: Mutex<Weak<Transfer>>,
    /// The socket did not take the last bytes that it was given.
    is_held: AtomicBool,
    /// hyper reports the same EOF before and during the head.
    began: AtomicBool,
}

impl Current {
    pub(super) fn set(&self, transfer: &Arc<Transfer>) {
        self.0.began.store(false, Ordering::Relaxed);
        *self.lock() = Arc::downgrade(transfer);
        // It can have waited on another connection before.
        transfer.progress().collects = false;
    }

    pub(super) fn began(&self) -> bool {
        self.0.began.load(Ordering::Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, Weak<Transfer>> {
        let State { transfer, .. } = &*self.0;
        transfer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the engine still has bytes that the application did not take. It can say
    /// that it is ready for another request before they left.
    pub(super) fn is_held(&self) -> bool {
        self.0.is_held.load(Ordering::Relaxed)
    }

    /// The connection is over, so nobody has to wait for its bytes.
    fn closed(&self) {
        self.0.is_held.store(false, Ordering::Relaxed);
        if let Some(transfer) = self.lock().upgrade() {
            transfer.done.notify_one();
        }
    }

    /// Most writes find room and cost no more than a look at the flag.
    fn wrote(&self, written: &Poll<io::Result<usize>>) {
        let took_more = matches!(written, Poll::Ready(Ok(1..))) && self.is_held();
        if !took_more && written.is_ready() {
            return;
        }
        self.0.is_held.store(!took_more, Ordering::Relaxed);
        let Some(transfer) = self.lock().upgrade() else {
            return;
        };
        if took_more {
            transfer.took();
        } else {
            transfer.held();
            transfer.progress().collects = true;
        }
    }
}

/// A socket to an application.
#[derive(Debug)]
pub(super) struct Reported<S> {
    socket: S,
    current: Current,
}

impl<S> Reported<S> {
    pub(super) fn new(socket: S, current: Current) -> Self {
        Self { socket, current }
    }

    fn report(&self, written: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        self.current.wrote(&written);
        written
    }
}

impl<S> Drop for Reported<S> {
    fn drop(&mut self) {
        self.current.closed();
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Reported<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let read = Pin::new(&mut self.socket).poll_read(cx, buffer);
        if buffer.filled().len() > before && !self.current.began() {
            self.current.0.began.store(true, Ordering::Relaxed);
        }
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Reported<S> {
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
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.socket).poll_write_vectored(cx, parts);
        self.report(written)
    }

    fn is_write_vectored(&self) -> bool {
        self.socket.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::{Instant, sleep};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_takes_nothing_says_nothing_about_the_next_one() {
        let transfer = Arc::new(Transfer::new(None));
        let full = Current::default();
        full.set(&transfer);
        full.wrote(&Poll::Pending);
        let start = Instant::now();
        sleep(Duration::from_secs(1)).await;
        // The client goes on, and the application takes nothing.
        transfer.moved();
        assert_eq!(transfer.progress().since, start);
        Current::default().set(&transfer);
        transfer.moved();
        assert_eq!(transfer.progress().since, Instant::now());
    }
}
