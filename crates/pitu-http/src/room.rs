//! One buffer for each core, because a core works on one connection at a time.
//!
//! Connections that wait have no buffer of their own, however many there are.

use std::cell::Cell;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};

const SIZE: usize = 64 * 1024;

thread_local! {
    static ROOM: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Give the buffer of this core to `borrow`.
pub(crate) fn lend<T>(borrow: impl FnOnce(&mut [u8]) -> T) -> T {
    // Taken out and not borrowed, so that a borrower that ends up here again gets a
    // buffer of its own and not a panic.
    let mut room = ROOM.try_with(Cell::take).unwrap_or_default();
    if room.is_empty() {
        room = vec![0; SIZE];
    }
    let result = borrow(&mut room);
    let _ = ROOM.try_with(|slot| slot.set(room));
    result
}

/// Read up to `most` bytes from `io` and show them to `look`. An empty slice is
/// the end.
pub(crate) fn poll_read<S: AsyncRead + Unpin, T>(
    io: &mut S,
    cx: &mut Context<'_>,
    most: usize,
    look: impl FnOnce(&[u8]) -> T,
) -> Poll<io::Result<T>> {
    lend(|room| {
        // Room for nothing would look like the end.
        let mut buffer = ReadBuf::new(&mut room[..most.clamp(1, SIZE)]);
        let read = Pin::new(io).poll_read(cx, &mut buffer);
        read.map_ok(|()| look(buffer.filled()))
    })
}
