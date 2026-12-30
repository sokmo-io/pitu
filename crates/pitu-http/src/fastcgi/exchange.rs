//! One request to PHP-FPM and its answer.

use std::error::Error as StdError;
use std::future::poll_fn;
use std::mem;
use std::task::{Context, Poll, ready};

use bytes::{Bytes, BytesMut};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Response, StatusCode};
use http_body::{Body, SizeHint};
use memchr::memrchr;
use tokio::io::{AsyncRead, AsyncWrite};

use super::sending::Sending;
use super::{Params, Piece, Records};
use crate::answer::{Reason, one_length};
use crate::lines::{Lines, fields};
use crate::{Error, Refusal, Settings, Stage, room};

/// How many steps the request may take before it is the turn of the answer.
const STEPS: usize = 32;
/// The most that is kept of the messages for the log. A script can write without an end.
const MOST_SAID: usize = 8 * 1024;
const STATUS: HeaderName = HeaderName::from_static("status");

/// What the visitor gets of what comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Head,
    /// So many bytes. A script that writes more than it announced loses the rest.
    Length(u64),
    /// Everything until the end of the request.
    Rest,
    /// Nothing more. The script can still be at work.
    Done,
    Failed,
}

/// A request on its way to PHP-FPM, and its answer. Dropping it closes the connection.
///
/// First ask for the head with [`poll_head`](Self::poll_head), and then for the body with
/// [`poll_data`](Self::poll_data). Both also send the request. After the body, the script
/// may still be at work. [`poll_end`](Self::poll_end) waits for it, because a script that
/// writes to a closed connection is stopped.
///
/// The body is complete with the length that the script announced, or without one at the last
/// record. A connection that closes before that is an error.
#[derive(Debug)]
pub struct Exchange<S, B> {
    io: S,
    settings: Settings,
    /// The method was `HEAD`, so the answer has no body.
    is_head: bool,
    sending: Sending<B>,
    records: Records,
    lines: Lines,
    reading: Reading,
    /// Bytes of the answer that nobody looked at yet.
    unread: BytesMut,
    said: Vec<u8>,
    /// How much more is kept of the messages for the log.
    said_left: usize,
}

impl<S, B> Exchange<S, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error: Into<Box<dyn StdError + Send + Sync>>> + Unpin,
{
    /// Prepare to send a request on a new connection. It leaves when this is polled.
    ///
    /// `ready` is the part of the body that arrived already, and `body` delivers the rest.
    /// Together they have `length` bytes, which `CONTENT_LENGTH` has to say too: PHP reads
    /// no more than that, and waits when there is less.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UploadLength`] if that cannot be true.
    pub fn new(
        io: S,
        params: Params,
        is_head: bool,
        ready: Bytes,
        body: Option<B>,
        length: u64,
        settings: Settings,
    ) -> Result<Self, Error> {
        Ok(Self {
            io,
            settings,
            is_head,
            sending: Sending::new(params, ready, body, length)?,
            records: Records::default(),
            lines: Lines::default(),
            reading: Reading::Head,
            unread: BytesMut::new(),
            said: Vec::new(),
            said_left: MOST_SAID,
        })
    }

    /// Send the request and wait for the head of its answer.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange. After [`Error::Unsent`], [`into_body`](Self::into_body)
    /// returns the body for another try.
    pub fn poll_head(&mut self, cx: &mut Context<'_>) -> Poll<Result<Response<()>, Error>> {
        if self.reading != Reading::Head {
            return Poll::Ready(Err(Error::OutOfTurn));
        }
        let head = ready!(self.poll_answer(cx));
        Poll::Ready(head.map_err(|error| self.fail(error)))
    }

    /// The next part of the answer's body, or `None` after the last one. PHP-FPM is not read
    /// any further until then.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange, and `None` follows it.
    pub fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Error>>> {
        match self.reading {
            Reading::Head => return Poll::Ready(Some(Err(Error::OutOfTurn))),
            Reading::Done | Reading::Failed => return Poll::Ready(None),
            Reading::Length(_) | Reading::Rest => {}
        }
        let part = ready!(self.poll_part(cx));
        Poll::Ready(part.map_err(|error| self.fail(error)).transpose())
    }

    /// Send the rest of the request without a look at the answer.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub fn poll_upload(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if self.reading == Reading::Failed {
            return Poll::Ready(Err(Error::OutOfTurn));
        }
        let sent = ready!(self.poll_send(cx));
        Poll::Ready(sent.map_err(|error| self.fail(error)))
    }

    /// Wait until the script is done, and drop what it still writes. Only for after the end
    /// of the body.
    ///
    /// # Errors
    ///
    /// Any error ends the exchange.
    pub fn poll_end(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if self.reading != Reading::Done {
            return Poll::Ready(Err(Error::OutOfTurn));
        }
        if let Poll::Ready(Err(error)) = self.poll_send(cx) {
            return Poll::Ready(Err(self.fail(error)));
        }
        while !self.records.is_end() {
            let read = ready!(self.poll_read(cx));
            self.unread.clear();
            if let Err(error) = read {
                return Poll::Ready(Err(self.fail(error)));
            }
        }
        Poll::Ready(Ok(()))
    }

    /// [`poll_head`](Self::poll_head) as a future.
    ///
    /// # Errors
    ///
    /// The same.
    pub async fn head(&mut self) -> Result<Response<()>, Error> {
        poll_fn(|cx| self.poll_head(cx)).await
    }

    /// [`poll_data`](Self::poll_data) as a future.
    ///
    /// # Errors
    ///
    /// The same.
    pub async fn data(&mut self) -> Option<Result<Bytes, Error>> {
        poll_fn(|cx| self.poll_data(cx)).await
    }

    /// Send nothing more of the request, whatever is left of it. For when nobody waits for the
    /// answer any more, and only the end of the script matters. PHP sees that the request broke
    /// off.
    pub fn give_up(&mut self) {
        self.sending.give_up();
    }

    /// Read at most this many bytes at once from now on.
    pub fn limit_parts(&mut self, bytes: usize) {
        self.settings.part_bytes = bytes;
    }

    /// Which side has to act. A caller can use it to pick a limit on time.
    pub fn stage(&self) -> Stage {
        if self.sending.is_finished() {
            Stage::Sent
        } else if self.sending.has_bytes() {
            Stage::Sending
        } else {
            Stage::Receiving
        }
    }

    /// How much of the body is here already, because PHP sent it together with the head.
    pub fn ready_bytes(&self) -> usize {
        self.unread.len()
    }

    /// Whether some of the request's body can still come.
    pub fn is_uploading(&self) -> bool {
        self.sending.is_uploading()
    }

    /// How many bytes of the request the socket took so far.
    pub fn sent_bytes(&self) -> u64 {
        self.sending.sent()
    }

    /// The body, if nothing of the request left. Only then may it be sent again.
    pub fn into_body(self) -> Option<(Bytes, Option<B>)> {
        self.sending.into_body()
    }

    /// The lines that PHP wrote for the log since the last call, and with `is_last` also one
    /// that has no end yet. All calls together return at most 8 KiB.
    pub fn take_said(&mut self, is_last: bool) -> Vec<u8> {
        let end = if is_last {
            self.said.len()
        } else {
            memrchr(b'\n', &self.said).map_or(0, |feed| feed + 1)
        };
        let unfinished = self.said.split_off(end);
        mem::replace(&mut self.said, unfinished)
    }

    /// Whether PHP is done with the request, so that its connection is of no more use.
    pub fn is_over(&self) -> bool {
        self.records.is_end()
    }

    /// Whether the visitor has all of the answer.
    pub fn is_end_stream(&self) -> bool {
        self.reading == Reading::Done || self.size_hint().exact() == Some(0)
    }

    /// How much is left of the body, as far as that is known.
    pub fn size_hint(&self) -> SizeHint {
        match self.reading {
            Reading::Done => SizeHint::with_exact(0),
            Reading::Length(left) => SizeHint::with_exact(left),
            Reading::Rest if self.records.is_end() => {
                SizeHint::with_exact(self.unread.len() as u64)
            }
            Reading::Head | Reading::Rest | Reading::Failed => SizeHint::default(),
        }
    }

    fn fail(&mut self, error: Error) -> Error {
        self.reading = Reading::Failed;
        self.unread = BytesMut::new();
        error
    }

    /// Send as much of the request as PHP-FPM takes. It is ready when nothing is left to
    /// send.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        for _ in 0..STEPS {
            if self.sending.is_finished() {
                return Poll::Ready(Ok(()));
            }
            match ready!(self.sending.poll_step(&mut self.io, cx))? {
                Ok(()) => {}
                Err(_) if self.sending.sent() == 0 => return Poll::Ready(Err(Error::Unsent)),
                // It can have answered before it closed.
                Err(_) => self.sending.stop(),
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// Read once, and keep what belongs to the answer.
    fn poll_read(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let (records, unread) = (&mut self.records, &mut self.unread);
        let (said, said_left) = (&mut self.said, &mut self.said_left);
        let read = room::poll_read(&mut self.io, cx, self.settings.part_bytes, |mut bytes| {
            if bytes.is_empty() {
                return Err(Error::Cut);
            }
            unread.reserve(bytes.len());
            while let Some(piece) = records.next(&mut bytes)? {
                match piece {
                    Piece::Out(part) => unread.extend_from_slice(part),
                    Piece::Error(part) => {
                        let part = &part[..part.len().min(*said_left)];
                        *said_left -= part.len();
                        said.extend_from_slice(part);
                    }
                    Piece::End => {}
                }
            }
            Ok(())
        });
        ready!(read).map_err(Error::Io)??;
        if self.records.is_end() {
            // PHP reads what is left of a request before it takes the next one, so it must
            // not wait for that.
            self.sending.stop();
        }
        Poll::Ready(Ok(()))
    }

    fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<Result<Response<()>, Error>> {
        if let Poll::Ready(sent) = self.poll_send(cx) {
            sent?;
        }
        loop {
            let Settings {
                head_bytes,
                headers,
                ..
            } = self.settings;
            // This has no line before the headers.
            if let Some(end) = self.lines.end(&self.unread, head_bytes, headers)? {
                let head = self.unread.split_to(end).freeze();
                return Poll::Ready(self.begin(&head));
            }
            if self.records.is_end() {
                return Poll::Ready(Err(if self.unread.is_empty() {
                    Error::Closed
                } else {
                    Refusal::HeadEnd.into()
                }));
            }
            match ready!(self.poll_read(cx)) {
                Err(Error::Io(_)) if !self.unread.is_empty() => {
                    return Poll::Ready(Err(Error::Cut));
                }
                Err(Error::Cut) if self.unread.is_empty() => {
                    return Poll::Ready(Err(Error::Closed));
                }
                read => read?,
            }
        }
    }

    /// Read the head and get ready for the body.
    fn begin(&mut self, head: &Bytes) -> Result<Response<()>, Error> {
        let lines = mem::take(&mut self.lines).count;
        let mut headers = fields(head, 0, lines, self.settings.separate_values)?;
        let mut response = Response::new(());
        if let Some((status, reason)) = status(&mut headers)? {
            *response.status_mut() = status;
            if let Some(reason) = reason {
                response.extensions_mut().insert(reason);
            }
        }
        // The records say where the body ends, and a coding would say it a second time.
        if headers.contains_key(header::TRANSFER_ENCODING) {
            return Err(Refusal::TransferCoding.into());
        }
        let length = one_length(&mut headers)?;
        let status = response.status();
        let has_no_body =
            self.is_head || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
        self.reading = match length {
            _ if has_no_body => Reading::Done,
            Some(0) => Reading::Done,
            Some(length) => Reading::Length(length),
            None => Reading::Rest,
        };
        if self.reading == Reading::Done {
            // Nobody asks for this, and the script can work for a long time.
            self.unread = BytesMut::new();
        }
        *response.headers_mut() = headers;
        Ok(response)
    }

    fn poll_part(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        if let Poll::Ready(sent) = self.poll_send(cx) {
            sent?;
        }
        loop {
            if !self.unread.is_empty() {
                let mut part = mem::take(&mut self.unread).freeze();
                if let Reading::Length(left) = &mut self.reading {
                    let most = usize::try_from(*left).unwrap_or(usize::MAX);
                    part.truncate(most);
                    *left -= part.len() as u64;
                    if *left == 0 {
                        self.reading = Reading::Done;
                    }
                }
                return Poll::Ready(Ok(Some(part)));
            }
            if self.records.is_end() {
                if let Reading::Length(_) = self.reading {
                    return Poll::Ready(Err(Error::Cut));
                }
                self.reading = Reading::Done;
                return Poll::Ready(Ok(None));
            }
            ready!(self.poll_read(cx))?;
        }
    }
}

/// The status of an answer, which leaves its headers. Without one it is a 200.
fn status(headers: &mut HeaderMap) -> Result<Option<(StatusCode, Option<Reason>)>, Refusal> {
    let mut lines = headers.get_all(&STATUS).iter();
    let Some(line) = lines.next() else {
        return Ok(None);
    };
    if lines.next().is_some() {
        return Err(Refusal::StatusLine);
    }
    let (code, reason) = line
        .as_bytes()
        .split_at_checked(3)
        .ok_or(Refusal::StatusLine)?;
    let status = StatusCode::from_bytes(code).map_err(|_| Refusal::StatusLine)?;
    // Nobody asked for an interim answer, and FastCGI has no place for the next head.
    if status.is_informational() {
        return Err(Refusal::StatusLine);
    }
    let reason = match reason {
        [] => reason,
        [b' ', reason @ ..] => reason,
        _ => return Err(Refusal::StatusLine),
    };
    let usual = status.canonical_reason().map(str::as_bytes);
    let own = !reason.is_empty() && usual != Some(reason);
    let reason = if own {
        // The value of a header has only characters that a reason may have too.
        let reason = HeaderValue::from_bytes(reason).map_err(|_| Refusal::StatusLine)?;
        Some(Reason::new(reason))
    } else {
        None
    };
    headers.remove(&STATUS);
    Ok(Some((status, reason)))
}
