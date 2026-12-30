//! What a stream has to do: call the application, pass it the upload, and keep what
//! comes back until it can leave.

use std::error::Error as StdError;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::response::Parts;
use http::{HeaderValue, Method, Response, StatusCode, header};
use http_body::Body;

use crate::visitor::form::{Extent, Form};
use crate::visitor::upload::{Appetite, End, Feed};

/// The work for one request.
#[derive(Debug)]
pub(super) struct Work<F, B> {
    pub(super) answer: Answer<F, B>,
    /// `None` when the request has no body, or nobody gets more of it.
    pub(super) upload: Option<Incoming>,
    pub(super) word: Word,
    /// The application may have something new.
    pub(super) is_awake: bool,
    /// The memory of the request, until its answer comes.
    pub(super) head_bytes: usize,
    /// Pitu refused the request, so it earns nothing.
    pub(super) is_refusal: bool,
}

/// Whether bytes of the answer wait for the visitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Supply {
    Ready,
    /// Without a length, the news may be just the end.
    Unpolled,
    Empty,
}

impl<F, B> Work<F, B> {
    pub(super) fn supply(&self) -> Supply {
        let Answer::Body(body) = &self.answer else {
            return Supply::Empty;
        };
        match body.progress() {
            Progress::Part => Supply::Ready,
            Progress::Unknown if self.is_awake && body.has_length() => Supply::Ready,
            Progress::Unknown if self.is_awake => Supply::Unpolled,
            Progress::Unknown | Progress::End | Progress::Broken => Supply::Empty,
        }
    }
}

/// `100 Continue`, without which the visitor may never send its body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Word {
    /// Nobody waits for it, or it left.
    Done,
    /// It leaves when the application wants the body.
    Owed,
    /// It leaves next.
    Due,
}

#[derive(Debug)]
pub(super) enum Answer<F, B> {
    /// The application works on it.
    Waiting(Pin<Box<F>>, Method),
    /// The head is there and did not leave.
    Head(Box<Head<B>>),
    /// The body is on its way.
    Body(Outgoing<B>),
    /// All of it left.
    Done,
}

#[derive(Debug)]
pub(super) struct Head<B> {
    pub(super) parts: Parts,
    /// The length to state.
    pub(super) length: Option<u64>,
    /// `None` when there is no body. One that has no bytes can be here for the caller.
    pub(super) body: Option<Outgoing<B>>,
}

impl<B> Head<B> {
    /// Nothing follows the head.
    pub(super) fn is_all(&self) -> bool {
        let body = self.body.as_ref();
        body.is_none_or(|body| body.progress() == Progress::End)
    }
}

impl<B: Body> Head<B> {
    /// Take what the application gave. An answer that has two readings is an error, and
    /// nothing of it may leave. Then the body comes back if the caller wants to keep it.
    pub(super) fn new(
        response: Response<B>,
        asked: &Method,
        read: Option<Read<B>>,
    ) -> Result<Self, Option<Outgoing<B>>> {
        let (parts, body) = response.into_parts();
        let Ok(form) = Form::of(&parts, body.size_hint().exact(), asked) else {
            return Err(Outgoing::over(body, read));
        };
        let missing = match form.extent {
            Extent::Nothing | Extent::Length(0) => None,
            Extent::Length(length) => Some(Some(length)),
            Extent::Unknown if body.is_end_stream() => None,
            Extent::Unknown => Some(None),
        };
        Ok(Self {
            parts,
            length: form.length,
            body: match missing {
                Some(missing) => Some(Outgoing::new(body, missing)),
                None => Outgoing::over(body, read),
            },
        })
    }

    /// The short answer to a request that was refused.
    pub(super) fn refuse(status: StatusCode, date: Option<HeaderValue>) -> Self {
        let mut parts = Response::new(()).into_parts().0;
        parts.status = status;
        if let Some(date) = date {
            parts.headers.insert(header::DATE, date);
        }
        Self {
            parts,
            length: Some(0),
            body: None,
        }
    }
}

impl<B> Head<B> {
    /// The same with the words of the caller, which do not follow a HEAD.
    pub(super) fn worded(
        answer: Response<Bytes>,
        date: Option<HeaderValue>,
        is_head: bool,
    ) -> Self {
        let (mut parts, text) = answer.into_parts();
        if let Some(date) = date {
            parts.headers.entry(header::DATE).or_insert(date);
        }
        Self {
            parts,
            length: Some(text.len() as u64),
            body: (!is_head && !text.is_empty()).then(|| Outgoing::text(text)),
        }
    }
}

/// Tells the body of an answer how many bytes it should give at most.
pub(super) type Tell<B> = fn(Pin<&mut B>, usize);
/// Tells the body of an answer that nobody asks it for more.
pub(super) type Read<B> = fn(Pin<&mut B>, Why);

/// Why nobody asks an answer for more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Its last part came, or nothing of it can leave.
    Read,
    /// It gave nothing for too long, although the visitor would have taken it. Its request
    /// ends now. A caller who counts what visitors drop does not count this one.
    Quiet,
}

/// The body of an answer. At most one part of it is here.
#[derive(Debug)]
pub(super) struct Outgoing<B> {
    /// `None` after its last part, so that a slow visitor does not hold up whoever
    /// made it. A body that hears about its end stays.
    body: Option<Pin<Box<B>>>,
    /// The last part came.
    is_read: bool,
    pub(super) part: Bytes,
    /// The bytes that the application still owes, if the answer has a length.
    missing: Option<u64>,
    /// The visitor must see that something is missing.
    is_broken: bool,
    /// Some of it left.
    pub(super) has_begun: bool,
}

/// How the body of an answer goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Progress {
    /// There is a part.
    Part,
    /// The application has to be asked for one.
    Unknown,
    /// Everything left.
    End,
    /// Everything that is there left, and the rest will never come.
    Broken,
}

impl<B> Outgoing<B> {
    pub(super) fn has_length(&self) -> bool {
        self.missing.is_some()
    }

    pub(super) fn progress(&self) -> Progress {
        if !self.part.is_empty() {
            Progress::Part
        } else if self.is_broken {
            Progress::Broken
        } else if self.is_read {
            Progress::End
        } else {
            Progress::Unknown
        }
    }

    /// Nothing comes after the part that is there.
    pub(super) fn is_last(&self) -> bool {
        self.is_read && !self.is_broken
    }

    /// Report a stream deadline before the body is dropped.
    pub(super) fn expired(&mut self, expired: impl FnOnce(&B), quiet: Option<Read<B>>) {
        if let Some(body) = &mut self.body {
            expired(body);
            if let Some(read) = quiet {
                read(body.as_mut(), Why::Quiet);
            }
        }
    }

    /// The body, if the caller wants to keep it until its last byte left.
    pub(super) fn into_body(self) -> Option<Pin<Box<B>>> {
        self.body
    }

    fn new(body: B, missing: Option<u64>) -> Self {
        Self {
            body: Some(Box::pin(body)),
            is_read: false,
            part: Bytes::new(),
            missing,
            is_broken: false,
            has_begun: false,
        }
    }

    /// A body that is here already.
    fn text(part: Bytes) -> Self {
        Self {
            body: None,
            is_read: true,
            part,
            missing: None,
            is_broken: false,
            has_begun: false,
        }
    }

    /// A body of which nothing leaves. It is only here for a caller who keeps it.
    fn over(body: B, read: Option<Read<B>>) -> Option<Self> {
        read.map(|read| {
            let mut body = Self::new(body, None);
            body.finish(Some(read));
            body
        })
    }

    fn finish(&mut self, read: Option<Read<B>>) {
        match (read, &mut self.body) {
            (Some(read), Some(body)) => read(body.as_mut(), Why::Read),
            _ => self.body = None,
        }
        self.is_read = true;
        self.is_broken |= self.missing.is_some_and(|missing| missing > 0);
    }
}

impl<B> Outgoing<B>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    /// Ask the application for a part, of which `room` bytes can leave now.
    pub(super) fn poll(
        &mut self,
        cx: &mut Context<'_>,
        room: usize,
        tell: Option<Tell<B>>,
        read: Option<Read<B>>,
    ) -> Poll<()> {
        let Some(body) = self.body.as_mut().filter(|_| !self.is_read) else {
            return Poll::Ready(());
        };
        if let Some(tell) = tell {
            tell(body.as_mut(), room);
        }
        let Poll::Ready(frame) = body.as_mut().poll_frame(cx) else {
            return Poll::Pending;
        };
        match frame {
            Some(Ok(frame)) => {
                // Trailers are dropped, as in the other direction.
                self.part = frame.into_data().unwrap_or_default();
                if let Some(missing) = &mut self.missing {
                    if let Some(left) = missing.checked_sub(self.part.len() as u64) {
                        *missing = left;
                    } else {
                        // Never a byte more than the head said.
                        self.part = Bytes::new();
                        self.is_broken = true;
                    }
                }
                if self.is_broken || self.missing == Some(0) || body.is_end_stream() {
                    self.finish(read);
                }
            }
            Some(Err(_)) => {
                self.is_broken = true;
                self.finish(read);
            }
            None => self.finish(read),
        }
        Poll::Ready(())
    }
}

/// What the application is done with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Taken {
    /// These open the windows.
    pub(super) bytes: u32,
    /// The visitor gets the price of these back.
    pub(super) small_frames: u32,
}

impl Taken {
    fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.small_frames += other.small_frames;
    }
}

/// The body of a request between the connection and the application. The window of the
/// stream limits how much of it is here.
#[derive(Debug)]
pub(super) struct Incoming {
    feed: Feed,
    /// Bytes that the application did not ask for yet. One piece, because small frames
    /// would each cost more than their bytes.
    waiting: Vec<u8>,
    /// The end arrived, and the application does not know it yet.
    end: Option<End>,
    /// The part that the application has.
    given: Taken,
    /// The small frames in `waiting`.
    small: u32,
    /// The application got the end.
    is_complete: bool,
    /// The application has what is there and waits.
    is_hungry: bool,
    /// Something arrived since the last look.
    is_new: bool,
}

impl Incoming {
    pub(super) fn new(feed: Feed) -> Self {
        Self {
            feed,
            waiting: Vec::new(),
            end: None,
            given: Taken::default(),
            small: 0,
            is_complete: false,
            is_hungry: false,
            is_new: true,
        }
    }

    /// Bytes arrived.
    pub(super) fn add(&mut self, text: &[u8]) {
        let size = self.waiting.len() + text.len();
        if size > self.waiting.capacity() {
            // Not twice as much each time, or it would take twice what the window allows.
            let size = if size < STEP {
                size.next_power_of_two()
            } else {
                size.next_multiple_of(STEP)
            };
            self.waiting.reserve_exact(size - self.waiting.len());
        }
        self.waiting.extend_from_slice(text);
        self.is_new = true;
    }

    /// A small frame arrived, maybe without bytes.
    pub(super) fn count_small(&mut self) {
        self.small += 1;
        self.is_new = true;
    }

    /// Nothing more arrives.
    pub(super) fn end(&mut self, end: End) {
        self.end = Some(end);
        self.is_new = true;
    }

    pub(super) fn is_new(&self) -> bool {
        self.is_new
    }

    pub(super) fn is_hungry(&self) -> bool {
        self.is_hungry
    }

    /// The application has all of it.
    pub(super) fn is_complete(&self) -> bool {
        self.is_complete
    }

    /// What arrived and is not taken.
    pub(super) fn held(&self) -> Taken {
        let mut held = self.waiting();
        held.add(self.given);
        held
    }

    fn waiting(&self) -> Taken {
        Taken {
            // The window of a stream is far below 4 GiB.
            bytes: u32::try_from(self.waiting.len()).unwrap_or(u32::MAX),
            small_frames: self.small,
        }
    }

    pub(super) fn memory(&self) -> usize {
        self.waiting.capacity()
    }

    /// Hand over what is there. Returns what the application took, and is ready when it
    /// wants no more.
    pub(super) fn poll(&mut self, cx: &mut Context<'_>) -> (Taken, Poll<()>) {
        let mut taken = Taken::default();
        self.is_new = false;
        loop {
            let appetite = self.feed.poll_appetite(cx);
            self.is_hungry = appetite == Appetite::Hungry;
            match appetite {
                Appetite::Busy => return (taken, Poll::Pending),
                Appetite::Done => {
                    taken.add(self.held());
                    return (taken, Poll::Ready(()));
                }
                Appetite::Hungry => {
                    taken.add(std::mem::take(&mut self.given));
                    let waiting = self.waiting();
                    self.small = 0;
                    if self.waiting.is_empty() && self.end.is_none() {
                        // At most frames without bytes.
                        taken.add(waiting);
                        return (taken, Poll::Pending);
                    }
                    let part = std::mem::take(&mut self.waiting);
                    self.given = waiting;
                    self.is_complete = self.end.is_some();
                    self.feed.give(part.into(), self.end.take());
                }
            }
        }
    }
}

/// How much more memory an upload gets at once.
const STEP: usize = 4 * 1024;
