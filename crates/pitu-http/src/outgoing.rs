//! A request on its way to the application.

use std::error::Error as StdError;
use std::io::{self, ErrorKind, IoSlice, Write};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use http::header::{self, HeaderMap};
use http::request::Parts;
use http::{Method, Uri};
use http_body::Body;
use tokio::io::AsyncWrite;

use crate::Error;

const LAST_CHUNK: &[u8] = b"0\r\n\r\n";
const CHUNK_END: &[u8] = b"\r\n";
const CHUNK_END_AND_LAST: &[u8] = b"\r\n0\r\n\r\n";

/// The bytes that go out next, and the body that delivers the rest.
#[derive(Debug)]
pub(crate) struct Outgoing<B> {
    /// The head, or the size of a chunk.
    framing: Vec<u8>,
    /// How much of `framing` left.
    written: usize,
    part: Bytes,
    /// What follows the part.
    tail: &'static [u8],
    /// Dropped as soon as the application has all of it.
    body: Option<B>,
    /// Bytes that the body still has to deliver. `None` stands for chunks.
    left: Option<u64>,
    /// The last chunk is written or among the bytes that go out next.
    ended: bool,
    unflushed: bool,
    stopped: bool,
}

impl<B> Outgoing<B> {
    /// Write the head. The body is not touched before all of the head left.
    pub fn new(parts: &Parts, body: B) -> Result<Self, Error>
    where
        B: Body,
    {
        let announced = check(parts)?;
        let known = if body.is_end_stream() {
            Some(0)
        } else {
            body.size_hint().exact()
        };
        if announced.is_some() && known.is_some() && announced != known {
            return Err(Error::UploadLength);
        }
        let left = announced.or(known);
        let mut framing = Vec::with_capacity(room(&parts.headers));
        framing.extend_from_slice(parts.method.as_str().as_bytes());
        framing.push(b' ');
        let target = target(&parts.uri)?;
        // `http://example.com?a` has a query and no path. See RFC 9112, section 3.2.1.
        if target.starts_with('?') {
            framing.push(b'/');
        }
        framing.extend_from_slice(target.as_bytes());
        framing.extend_from_slice(b" HTTP/1.1\r\n");
        for (name, value) in &parts.headers {
            framing.extend_from_slice(name.as_ref());
            framing.extend_from_slice(b": ");
            framing.extend_from_slice(value.as_bytes());
            framing.extend_from_slice(b"\r\n");
        }
        if left.is_none() {
            framing.extend_from_slice(b"transfer-encoding: chunked\r\n");
        } else if announced.is_none() && (!body.is_end_stream() || has_meaning(&parts.method)) {
            let length = left.unwrap_or(0);
            // Writing to a vector cannot fail.
            let _ = write!(framing, "content-length: {length}\r\n");
        }
        framing.extend_from_slice(b"\r\n");
        Ok(Self {
            framing,
            written: 0,
            part: Bytes::new(),
            tail: b"",
            body: Some(body),
            left,
            ended: false,
            unflushed: false,
            stopped: false,
        })
    }

    /// Bytes wait for the application to take them.
    pub fn is_blocked(&self) -> bool {
        self.has_bytes() || self.unflushed
    }

    /// Nothing is left to do, because everything was sent or the rest was given up.
    pub fn is_finished(&self) -> bool {
        self.body.is_none() && !self.is_blocked()
    }

    /// The application has the whole request.
    pub fn is_sent(&self) -> bool {
        self.is_finished() && !self.stopped
    }

    /// Send nothing more.
    pub fn stop(&mut self) {
        self.framing = Vec::new();
        self.written = 0;
        self.part = Bytes::new();
        self.tail = b"";
        self.body = None;
        self.unflushed = false;
        self.stopped = true;
    }

    /// The body, if there still is one.
    pub fn into_body(self) -> Option<B> {
        self.body
    }

    pub fn has_bytes(&self) -> bool {
        self.written < self.framing.len() || !self.part.is_empty() || !self.tail.is_empty()
    }

    /// Hand over some of the bytes, or see to it that they leave.
    pub fn poll_write<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.has_bytes() {
            ready!(Pin::new(io).poll_flush(cx))?;
            self.unflushed = false;
            return Poll::Ready(Ok(()));
        }
        let framing = &self.framing[self.written..];
        let slices = [framing, &self.part, self.tail].map(IoSlice::new);
        // A socket without vectored writes takes the first one that is not empty.
        let taken = ready!(Pin::new(io).poll_write_vectored(cx, &slices))?;
        if taken == 0 {
            return Poll::Ready(Err(ErrorKind::WriteZero.into()));
        }
        self.unflushed = true;
        self.advance(taken);
        Poll::Ready(Ok(()))
    }

    fn advance(&mut self, taken: usize) {
        let framing = taken.min(self.framing.len() - self.written);
        self.written += framing;
        let part = (taken - framing).min(self.part.len());
        self.part.advance(part);
        let tail = (taken - framing - part).min(self.tail.len());
        self.tail = &self.tail[tail..];
        if self.has_bytes() {
            return;
        }
        self.part = Bytes::new();
        if self.ended || self.left == Some(0) {
            self.framing = Vec::new();
            self.written = 0;
            // What the body has beyond its length must not reach the application.
            self.body = None;
        }
    }
}

impl<B> Outgoing<B>
where
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    /// Get the next part of the body. Only for when no bytes are left.
    pub fn poll_part(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let Some(body) = &mut self.body else {
            return Poll::Ready(Ok(()));
        };
        let frame = if body.is_end_stream() {
            None
        } else {
            ready!(Pin::new(&mut *body).poll_frame(cx))
        };
        let part = match frame {
            Some(Ok(frame)) => frame.into_data().unwrap_or_default(),
            Some(Err(error)) => return Poll::Ready(Err(Error::Upload(error.into()))),
            None if self.left.is_some() => return Poll::Ready(Err(Error::UploadLength)),
            None => {
                self.tail = LAST_CHUNK;
                self.ended = true;
                return Poll::Ready(Ok(()));
            }
        };
        // As a chunk, nothing would mean the end.
        if part.is_empty() {
            return Poll::Ready(Ok(()));
        }
        let size = u64::try_from(part.len()).unwrap_or(u64::MAX);
        if let Some(left) = &mut self.left {
            *left = left.checked_sub(size).ok_or(Error::UploadLength)?;
        } else {
            self.ended = body.is_end_stream();
            self.tail = if self.ended {
                CHUNK_END_AND_LAST
            } else {
                CHUNK_END
            };
            // The head needed more room than a size ever does.
            self.framing.clear();
            self.framing.shrink_to(32);
            self.written = 0;
            let _ = write!(self.framing, "{size:x}\r\n");
        }
        self.part = part;
        Poll::Ready(Ok(()))
    }
}

/// Whether an application expects a body, so that it should hear that there is none.
/// See RFC 9110, section 8.6. Some answer 411 otherwise.
fn has_meaning(method: &Method) -> bool {
    matches!(*method, Method::POST | Method::PUT | Method::PATCH)
}

/// Room for the head, so that writing it allocates once.
fn room(headers: &HeaderMap) -> usize {
    let lines = headers.iter();
    let lines = lines.map(|(name, value)| name.as_str().len() + value.len() + 4);
    256 + lines.sum::<usize>()
}

/// Refuse what an application could read in two ways. Returns the announced length.
fn check(parts: &Parts) -> Result<Option<u64>, Error> {
    if parts.method == Method::CONNECT {
        return Err(Error::Invalid("CONNECT asks for a tunnel"));
    }
    let mut hosts = parts.headers.get_all(header::HOST).iter();
    if hosts.next().is_none() || hosts.next().is_some() {
        return Err(Error::Invalid("it needs one Host header"));
    }
    if parts.headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(Error::Invalid(
            "the transfer coding is not up to the caller",
        ));
    }
    let mut lengths = parts.headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(length) = lengths.next() else {
        return Ok(None);
    };
    let number = crate::answer::number(length.as_bytes());
    if number.is_none() || lengths.next().is_some() {
        return Err(Error::Invalid("the length of the body is ambiguous"));
    }
    Ok(number)
}

fn target(uri: &Uri) -> Result<&str, Error> {
    let target = uri.path_and_query().map_or("/", |target| target.as_str());
    let is_path = target.starts_with(['/', '?']) || target == "*";
    // The types see to this already. A line break here would be a second request.
    let is_clean = target.bytes().all(|byte| byte > b' ' && byte != 0x7f);
    if uri.authority().is_some() || !is_path || !is_clean {
        return Err(Error::Invalid("the target is not a path"));
    }
    Ok(target)
}
