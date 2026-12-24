//! The body of a request on its way to the application, whatever brings it.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use http_body::{Frame, SizeHint};

use super::Error;
use crate::Refusal;

/// Room for one part, between the task of the connection and whoever reads the
/// upload. That can be another task.
#[derive(Debug, Default)]
struct Slot {
    part: Option<Bytes>,
    /// Nothing comes after `part`.
    end: Option<End>,
    /// The application asked for a part and waits for it.
    reader: Option<Waker>,
    /// The application does not want any more.
    dropped: bool,
    /// The application saw the end.
    finished: bool,
    connection: Option<Waker>,
}

/// Why no part comes any more.
#[derive(Debug, Clone, Copy)]
pub(crate) enum End {
    Whole,
    Refused(Refusal),
    Left,
}

/// What the application does with an upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Appetite {
    /// It did not ask yet, or has not taken the last part.
    Busy,
    /// It is done with the last part and waits for the next one.
    Hungry,
    /// It has everything, or wants no more.
    Done,
}

type Shared = Arc<Mutex<Slot>>;

/// Run `change` and wake whoever it returns, without the lock.
fn with(slot: &Shared, change: impl FnOnce(&mut Slot) -> Option<Waker>) {
    // No code of a caller runs under the lock, so its state is always complete.
    let waker = change(&mut slot.lock().unwrap_or_else(PoisonError::into_inner));
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// The body of a request. It is read from the connection only when it is polled, so a
/// slow application holds up the visitor and not the memory of Pitu.
#[derive(Debug)]
pub struct Upload {
    /// `None` if there is no body.
    slot: Option<Shared>,
    /// How many bytes are left, if the request said it.
    left: Option<u64>,
}

impl Upload {
    /// `length` is `None` if the request does not say it.
    pub(crate) fn new(length: Option<u64>) -> (Self, Option<Feed>) {
        let slot = (length != Some(0)).then(Shared::default);
        let feed = slot.clone().map(Feed);
        (Self { slot, left: length }, feed)
    }
}

impl http_body::Body for Upload {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let Some(slot) = &self.slot else {
            return Poll::Ready(None);
        };
        let mut next = Poll::Pending;
        with(slot, |slot| {
            if let Some(part) = slot.part.take() {
                next = Poll::Ready(Some(Ok(part)));
                return None;
            }
            if let Some(end) = slot.end {
                next = Poll::Ready(match end {
                    End::Whole => None,
                    End::Refused(refusal) => Some(Err(Error::Refused(refusal))),
                    End::Left => Some(Err(Error::Left)),
                });
                slot.finished = true;
                return slot.connection.take();
            }
            slot.reader = Some(cx.waker().clone());
            slot.connection.take()
        });
        if let (Poll::Ready(Some(Ok(part))), Some(left)) = (&next, &mut self.left) {
            *left -= part.len() as u64;
        }
        next.map_ok(Frame::data)
    }

    fn is_end_stream(&self) -> bool {
        self.left == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.left
            .map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if let Some(slot) = &self.slot {
            with(slot, |slot| {
                slot.dropped = true;
                slot.part = None;
                slot.connection.take()
            });
        }
    }
}

/// The side of the connection. Dropping it ends the upload, if nothing did before.
#[derive(Debug)]
pub(crate) struct Feed(Shared);

impl Feed {
    /// Wait until the application drops the upload.
    pub(super) fn poll_dropped(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut dropped = Poll::Pending;
        with(&self.0, |slot| {
            if slot.dropped {
                dropped = Poll::Ready(());
            } else {
                slot.connection = Some(cx.waker().clone());
            }
            None
        });
        dropped
    }

    /// Wait until the application took the part before and asks for the next one.
    pub(super) fn poll_wanted(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut wanted = Poll::Pending;
        with(&self.0, |slot| {
            if slot.reader.is_some() && slot.part.is_none() && !slot.dropped {
                wanted = Poll::Ready(());
            } else {
                slot.connection = Some(cx.waker().clone());
            }
            None
        });
        wanted
    }

    /// What the application does with the upload. Any change of it wakes the caller.
    pub(crate) fn poll_appetite(&self, cx: &mut Context<'_>) -> Appetite {
        let mut appetite = Appetite::Busy;
        with(&self.0, |slot| {
            if slot.dropped || slot.finished {
                appetite = Appetite::Done;
                return None;
            }
            if slot.reader.is_some() && slot.part.is_none() {
                appetite = Appetite::Hungry;
            }
            let is_same = |old: &Waker| old.will_wake(cx.waker());
            if !slot.connection.as_ref().is_some_and(is_same) {
                slot.connection = Some(cx.waker().clone());
            }
            None
        });
        appetite
    }

    /// Hand over a part, the end, or both.
    pub(crate) fn give(&self, part: Bytes, end: Option<End>) {
        with(&self.0, |slot| {
            if !slot.dropped && !part.is_empty() {
                slot.part = Some(part);
            }
            slot.end = end;
            let news = slot.part.is_some() || end.is_some();
            slot.reader.take_if(|_| news)
        });
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        with(&self.0, |slot| {
            slot.end.get_or_insert(End::Left);
            slot.reader.take()
        });
    }
}
