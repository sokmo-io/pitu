//! The open streams of a connection: what may arrive on them, and both windows. See
//! RFC 9113, sections 5.1 and 6.9.
//!
//! This decides and has no input, output or clock. `W` is the work for a stream, which
//! nothing here looks at.

use std::ops::{Index, IndexMut};

use super::error::{Fault, Rule};
use super::frame::Data;
use super::priority::Priority;
use super::time::{Pace, Quiet};
use super::window::{Exceeded, Receiving, Sending};
use crate::Refusal;
use crate::patience::Patience;

/// The most open streams.
pub(super) const MOST_OPEN: usize = 100;
/// After so many turns in a row with the list almost empty, it gives room back.
const QUIET_TURNS: u8 = 32;
/// The window for the body of one request.
pub(super) const UPLOAD: u32 = 64 * 1024;
/// The window for all of them together.
pub(super) const UPLOADS: u32 = 1024 * 1024;
/// What every window has before somebody changes it.
pub(super) const USUAL_WINDOW: u32 = 65_535;

/// An open stream. It is open until its answer left and its request arrived, or until
/// one side resets it.
#[derive(Debug)]
pub(super) struct Stream<W> {
    pub(super) id: u32,
    /// A number below [`MOST_OPEN`] that no other open stream has.
    pub(super) slot: usize,
    /// The request goes on.
    pub(super) is_arriving: bool,
    /// How much of the body is missing, if the request said its length.
    pub(super) missing: Option<u64>,
    /// The last `DATA` frame had bytes. An empty one behind it is a common way to write.
    pub(super) had_bytes: bool,
    pub(super) receiving: Receiving,
    pub(super) sending: Sending,
    pub(super) priority: Priority,
    /// The number of the last frame that it sent.
    pub(super) served: u64,
    pub(super) patience: Patience,
    pub(super) pace: Pace,
    pub(super) quiet: Quiet,
    pub(super) work: W,
}

/// What `HEADERS` stand for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Headers {
    /// A new request.
    Request,
    /// A new request above [`MOST_OPEN`].
    TooMany,
    /// The end of the request on the stream at this place.
    Trailers(usize),
    /// Something for a stream that is over, or that comes after the end of the
    /// connection. Only the header table still needs it.
    Late,
}

#[derive(Debug)]
pub(super) struct Streams<W> {
    /// In the order of their numbers, which is the order in which they came.
    open: Vec<Stream<W>>,
    quiet_turns: u8,
    /// One bit for each slot in use.
    slots: u128,
    /// The highest stream that the visitor used.
    highest: u32,
    /// The highest one that gets an answer, once the visitor was told.
    last: Option<u32>,
    /// The window that a new stream has for its answer.
    first_window: u32,
    pub(super) sending: Sending,
    pub(super) receiving: Receiving,
}

impl<W> Streams<W> {
    pub(super) fn new() -> Self {
        Self {
            open: Vec::new(),
            quiet_turns: 0,
            slots: 0,
            highest: 0,
            last: None,
            first_window: USUAL_WINDOW,
            sending: Sending::new(USUAL_WINDOW),
            receiving: Receiving::new(UPLOADS),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.open.len()
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &Stream<W>> {
        self.open.iter()
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Stream<W>> {
        self.open.iter_mut()
    }

    pub(super) fn find(&self, id: u32) -> Option<usize> {
        self.open.binary_search_by_key(&id, |stream| stream.id).ok()
    }

    /// Nobody opened this stream, and it is not over either.
    fn is_idle(&self, id: u32) -> bool {
        id % 2 == 0 || id > self.highest
    }

    /// The place of an open stream, or `None` for one that is over.
    pub(super) fn known(&self, id: u32) -> Result<Option<usize>, Fault> {
        if self.is_idle(id) {
            return Err(Rule::NotOpen.into());
        }
        Ok(self.find(id))
    }

    /// Decide what `HEADERS` are, at the end of their block.
    pub(super) fn headers(&mut self, id: u32, ends_stream: bool) -> Result<Headers, Fault> {
        if id % 2 == 0 {
            return Err(Rule::NotYours.into());
        }
        if id > self.highest {
            self.highest = id;
            return Ok(if self.last.is_some() {
                Headers::Late
            } else if self.open.len() >= MOST_OPEN {
                Headers::TooMany
            } else {
                Headers::Request
            });
        }
        // Without a memory of streams that are over, nobody can tell trailers that were
        // on their way from a stream that is used twice. Both have no effect.
        let Some(index) = self.find(id) else {
            return Ok(Headers::Late);
        };
        if !self.open[index].is_arriving {
            return Err(Fault::Stream(id, Rule::AfterEnd));
        }
        if !ends_stream {
            return Err(Fault::Stream(id, Rule::Trailers));
        }
        Ok(Headers::Trailers(index))
    }

    /// Open a stream after [`Headers::Request`].
    pub(super) fn open(
        &mut self,
        id: u32,
        missing: Option<u64>,
        is_arriving: bool,
        work: W,
    ) -> &mut Stream<W> {
        let slot = self.slots.trailing_ones();
        self.slots |= 1 << slot;
        if self.open.is_empty() {
            // Most connections have one request at a time, and a list begins with room for
            // four by itself.
            self.open.reserve_exact(1);
        }
        self.open.push(Stream {
            id,
            slot: slot as usize,
            is_arriving,
            missing,
            had_bytes: false,
            receiving: Receiving::new(UPLOAD),
            sending: Sending::new(self.first_window),
            priority: Priority::default(),
            served: 0,
            patience: Patience::default(),
            pace: Pace::default(),
            quiet: Quiet::default(),
            work,
        });
        let last = self.open.len() - 1;
        &mut self.open[last]
    }

    /// Forget a stream. Whatever still arrives for it has no effect.
    pub(super) fn close(&mut self, index: usize) -> Stream<W> {
        let stream = self.open.remove(index);
        self.slots &= !(1 << stream.slot);
        if self.open.is_empty() {
            // A quiet connection keeps no memory for streams.
            self.open = Vec::new();
        }
        stream
    }

    /// At the end of a turn. One event stream can stay open for hours after a busy page.
    pub(super) fn forget_unused(&mut self) {
        if self.open.len() > self.open.capacity() / 8 {
            self.quiet_turns = 0;
            return;
        }
        self.quiet_turns += 1;
        if self.quiet_turns == QUIET_TURNS {
            self.open.shrink_to(self.open.capacity() / 4);
            self.quiet_turns = 0;
        }
    }

    /// Count a part of a `DATA` frame. Returns the place of the stream that gets the
    /// text, or `None` if nobody does.
    ///
    /// Only the window of the connection was used after a fault or `None`, so the
    /// caller opens it again.
    pub(super) fn data(&mut self, data: &Data<'_>) -> Result<Option<usize>, Fault> {
        let exceeded = |_: Exceeded| Fault::from(Rule::Overrun);
        self.receiving.arrived(data.counted).map_err(exceeded)?;
        let Some(index) = self.known(data.stream)? else {
            return Ok(None);
        };
        let stream = &mut self.open[index];
        let broken = |rule| Fault::Stream(data.stream, rule);
        if !stream.is_arriving {
            return Err(broken(Rule::AfterEnd));
        }
        let arrived = stream.receiving.arrived(data.counted);
        arrived.map_err(|_| broken(Rule::Overrun))?;
        if let Some(missing) = &mut stream.missing {
            let left = missing.checked_sub(data.text.len() as u64);
            *missing = left.ok_or(broken(Rule::Request(Refusal::Length)))?;
        }
        if data.ends_stream {
            self.end(index)?;
        }
        Ok(Some(index))
    }

    /// The request on this stream is complete.
    pub(super) fn end(&mut self, index: usize) -> Result<(), Fault> {
        let stream = &mut self.open[index];
        if stream.missing.is_some_and(|missing| missing > 0) {
            return Err(Fault::Stream(stream.id, Rule::Request(Refusal::Length)));
        }
        stream.is_arriving = false;
        Ok(())
    }

    /// `WINDOW_UPDATE` for a stream, or for the connection when that is 0. Returns
    /// whether the stream is open.
    pub(super) fn grow(&mut self, id: u32, by: u32) -> Result<bool, Fault> {
        if id == 0 {
            let grown = self.sending.grow(by);
            return grown.map(|()| true).map_err(|_| Rule::Overflow.into());
        }
        let Some(index) = self.known(id)? else {
            return Ok(false);
        };
        let grown = self.open[index].sending.grow(by);
        grown.map_err(|_| Fault::Stream(id, Rule::Overflow))?;
        Ok(true)
    }

    /// `SETTINGS_INITIAL_WINDOW_SIZE`, which also changes the open streams.
    pub(super) fn resize(&mut self, size: u32) -> Result<(), Fault> {
        let before = std::mem::replace(&mut self.first_window, size);
        for stream in &mut self.open {
            let resized = stream.sending.resize(before, size);
            resized.map_err(|_| Fault::from(Rule::Overflow))?;
        }
        Ok(())
    }

    /// Take no more requests. Returns the highest one that gets an answer.
    pub(super) fn finish(&mut self) -> u32 {
        *self.last.get_or_insert(self.highest)
    }

    /// The bytes on the heap, without what the work has there.
    pub(super) fn memory(&self) -> usize {
        self.open.capacity() * size_of::<Stream<W>>()
    }
}

impl<W> Index<usize> for Streams<W> {
    type Output = Stream<W>;

    fn index(&self, index: usize) -> &Stream<W> {
        &self.open[index]
    }
}

impl<W> IndexMut<usize> for Streams<W> {
    fn index_mut(&mut self, index: usize) -> &mut Stream<W> {
        &mut self.open[index]
    }
}

#[cfg(test)]
mod tests {
    use super::super::error::Error;
    use super::*;

    fn data(stream: u32, length: usize, ends_stream: bool) -> Data<'static> {
        static TEXT: [u8; 70_000] = [0; 70_000];
        Data {
            stream,
            text: &TEXT[..length],
            frame_text: length,
            counted: u32::try_from(length).unwrap(),
            starts_frame: true,
            ends_frame: true,
            ends_stream,
        }
    }

    /// Streams 1 to 9 in each state: 1 is over, 3 was answered but still arrives, 5 is
    /// complete, 7 has 10 bytes left, and 9 was skipped.
    fn streams() -> Streams<()> {
        let mut streams = Streams::new();
        for (id, missing, is_arriving) in [
            (1, None, true),
            (3, None, true),
            (5, None, false),
            (7, Some(10), true),
        ] {
            assert_eq!(streams.headers(id, false).unwrap(), Headers::Request);
            streams.open(id, missing, is_arriving, ());
        }
        assert_eq!(streams.headers(11, true).unwrap(), Headers::Request);
        streams.open(11, None, false, ());
        streams.close(0);
        streams
    }

    /// What a table says: the rule and the stream that ends, or 0 for all.
    fn broken<T>(result: Result<T, Fault>) -> Result<T, (u32, Rule)> {
        result.map_err(|fault| match fault {
            Fault::Stream(stream, rule) => (stream, rule),
            Fault::Connection(Error::Refused(rule)) => (0, rule),
            Fault::Connection(error) => panic!("{error}"),
        })
    }

    #[test]
    fn headers_in_each_state() {
        use Headers::{Late, Request, Trailers};
        for (id, ends_stream, expected) in [
            (1, true, Ok(Late)),
            (1, false, Ok(Late)),
            (3, true, Ok(Trailers(0))),
            (3, false, Err((3, Rule::Trailers))),
            (5, true, Err((5, Rule::AfterEnd))),
            (5, false, Err((5, Rule::AfterEnd))),
            // Skipped, so it is over. See RFC 9113, section 5.1.1.
            (9, true, Ok(Late)),
            (13, true, Ok(Request)),
            (13, false, Ok(Request)),
            (2, true, Err((0, Rule::NotYours))),
            (14, true, Err((0, Rule::NotYours))),
        ] {
            let found = broken(streams().headers(id, ends_stream));
            assert_eq!(found, expected, "{id} {ends_stream}");
        }
    }

    #[test]
    fn data_in_each_state() {
        let length = Rule::Request(Refusal::Length);
        for (id, bytes, ends_stream, expected) in [
            (1, 5, false, Ok(None)),
            (3, 5, false, Ok(Some(0))),
            (3, 65_536, true, Ok(Some(0))),
            (3, 65_537, false, Err((3, Rule::Overrun))),
            (5, 0, true, Err((5, Rule::AfterEnd))),
            (7, 9, false, Ok(Some(2))),
            (7, 9, true, Err((7, length))),
            (7, 10, true, Ok(Some(2))),
            (7, 11, false, Err((7, length))),
            (9, 5, false, Ok(None)),
            (13, 5, false, Err((0, Rule::NotOpen))),
            (4, 5, false, Err((0, Rule::NotOpen))),
        ] {
            let found = broken(streams().data(&data(id, bytes, ends_stream)));
            assert_eq!(found, expected, "{id} {bytes} {ends_stream}");
        }
    }

    #[test]
    fn the_window_of_the_connection_covers_all_streams() {
        let mut streams = Streams::<()>::new();
        for number in 0..17 {
            let id = 2 * number + 1;
            streams.headers(id, false).unwrap();
            streams.open(id, None, true, ());
            let arrived = broken(streams.data(&data(id, 65_536, false)));
            let expected = if number < 16 {
                Ok(streams.find(id))
            } else {
                Err((0, Rule::Overrun))
            };
            assert_eq!(arrived, expected, "{number}");
        }
    }

    #[test]
    fn windows_of_the_visitor() {
        let most = (1 << 31) - 1;
        for (id, by, expected) in [
            (0, most - USUAL_WINDOW, Ok(true)),
            (0, most, Err((0, Rule::Overflow))),
            (1, most, Ok(false)),
            (3, most - USUAL_WINDOW, Ok(true)),
            (3, most, Err((3, Rule::Overflow))),
            (9, most, Ok(false)),
            (13, 1, Err((0, Rule::NotOpen))),
            (6, 1, Err((0, Rule::NotOpen))),
        ] {
            let found = broken(streams().grow(id, by));
            assert_eq!(found, expected, "{id} {by}");
        }

        let mut streams = streams();
        streams.resize(10).unwrap();
        assert!(streams.iter().all(|stream| stream.sending.room() == 10));
        streams.headers(13, true).unwrap();
        assert_eq!(streams.open(13, None, false, ()).sending.room(), 10);
        assert_eq!(streams.sending.room(), USUAL_WINDOW as usize);
        streams.grow(5, 1).unwrap();
        assert_eq!(broken(streams.resize(most)), Err((0, Rule::Overflow)));
    }

    #[test]
    fn one_request_at_a_time_needs_room_for_one() {
        let mut streams = Streams::new();
        for id in [1, 3, 5] {
            streams.headers(id, true).unwrap();
            streams.open(id, None, false, ());
            assert_eq!(streams.memory(), size_of::<Stream<()>>());
            streams.close(0);
            assert_eq!(streams.memory(), 0);
        }
    }

    #[test]
    fn a_list_gives_room_back_only_after_many_quiet_turns() {
        let mut streams = Streams::new();
        for id in 0..100 {
            streams.open(2 * id + 1, None, false, ());
        }
        let peak = streams.memory();
        for _ in 0..300 {
            streams.forget_unused();
        }
        assert_eq!(streams.memory(), peak, "it is in use");

        while streams.open.len() > 1 {
            streams.close(1);
        }
        // A busy turn in between starts the count again.
        for _ in 1..QUIET_TURNS {
            streams.forget_unused();
        }
        for id in 100..120 {
            streams.open(2 * id + 1, None, false, ());
        }
        streams.forget_unused();
        while streams.open.len() > 1 {
            streams.close(1);
        }
        for _ in 1..QUIET_TURNS {
            streams.forget_unused();
        }
        assert_eq!(streams.memory(), peak);
        streams.forget_unused();
        assert!(streams.memory() < peak);
        assert_eq!(streams[0].id, 1);

        for _ in 0..300 {
            streams.forget_unused();
        }
        streams.close(0);
        assert_eq!(streams.memory(), 0);
    }

    #[test]
    fn no_more_streams_than_allowed() {
        let mut streams = Streams::new();
        let mut id = 1;
        for number in 0..500 {
            let headers = streams.headers(id, true).unwrap();
            if number < MOST_OPEN {
                assert_eq!(headers, Headers::Request);
                streams.open(id, None, false, number);
            } else {
                assert_eq!(headers, Headers::TooMany);
                // One goes and one comes, and no two have the same slot.
                streams.close(number % MOST_OPEN);
                id += 2;
                assert_eq!(streams.headers(id, true).unwrap(), Headers::Request);
                streams.open(id, None, false, number);
            }
            let mut slots: Vec<_> = streams.iter().map(|stream| stream.slot).collect();
            slots.sort_unstable();
            slots.dedup();
            assert!(slots.len() == streams.len() && slots.last() < Some(&MOST_OPEN));
            id += 2;
        }
    }

    #[test]
    fn requests_after_the_last_one_have_no_effect() {
        let mut streams = streams();
        assert_eq!(streams.finish(), 11);
        assert_eq!(streams.headers(13, false).unwrap(), Headers::Late);
        assert_eq!(broken(streams.data(&data(13, 5, true))), Ok(None));
        assert_eq!(broken(streams.grow(13, 5)), Ok(false));
        // The ones before it go on.
        assert_eq!(streams.headers(3, true).unwrap(), Headers::Trailers(0));
        assert_eq!(streams.finish(), 11);
    }
}
