//! Bytes on their way to the visitor.

use std::cell::Cell;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::AsyncWrite;

use super::frame::{HEAD_BYTES, kind, write};

/// One TLS record.
pub(super) const RECORD: usize = 16 * 1024;
/// A batch with this many bytes is full.
pub(super) const BATCH: usize = 4 * RECORD;
/// A window grows by a number of 32 bits. See RFC 9113, section 6.9.
const WINDOW_UPDATE_BYTES: usize = HEAD_BYTES + size_of::<u32>();
/// A visitor keeps up once the socket took this much without a wait. The system takes 128 KiB
/// before it sends anything, so less than that says nothing about the visitor.
const KEEPS_UP: usize = 4 * BATCH;

thread_local! {
    /// A core fills one batch at a time.
    static ROOM: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

#[derive(Debug, Default)]
pub(super) struct Output {
    /// Frames for the connection itself. They are at the front of the next batch.
    pub(super) control: Vec<u8>,
    /// What the socket did not take of the last batch.
    rest: Vec<u8>,
    written: usize,
    is_unflushed: bool,
    /// What the socket took since it last held something up.
    at_once: usize,
    /// By how much frames that did not leave yet open the window of the connection.
    untold: u32,
    /// The bytes up to the end of the last of those frames.
    before_told: usize,
}

impl Output {
    /// The socket holds up what was given to it.
    pub(super) fn is_blocked(&self) -> bool {
        !self.rest.is_empty() || self.is_unflushed
    }

    /// How many bytes make a batch full.
    ///
    /// What the socket has no room for stays in memory until the visitor takes it. So one
    /// record has to be enough for a visitor who is behind, or who did not show yet that it
    /// keeps up. The others get more with each system call.
    pub(super) fn most(&self) -> usize {
        if self.at_once < KEEPS_UP {
            RECORD
        } else {
            BATCH
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.control.is_empty() && !self.is_blocked()
    }

    pub(super) fn memory(&self) -> usize {
        self.control.capacity() + self.rest.capacity()
    }

    /// Frames wait, and all of them open windows. They are few, and only a turn that read all
    /// it may asks. A count of them would cost every quiet connection its room.
    pub(super) fn has_only_windows(&self) -> bool {
        // The first frame of another kind ends this, so each one here starts at its head.
        let mut frames = self.control.chunks(WINDOW_UPDATE_BYTES);
        !self.control.is_empty()
            && !self.is_blocked()
            && frames.all(|frame| frame.get(3) == Some(&kind::WINDOW_UPDATE))
    }

    /// Tell the visitor that all uploads together may send more.
    pub(super) fn open_window(&mut self, by: u32) {
        write::window_update(&mut self.control, 0, by);
        self.untold += by;
        self.before_told = self.rest.len() - self.written + self.control.len();
    }

    /// What the visitor may send and does not know yet. It counts until the last of
    /// several frames has left. One that comes up while a batch is filled counts as a part
    /// of that batch, although it leaves with the next one. Neither matters beside the
    /// time that a slow upload has.
    pub(super) fn untold(&self) -> u32 {
        self.untold
    }

    /// The socket took so many bytes.
    pub(super) fn left(&mut self, bytes: usize) {
        self.before_told = self.before_told.saturating_sub(bytes);
        if self.before_told == 0 {
            self.untold = 0;
        }
    }

    /// Send what the socket did not take before. Counts what it takes now in `taken`.
    pub(super) fn poll_rest<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
        taken: &mut usize,
    ) -> Poll<io::Result<()>> {
        if !self.rest.is_empty() {
            let before = self.written;
            let sent = poll_write(io, cx, &self.rest, &mut self.written);
            *taken += self.written - before;
            self.is_unflushed |= self.written > before;
            ready!(sent)?;
            self.rest = Vec::new();
            self.written = 0;
        }
        self.poll_flush(io, cx)
    }

    /// Start a batch after [`poll_rest`](Self::poll_rest) is done. The control frames
    /// go first.
    pub(super) fn batch(&mut self) -> Vec<u8> {
        let mut batch = ROOM.try_with(Cell::take).unwrap_or_default();
        batch.append(&mut self.control);
        batch
    }

    /// Send a batch, and give its memory back to the core.
    pub(super) fn poll_batch<S: AsyncWrite + Unpin>(
        &mut self,
        mut batch: Vec<u8>,
        io: &mut S,
        cx: &mut Context<'_>,
        taken: &mut usize,
    ) -> Poll<io::Result<()>> {
        let mut written = 0;
        // Zero again if this one has to wait.
        let before = std::mem::take(&mut self.at_once);
        let sent = poll_write(io, cx, &batch, &mut written);
        *taken += written;
        self.is_unflushed = written > 0;
        if sent.is_pending() {
            // The connection keeps what is left, and the core keeps its room.
            self.rest = batch[written..].to_vec();
        }
        batch.clear();
        // A very large head can have made it much larger.
        batch.shrink_to(2 * BATCH);
        let _ = ROOM.try_with(|room| room.set(batch));
        ready!(sent)?;
        ready!(self.poll_flush(io, cx))?;
        self.at_once = before.saturating_add(written);
        Poll::Ready(Ok(()))
    }

    /// TLS takes bytes that the socket below it has no room for. More of them would
    /// only wait there.
    fn poll_flush<S: AsyncWrite + Unpin>(
        &mut self,
        io: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if self.is_unflushed {
            ready!(Pin::new(io).poll_flush(cx))?;
            self.is_unflushed = false;
        }
        Poll::Ready(Ok(()))
    }
}

fn poll_write<S: AsyncWrite + Unpin>(
    io: &mut S,
    cx: &mut Context<'_>,
    bytes: &[u8],
    written: &mut usize,
) -> Poll<io::Result<()>> {
    while *written < bytes.len() {
        let taken = ready!(Pin::new(&mut *io).poll_write(cx, &bytes[*written..]))?;
        if taken == 0 {
            return Poll::Ready(Err(ErrorKind::WriteZero.into()));
        }
        *written += taken;
    }
    Poll::Ready(Ok(()))
}
