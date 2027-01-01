//! A connection that no request uses.

use std::pin::Pin;
use std::task::{Context, Waker};

use bytes::Bytes;
use http::Request;
use http_body::Body;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{Error, Exchange, Settings};

/// An open connection to an application, between two requests.
///
/// There are two ways to get one: from a new socket, or from an exchange that
/// ended so well that another request can follow. So whatever holds a
/// `Connection` cannot hold one with half an answer on it.
#[derive(Debug)]
pub struct Connection<S> {
    pub(crate) io: S,
}

impl<S> Connection<S> {
    /// Use a socket that was just connected.
    pub fn new(io: S) -> Self {
        Self { io }
    }

    /// The socket.
    pub fn get_ref(&self) -> &S {
        &self.io
    }
}

impl<S: AsyncRead + Unpin> Connection<S> {
    /// Whether the application neither closed the connection nor said something
    /// that nobody asked for. Use the connection only if this is true: a byte that
    /// arrived is gone after this.
    pub fn is_quiet(&mut self) -> bool {
        is_quiet(&mut self.io, &mut Context::from_waker(Waker::noop()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    /// Prepare to send a request. It leaves when the exchange is polled.
    ///
    /// The target has to be a path or `*`, and the Host header has to be there. The
    /// body goes out with the length in Content-Length, or with the exact length
    /// that it knows, or in chunks. Trailers are dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for a request that an application could read in
    /// two ways.
    pub fn send<B>(self, request: Request<B>, settings: Settings) -> Result<Exchange<S, B>, Error>
    where
        B: Body<Data = Bytes, Error: Into<Box<dyn std::error::Error + Send + Sync>>> + Unpin,
    {
        Exchange::new(self.io, request, settings)
    }
}

pub(crate) fn is_quiet<S: AsyncRead + Unpin>(io: &mut S, cx: &mut Context<'_>) -> bool {
    let mut byte = [0];
    let mut buffer = ReadBuf::new(&mut byte);
    Pin::new(io).poll_read(cx, &mut buffer).is_pending()
}
