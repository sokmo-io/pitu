//! Flow control. See RFC 9113, sections 5.2 and 6.9.

use super::frame::{MOST_31_BITS, MOST_PAYLOAD};

/// A window grew above 2^31 - 1, or was used for more than it had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Exceeded;

/// What this side may still send. A change of the settings can take it below zero.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sending(i64);

impl Sending {
    pub(super) fn new(size: u32) -> Self {
        Self(size.into())
    }

    /// The other side sent `WINDOW_UPDATE`.
    pub(super) fn grow(&mut self, by: u32) -> Result<(), Exceeded> {
        self.change(by.into())
    }

    /// The other side changed the first size of every window.
    pub(super) fn resize(&mut self, before: u32, after: u32) -> Result<(), Exceeded> {
        self.change(i64::from(after) - i64::from(before))
    }

    fn change(&mut self, by: i64) -> Result<(), Exceeded> {
        let size = self.0 + by;
        if size > MOST_31_BITS.into() {
            return Err(Exceeded);
        }
        self.0 = size;
        Ok(())
    }

    pub(super) fn room(self) -> usize {
        usize::try_from(self.0).unwrap_or(0)
    }

    /// Use a part of [`room`](Self::room).
    pub(super) fn take(&mut self, bytes: u32) {
        self.0 -= i64::from(bytes);
    }
}

/// The least by which a window opens, one frame. A few bytes would only go back and forth,
/// and all others who wait would seem to be slow.
const LEAST: u32 = MOST_PAYLOAD;

/// What the other side may still send. It is also the most that waits here, because
/// the window only opens again when somebody took the bytes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Receiving {
    open: u32,
    /// Taken, and the other side does not know it yet.
    taken: u32,
}

impl Receiving {
    pub(super) fn new(size: u32) -> Self {
        Self {
            open: size,
            taken: 0,
        }
    }

    pub(super) fn is_open(self) -> bool {
        self.open > 0
    }

    /// Whether it would be open without the last `untold` bytes.
    pub(super) fn is_open_without(self, untold: u32) -> bool {
        self.open > untold
    }

    /// Bytes arrived.
    pub(super) fn arrived(&mut self, bytes: u32) -> Result<(), Exceeded> {
        self.open = self.open.checked_sub(bytes).ok_or(Exceeded)?;
        Ok(())
    }

    /// Somebody took bytes that had arrived. Returns by how much the window grows, when
    /// it is worth a frame: that is when half of what can be open is not, and at least
    /// [`LEAST`]. So a window has to be larger than that.
    ///
    /// Not when half of the whole size is not open. Some streams can keep more than
    /// that for a long time, and the others would wait for them. For the same reason
    /// this has to be asked after [`arrived`](Self::arrived) too, with 0 bytes.
    pub(super) fn took(&mut self, bytes: u32) -> Option<u32> {
        self.taken += bytes;
        if self.taken < self.open.max(LEAST) {
            return None;
        }
        self.open += self.taken;
        Some(std::mem::take(&mut self.taken))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_to_send_into() {
        let mut window = Sending::new(10);
        window.take(10);
        assert_eq!(window.room(), 0);
        assert_eq!(window.grow(3), Ok(()));
        assert_eq!(window.room(), 3);
        // RFC 9113, section 6.9.2: it can go below zero, and has to come back first.
        assert_eq!(window.resize(10, 0), Ok(()));
        assert_eq!(window.room(), 0);
        assert_eq!(window.grow(7), Ok(()));
        assert_eq!(window.room(), 0);
        assert_eq!(window.grow(1), Ok(()));
        assert_eq!(window.room(), 1);
    }

    #[test]
    fn a_window_that_is_too_large() {
        let most = MOST_31_BITS;
        for (size, grow, expected) in [
            (0, most, Ok(())),
            (1, most, Err(Exceeded)),
            (most, 1, Err(Exceeded)),
        ] {
            assert_eq!(Sending::new(size).grow(grow), expected);
        }
        let mut window = Sending::new(1);
        window.grow(1).unwrap();
        assert_eq!(window.resize(1, most), Err(Exceeded));
        // The widest way down and back.
        let mut window = Sending::new(most);
        window.take(most);
        window.resize(most, 0).unwrap();
        window.resize(0, most).unwrap();
        assert_eq!((window.room(), window.grow(most)), (0, Ok(())));
    }

    #[test]
    fn a_window_to_receive_into() {
        let mut window = Receiving::new(100_000);
        assert_eq!(window.took(0), None);
        window.arrived(60_000).unwrap();
        assert_eq!(window.took(39_999), None);
        assert_eq!(window.took(20_001), Some(60_000));
        window.arrived(100_000).unwrap();
        assert!(!window.is_open());
        assert_eq!(window.arrived(1), Err(Exceeded));
        assert_eq!(window.took(0), None);
        // Others keep the rest of it. What is left is too little at first.
        assert_eq!(window.took(LEAST - 1), None);
        assert!(!window.is_open());
        assert_eq!(window.took(1), Some(LEAST));
        assert!(window.is_open());
    }

    /// However the bytes come and go, the window never offers more than its size. The
    /// sender has to wait only when all of it is waiting here, but for less than a frame.
    #[test]
    fn a_window_never_gets_stuck() {
        const SIZE: u32 = 65_535;
        let mut opened_again = 0;
        for step in (1..40).map(|step| step * 1_000) {
            let (mut window, mut waiting) = (Receiving::new(SIZE), 0);
            for round in 0..400 {
                let bytes = (round * 7 % step + 1).min(window.open);
                window.arrived(bytes).unwrap();
                waiting += bytes;
                let taken = (round * 5 % step).min(waiting);
                waiting -= taken;
                let was_shut = !window.is_open();
                let _ = window.took(taken);
                opened_again += u32::from(was_shut && window.is_open());
                assert_eq!(window.open + window.taken + waiting, SIZE);
                assert!(window.is_open() || waiting > SIZE - LEAST);
            }
        }
        assert!(opened_again > 0);
    }
}
