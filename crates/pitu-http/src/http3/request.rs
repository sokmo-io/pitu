//! Takes a request stream apart. See RFC 9114, section 4.1.

use bytes::Bytes;

use super::frame::{Gather, Kind, Start, take};
use super::{Code, Error};

/// The most packed bytes of trailers. Pitu checks and drops them.
pub const MOST_TRAILER_BYTES: usize = 8 * 1024;
/// The most bytes in frames that mean nothing, for one request. A visitor may use
/// them to hide the size of a request, and otherwise they are only work.
pub const MOST_IGNORED: u64 = 8 * 1024;

/// The next piece of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// The packed headers, all of them.
    Head(Bytes),
    /// Some bytes of the body, at least one.
    Data(Bytes),
    /// The packed trailers, all of them. Nothing but ignored frames may follow.
    Trailers(Bytes),
}

/// How far a request stream was read.
#[derive(Debug, Clone)]
pub struct Reader {
    /// The most packed bytes in the head.
    head_bytes: usize,
    stage: Stage,
    state: State,
    start: Start,
    ignored: u64,
}

/// What the message has so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Nothing,
    Head,
    Trailers,
}

#[derive(Debug, Clone)]
enum State {
    /// Between two frames, or inside the type and length of one.
    Between,
    Fields(Gather),
    Data(u64),
    Ignored(u64),
}

impl Reader {
    /// Read a request whose head has at most `head_bytes`, as they are packed.
    /// [`qpack`](super::qpack) limits what comes out of them.
    pub fn new(head_bytes: usize) -> Self {
        Self {
            head_bytes,
            stage: Stage::Nothing,
            state: State::Between,
            start: Start::default(),
            ignored: 0,
        }
    }

    /// The next piece of the request in `input`, which moves on behind it. `None`
    /// means that all of `input` was used.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the stream breaks. Nothing can be read after that.
    pub fn next(&mut self, input: &mut Bytes) -> Result<Option<Part>, Error> {
        loop {
            match &mut self.state {
                State::Data(0) | State::Ignored(0) => self.state = State::Between,
                State::Between => {
                    let Some((kind, length)) = self.start.read(input) else {
                        return Ok(None);
                    };
                    self.state = self.begin(kind, length)?;
                }
                State::Fields(fields) => {
                    let Some(packed) = fields.read(input) else {
                        return Ok(None);
                    };
                    self.state = State::Between;
                    if self.stage == Stage::Nothing {
                        self.stage = Stage::Head;
                        return Ok(Some(Part::Head(packed)));
                    }
                    self.stage = Stage::Trailers;
                    return Ok(Some(Part::Trailers(packed)));
                }
                State::Data(_) | State::Ignored(_) if input.is_empty() => return Ok(None),
                State::Data(left) => return Ok(Some(Part::Data(take(input, left)))),
                State::Ignored(left) => drop(take(input, left)),
            }
        }
    }

    fn begin(&mut self, kind: Kind, length: u64) -> Result<State, Error> {
        let fields = |most| match usize::try_from(length) {
            Ok(length) if length <= most => Ok(State::Fields(Gather::new(length))),
            _ => Err(Error::HeadersTooLarge),
        };
        match (kind, self.stage) {
            (Kind::Headers, Stage::Nothing) => fields(self.head_bytes),
            (Kind::Headers, Stage::Head) => fields(MOST_TRAILER_BYTES),
            (Kind::Data, Stage::Head) if length > 0 => Ok(State::Data(length)),
            (Kind::Data, Stage::Head) | (Kind::Unknown, _) => {
                // The start of a frame is work too, even when nothing follows.
                self.ignored = self.ignored.saturating_add(length).saturating_add(2);
                if self.ignored > MOST_IGNORED {
                    return Err(Code::ExcessiveLoad.into());
                }
                Ok(State::Ignored(length))
            }
            _ => Err(Code::FrameUnexpected.into()),
        }
    }

    /// The visitor ended the stream after the bytes that were read.
    ///
    /// # Errors
    ///
    /// Returns an error if the end is in the middle of a frame or there was no head.
    pub fn finish(&self) -> Result<(), Error> {
        let between = matches!(
            self.state,
            State::Between | State::Data(0) | State::Ignored(0)
        );
        if !between || !self.start.is_empty() {
            return Err(Code::FrameError.into());
        }
        if self.stage == Stage::Nothing {
            return Err(Error::Incomplete);
        }
        Ok(())
    }
}
