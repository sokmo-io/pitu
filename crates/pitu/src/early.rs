//! A socket that can wait for a request without the engine.
//!
//! The engine keeps two buffers for as long as it has a connection, although
//! most connections of a site are quiet most of the time. While nothing happens,
//! this socket waits alone. It keeps the first bytes that arrive and returns them
//! to the engine that serves them.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::watch::ClientSocket;

/// Room for the head of most requests. What is longer stays in the socket.
const FIRST: usize = 4096;

/// A socket, and bytes from it that nobody used yet.
#[derive(Debug)]
pub struct Early<S> {
    socket: S,
    bytes: Vec<u8>,
}

impl<S> Early<S> {
    /// Read from `socket`, but return `bytes` first.
    pub fn new(socket: S, bytes: Vec<u8>) -> Self {
        Self { socket, bytes }
    }

    /// The socket and the bytes that are left.
    pub fn into_parts(self) -> (S, Vec<u8>) {
        (self.socket, self.bytes)
    }
}

impl<S: AsyncRead + Unpin> Early<S> {
    /// Wait until the client sends more, leaves, or its socket breaks. The next
    /// read finds out which one it was.
    pub fn poll_arrival(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        // On the stack, so that waiting takes no memory.
        let mut room = [0; FIRST];
        let mut room = ReadBuf::new(&mut room);
        // A socket that ended or broke says so again.
        let _ = ready!(Pin::new(&mut self.socket).poll_read(cx, &mut room));
        self.bytes.extend_from_slice(room.filled());
        Poll::Ready(())
    }
}

impl<S: ClientSocket> ClientSocket for Early<S> {
    fn left(&self) -> Option<u64> {
        self.socket.left()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Early<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.bytes.is_empty() {
            return Pin::new(&mut this.socket).poll_read(cx, buffer);
        }
        let now = this.bytes.len().min(buffer.remaining());
        buffer.put_slice(&this.bytes[..now]);
        if now == this.bytes.len() {
            this.bytes = Vec::new();
        } else {
            this.bytes.drain(..now);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Early<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write_vectored(cx, parts)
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
    use std::future::poll_fn;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::*;

    #[tokio::test]
    async fn every_byte_arrives_once_and_in_order() {
        let (mut client, socket) = duplex(1 << 16);
        let sent: Vec<u8> = (0..=250).cycle().take(3 * FIRST).collect();
        client.write_all(&sent[3..]).await.unwrap();
        // It already has some, reads more, and leaves the rest in the socket.
        let mut early = Early::new(socket, sent[..3].to_vec());
        poll_fn(|cx| early.poll_arrival(cx)).await;
        drop(client);
        let mut first = [0; 10];
        early.read_exact(&mut first).await.unwrap();
        let mut rest = Vec::new();
        early.read_to_end(&mut rest).await.unwrap();
        assert_eq!([&first[..], &rest].concat(), sent);
        // The end is an arrival too, as often as somebody asks.
        poll_fn(|cx| early.poll_arrival(cx)).await;
        assert_eq!(early.into_parts().1, [0; 0]);
    }
}
