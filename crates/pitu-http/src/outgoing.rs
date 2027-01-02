//! A request on its way to the application.

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::io::{self, ErrorKind, IoSlice, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};

use bytes::{Buf, Bytes};
use http::header;
use http::request::Parts;
use http::{Method, Uri};
use http_body::Body;
use tokio::io::AsyncWrite;

use crate::Error;

/// Parts of a body leave together, up to this many and until they have this many
/// bytes. Each write is a system call and can wake the application, and an upload
/// arrives in parts of 16 KiB. Without a length, together they are one chunk.
///
/// The last part goes along as a whole, so there can be almost one part more. Its bytes
/// are in memory already. To hold back some of them would free nothing, and cost a write.
const PARTS: usize = 8;
const TOGETHER: usize = 64 * 1024;
/// With this many bytes there is no other look for more. Over HTTP/1.1 each look takes
/// a part from the client that would not be in memory otherwise.
const ENOUGH: usize = 32 * 1024;
/// Both limits while at most [`FEW`] uploads run on the core. Each write costs more than
/// the bytes in it, but 1,000 uploads would hold 100 MiB with this.
const MUCH: usize = 128 * 1024;
const FEW: usize = 16;
const CHUNKED: &[u8] = b"transfer-encoding: chunked\r\n";
const LAST_CHUNK: &[u8] = b"0\r\n\r\n";
const CHUNK_END: &[u8] = b"\r\n";
const CHUNK_END_AND_LAST: &[u8] = b"\r\n0\r\n\r\n";

/// When the parts of a body leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leaving {
    Now,
    /// After one more look at the body, when other tasks had a turn.
    NextTurn,
    Stopped,
}

thread_local! {
    /// How many uploads of this core still run.
    static RUNNING: Arc<AtomicUsize> = Arc::default();
}

/// Counts an upload as long as it runs. An exchange can end on another thread, so this
/// knows where it began.
#[derive(Debug)]
struct Running(Arc<AtomicUsize>);

impl Running {
    fn new() -> Option<Self> {
        let running = RUNNING.try_with(Arc::clone).ok()?;
        running.fetch_add(1, Ordering::Relaxed);
        Some(Self(running))
    }

    fn is_one_of_few(&self) -> bool {
        self.0.load(Ordering::Relaxed) <= FEW
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Parts of a body that nobody sent, because the connection was of no use. They
/// travel in the extensions of the request that the caller gets back.
#[derive(Debug, Clone, Default)]
pub(crate) struct Taken(VecDeque<Bytes>);

/// The bytes that go out next, and the body that delivers the rest.
#[derive(Debug)]
pub(crate) struct Outgoing<B> {
    /// The head, or the size of a chunk.
    framing: Vec<u8>,
    /// How much of `framing` left.
    written: usize,
    parts: VecDeque<Bytes>,
    /// What follows the parts.
    tail: &'static [u8],
    /// Dropped as soon as the application has all of it.
    body: Option<B>,
    /// Bytes that the body still has to deliver. `None` stands for chunks.
    left: Option<u64>,
    leaving: Leaving,
    /// `None` for a request without a body, and after the end of it.
    running: Option<Running>,
    /// Why the body ends too early. The parts before that leave first.
    broken: Option<Error>,
    /// The last chunk is written or among the bytes that go out next.
    ended: bool,
    unflushed: bool,
    keep_head: bool,
    /// All bytes that the socket took so far.
    sent: u64,
}

impl<B> Outgoing<B> {
    /// Write the head. The body is not touched before somebody asks for its parts.
    pub fn new(parts: &mut Parts, body: B) -> Result<Self, Error>
    where
        B: Body,
    {
        let announced = check(parts)?;
        let Taken(taken) = parts.extensions.remove().unwrap_or_default();
        let ready = taken.iter().map(Bytes::len).sum::<usize>() as u64;
        let known = if body.is_end_stream() {
            Some(0)
        } else {
            body.size_hint().exact()
        };
        let known = known.map(|rest| rest.saturating_add(ready));
        if announced.is_some() && known.is_some() && announced != known {
            return Err(Error::UploadLength);
        }
        let left = announced.or(known);
        let target = target(&parts.uri)?;
        let add_length = left.filter(|_| {
            announced.is_none()
                && (ready > 0 || !body.is_end_stream() || has_meaning(&parts.method))
        });
        let extra = if left.is_none() {
            // The first chunk size can follow the head, in hex and with CRLF.
            CHUNKED.len() + 2 * size_of::<usize>() + 2
        } else {
            add_length.map_or(0, |length| {
                b"content-length: 0\r\n".len() + length.checked_ilog10().unwrap_or(0) as usize
            })
        };
        let mut framing = Vec::with_capacity(room(parts, target) + extra);
        framing.extend_from_slice(parts.method.as_str().as_bytes());
        framing.push(b' ');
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
            framing.extend_from_slice(CHUNKED);
        } else if let Some(length) = add_length {
            // Writing to a vector cannot fail.
            let _ = write!(framing, "content-length: {length}\r\n");
        }
        framing.extend_from_slice(b"\r\n");
        let left = left.map(|left| left.saturating_sub(ready));
        // What a request brings from an earlier try still has to leave.
        let running = if left == Some(0) && ready == 0 {
            None
        } else {
            Running::new()
        };
        Ok(Self {
            framing,
            written: 0,
            parts: taken,
            tail: b"",
            body: Some(body),
            left,
            leaving: Leaving::Now,
            running,
            broken: None,
            ended: false,
            unflushed: false,
            keep_head: false,
            sent: 0,
        })
    }

    /// Only a head by itself can be rewound. A previous unsent attempt may
    /// already have taken parts out of the body.
    pub fn keep_head(&mut self)
    where
        B: Body,
    {
        self.keep_head = self.left == Some(0)
            && self.parts.is_empty()
            && self.body.as_ref().is_some_and(Body::is_end_stream);
    }

    pub fn forget_head(&mut self) {
        if self.keep_head {
            self.keep_head = false;
            if self.written == self.framing.len() {
                self.release();
            }
        }
    }

    fn release(&mut self) {
        self.framing = Vec::new();
        self.written = 0;
    }

    pub fn rewind(&mut self) -> bool {
        if !self.keep_head || self.sent != self.framing.len() as u64 {
            return false;
        }
        self.keep_head = false;
        self.written = 0;
        self.sent = 0;
        self.leaving = Leaving::Now;
        self.unflushed = false;
        true
    }

    /// Bytes wait for the application to take them.
    pub fn is_blocked(&self) -> bool {
        (self.has_bytes() && self.leaving == Leaving::Now) || self.unflushed
    }

    /// Nothing is left to do, because everything was sent or the rest was given up.
    pub fn is_finished(&self) -> bool {
        self.body.is_none() && !self.is_blocked()
    }

    /// The application has the whole request.
    pub fn is_sent(&self) -> bool {
        self.is_finished() && self.leaving != Leaving::Stopped
    }

    /// How many bytes left so far.
    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// The exchange failed. What is here stays, because the request may be sent again.
    pub fn give_up(&mut self) {
        self.running = None;
    }

    /// Send nothing more.
    pub fn stop(&mut self) {
        if self.keep_head {
            self.written = self.framing.len();
        } else {
            self.release();
        }
        self.parts = VecDeque::new();
        self.tail = b"";
        self.body = None;
        self.running = None;
        self.unflushed = false;
        self.leaving = Leaving::Stopped;
    }

    /// The body with the parts that it gave away already, if it is still whole.
    pub fn into_body(self) -> Option<(B, Taken)> {
        let body = self.body.filter(|_| self.broken.is_none())?;
        Some((body, Taken(self.parts)))
    }

    pub fn has_bytes(&self) -> bool {
        self.written < self.framing.len() || !self.parts.is_empty() || !self.tail.is_empty()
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
        let taken = if self.parts.is_empty() && self.tail.is_empty() {
            // Most requests are only a head, and one buffer costs the kernel less.
            ready!(Pin::new(io).poll_write(cx, framing))?
        } else {
            let mut slices = [IoSlice::new(&[]); PARTS + 2];
            slices[0] = IoSlice::new(framing);
            for (slice, part) in slices[1..].iter_mut().zip(&self.parts) {
                *slice = IoSlice::new(part);
            }
            slices[1 + self.parts.len()] = IoSlice::new(self.tail);
            // A socket without vectored writes takes the first one that is not empty.
            let slices = &slices[..self.parts.len() + 2];
            ready!(Pin::new(io).poll_write_vectored(cx, slices))?
        };
        if taken == 0 {
            return Poll::Ready(Err(ErrorKind::WriteZero.into()));
        }
        self.unflushed = true;
        self.sent = self.sent.saturating_add(taken as u64);
        self.advance(taken);
        Poll::Ready(Ok(()))
    }

    fn advance(&mut self, mut taken: usize) {
        let framing = taken.min(self.framing.len() - self.written);
        self.written += framing;
        // A long upload must not hold its head while a body part waits.
        if framing > 0
            && self.written == self.framing.len()
            && self.left.is_some()
            && !self.keep_head
        {
            self.release();
        }
        taken -= framing;
        while let Some(part) = self.parts.front_mut() {
            if taken < part.len() {
                part.advance(taken);
                return;
            }
            taken -= part.len();
            self.parts.pop_front();
        }
        self.tail = &self.tail[taken.min(self.tail.len())..];
        if self.has_bytes() {
            return;
        }
        if self.ended || self.left == Some(0) {
            if self.ended {
                self.release();
            }
            self.parts = VecDeque::new();
            // What the body has beyond its length must not reach the application.
            self.body = None;
            self.running = None;
        }
    }
}

impl<B> Outgoing<B>
where
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    /// Get what the body has by now, to send it together with the head.
    pub fn join_head(&mut self, cx: &mut Context<'_>) {
        let is_ready = match self.left {
            Some(left) => left == 0 || !self.parts.is_empty(),
            None => !self.tail.is_empty(),
        };
        if is_ready || self.broken.is_some() {
            return;
        }
        // Without a part the head leaves alone.
        if let Poll::Ready(Err(error)) = self.poll_parts(cx) {
            self.broken = Some(error);
        }
    }

    /// Get what the body has by now. Only for when no bytes of it are left.
    ///
    /// Over HTTP/1.1 the next part is read only after somebody took the one before.
    /// So as long as each look brings a part, there is another look, in the next turn
    /// of this task. Nothing ever waits for the client.
    pub fn poll_parts(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if let Some(error) = self.broken.take() {
            return Poll::Ready(Err(error));
        }
        self.leaving = Leaving::Now;
        ready!(self.poll_gather(cx))?;
        if self.left.is_none() {
            self.close_chunk();
        }
        Poll::Ready(Ok(()))
    }

    fn poll_gather(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let mut size: usize = self.parts.iter().map(Bytes::len).sum();
        let mut news = false;
        let is_one_of_few = self.running.as_ref().is_some_and(Running::is_one_of_few);
        let (enough, most) = if is_one_of_few {
            (MUCH, MUCH)
        } else {
            (ENOUGH, TOGETHER)
        };
        while !self.is_complete() && size < most && self.parts.len() < PARTS {
            match self.poll_part(cx) {
                Poll::Ready(Ok(Some(part))) if part.is_empty() => break,
                Poll::Ready(Ok(Some(part))) => {
                    size += part.len();
                    self.parts.push_back(part);
                    news = true;
                }
                Poll::Ready(Ok(None)) => {
                    self.ended = self.body.is_some();
                    break;
                }
                // What came before it still leaves.
                Poll::Ready(Err(error)) if size > 0 => {
                    self.broken = Some(error);
                    break;
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                // The head does not wait, so that the application can start.
                Poll::Pending if news && size < enough && self.written == self.framing.len() => {
                    self.leaving = Leaving::NextTurn;
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Poll::Pending if size > 0 => break,
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(()))
    }

    /// The next part of the body, or `None` after the last one.
    fn poll_part(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        let Some(body) = &mut self.body else {
            return Poll::Ready(Ok(None));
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
            None => return Poll::Ready(Ok(None)),
        };
        if let Some(left) = &mut self.left {
            let size = u64::try_from(part.len()).unwrap_or(u64::MAX);
            *left = left.checked_sub(size).ok_or(Error::UploadLength)?;
        }
        Poll::Ready(Ok(Some(part)))
    }

    /// The body has nothing more to deliver.
    fn is_complete(&self) -> bool {
        self.ended || self.left == Some(0)
    }

    /// Put a size before the parts and an end behind them.
    fn close_chunk(&mut self) {
        // A body can say that it is at its end right after its error. The last chunk
        // would make the parts before the error look like the whole body.
        self.ended |= self.broken.is_none() && self.body.as_ref().is_some_and(Body::is_end_stream);
        let size: usize = self.parts.iter().map(Bytes::len).sum();
        // As a chunk, nothing would mean the end.
        if size == 0 {
            self.tail = if self.ended { LAST_CHUNK } else { b"" };
            return;
        }
        self.tail = if self.ended {
            CHUNK_END_AND_LAST
        } else {
            CHUNK_END
        };
        // The first chunk follows the head, which needed more room than a size.
        if self.written == self.framing.len() {
            self.framing.clear();
            self.framing.shrink_to(32);
            self.written = 0;
        }
        // Writing to a vector cannot fail.
        let _ = write!(self.framing, "{size:x}\r\n");
    }
}

/// Whether an application expects a body, so that it should hear that there is none.
/// See RFC 9110, section 8.6. Some answer 411 otherwise.
fn has_meaning(method: &Method) -> bool {
    matches!(*method, Method::POST | Method::PUT | Method::PATCH)
}

/// Room for the head, so that writing it allocates once.
fn room(parts: &Parts, target: &str) -> usize {
    let lines = parts.headers.iter();
    let lines = lines.map(|(name, value)| name.as_str().len() + value.len() + 4);
    let first = parts.method.as_str().len() + target.len() + usize::from(target.starts_with('?'));
    first + b"  HTTP/1.1\r\n\r\n".len() + lines.sum::<usize>()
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

#[cfg(test)]
mod tests {
    use http::Request;
    use http_body_util::Full;

    use super::*;

    #[test]
    fn a_long_upload_releases_the_head() {
        long_upload(false);
    }

    #[test]
    fn a_long_upload_releases_the_head_after_a_short_write() {
        long_upload(true);
    }

    fn long_upload(split: bool) {
        const PART: &[u8] = &[b'x'; 128 * 1024];
        let length = 8 * PART.len();
        let cookie = "a".repeat(8192);
        let head = format!(
            "POST / HTTP/1.1\r\nhost: example.com\r\ncookie: {cookie}\r\ncontent-length: {length}\r\n\r\n"
        );
        let (body, feed) = crate::visitor::Upload::new(Some(length as u64));
        let feed = feed.unwrap();
        let (mut parts, body) = Request::post("/")
            .header("host", "example.com")
            .header("cookie", &cookie)
            .body(body)
            .unwrap()
            .into_parts();
        let mut sent = Outgoing::new(&mut parts, body).unwrap();
        let mut cx = Context::from_waker(std::task::Waker::noop());
        feed.give(Bytes::from_static(PART), None);
        sent.join_head(&mut cx);
        let reserved = sent.framing.capacity();
        let queue = sent.parts.capacity();
        let mut wire = vec![0; head.len()];
        let cut = if split { head.len() - 1 } else { 0 };
        if split {
            let mut first = io::Cursor::new(&mut wire[..cut]);
            assert!(matches!(
                sent.poll_write(&mut first, &mut cx),
                Poll::Ready(Ok(()))
            ));
            assert_eq!(&wire[..cut], &head.as_bytes()[..cut]);
            assert_eq!(sent.framing.capacity(), reserved);
        }
        // The socket takes the rest of the head while the first part is still queued.
        let mut last = io::Cursor::new(&mut wire[cut..]);
        assert!(matches!(
            sent.poll_write(&mut last, &mut cx),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(wire, head.as_bytes());
        let mut output = Vec::with_capacity(length);
        let during = sent.framing.capacity();
        for n in 0..8 {
            if n > 0 {
                feed.give(Bytes::from_static(PART), None);
                assert!(matches!(sent.poll_parts(&mut cx), Poll::Ready(Ok(()))));
            }
            assert_eq!(sent.framing.capacity(), during);
            assert_eq!(sent.parts.capacity(), queue);
            assert!(matches!(
                sent.poll_write(&mut output, &mut cx),
                Poll::Ready(Ok(()))
            ));
        }
        assert_eq!(output.len(), length);
        assert!(output.iter().all(|&byte| byte == b'x'));
        assert_eq!(during, 0);
    }

    #[test]
    fn the_first_chunk_size_fits_behind_the_head() {
        let (body, feed) = crate::visitor::Upload::new(None);
        feed.unwrap().give(
            Bytes::from(vec![0; 100_000]),
            Some(crate::visitor::upload::End::Whole),
        );
        let (mut parts, body) = Request::post("/orders")
            .header("host", "example.com")
            .body(body)
            .unwrap()
            .into_parts();
        let mut sent = Outgoing::new(&mut parts, body).unwrap();
        let first = sent.framing.capacity();
        // One reservation: it also had no reason to grow while the head was written.
        assert_eq!(first, sent.framing.len() + 2 * size_of::<usize>() + 2);
        sent.join_head(&mut Context::from_waker(std::task::Waker::noop()));
        assert!(sent.framing.ends_with(b"chunked\r\n\r\n186a0\r\n"));
        assert_eq!(sent.framing.capacity(), first);
        // The size of the next chunk goes into the same buffer.
        sent.advance(sent.framing.len());
        assert_eq!(sent.framing.capacity(), first);
    }

    #[test]
    fn a_long_target_fits_the_first_buffer() {
        let target = format!("/orders?{}", "filter=x&".repeat(112));
        let cookie = format!("session={}", "a".repeat(592));
        for (method, size) in [("GET", 0), ("POST", 100_000)] {
            let (mut parts, body) = Request::builder()
                .method(method)
                .uri(&target)
                .header("host", "example.com")
                .header("cookie", &cookie)
                .body(Full::new(Bytes::from(vec![0; size])))
                .unwrap()
                .into_parts();
            let sent = Outgoing::new(&mut parts, body).unwrap();
            let length = if size == 0 {
                ""
            } else {
                "content-length: 100000\r\n"
            };
            let expected = format!(
                "{method} {target} HTTP/1.1\r\nhost: example.com\r\ncookie: {cookie}\r\n{length}\r\n"
            );
            assert_eq!(sent.framing, expected.as_bytes());
            // A single reservation covers the request line, fields and final CRLF.
            assert_eq!(sent.framing.capacity(), expected.len());
        }
    }
}
