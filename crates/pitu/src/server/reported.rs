//! A socket for hyper that says when the application does not take its bytes.
//!
//! hyper asks for the next part of a request while it still holds the last one,
//! and tells nobody. Without this, the time of a slow application would count
//! against the client.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::Transfer;

/// The request that uses a connection now, or the last one that did.
#[derive(Debug, Clone, Default)]
pub(super) struct Current(Arc<Mutex<Option<Arc<Transfer>>>>);

impl Current {
    pub(super) fn set(&self, transfer: &Arc<Transfer>) {
        let mut current = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *current = Some(Arc::clone(transfer));
    }

    fn held(&self) {
        let current = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(transfer) = &*current {
            transfer.held();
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

    fn report<T>(&self, written: Poll<T>) -> Poll<T> {
        if written.is_pending() {
            self.current.held();
        }
        written
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Reported<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buffer)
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
