//! The control stream: settings first, then news about the whole connection. See
//! RFC 9114, sections 6.2.1 and 7.2.

use bytes::Bytes;

use super::frame::{self, Gather, Kind, Start, take};
use super::{Code, varint};

/// The most bytes of the settings. Browsers send less than 50.
pub const MOST_SETTINGS_BYTES: u64 = 256;
/// The most bytes that a visitor may send here without a request in between. Nothing on
/// this stream is an answer to something, so more is only work.
pub const MOST_CREDIT: u64 = 16 * 1024;
/// What each request earns back. A browser reports a change of priority in about ten
/// bytes for a request.
pub const EARNED: u64 = 1024;

const MAX_FIELD_SECTION_SIZE: u64 = 0x06;
/// Settings of HTTP/2 that must not be used. See section 11.2.2.
const OF_HTTP2: [u64; 5] = [0x00, 0x02, 0x03, 0x04, 0x05];
/// One of the numbers that mean nothing. The standard wants everybody to send one, so
/// that nobody forgets to ignore them.
const RESERVED: u64 = 0x21;

/// What one side can take. Everything else in the frame is ignored, because Pitu does
/// not use it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settings {
    /// The largest headers, counted as in
    /// [`Limits::bytes`](crate::fields::Limits::bytes). `None` is no limit.
    pub max_field_section_size: Option<u64>,
}

impl Settings {
    fn read(mut payload: &[u8]) -> Result<Self, Code> {
        let mut settings = Self::default();
        let mut seen = Vec::new();
        while !payload.is_empty() {
            let (setting, end) = varint::read(payload).ok_or(Code::FrameError)?;
            let (value, after) = varint::read(&payload[end..]).ok_or(Code::FrameError)?;
            payload = &payload[end + after..];
            if OF_HTTP2.contains(&setting) || seen.contains(&setting) {
                return Err(Code::SettingsError);
            }
            seen.push(setting);
            if setting == MAX_FIELD_SECTION_SIZE {
                settings.max_field_section_size = Some(value);
            }
        }
        Ok(settings)
    }

    /// Add a SETTINGS frame. It does not name a table of headers, which means that
    /// there is none.
    pub fn write(&self, out: &mut Vec<u8>) {
        let mut payload = Vec::new();
        if let Some(size) = self.max_field_section_size {
            varint::write(MAX_FIELD_SECTION_SIZE, &mut payload);
            varint::write(size, &mut payload);
        }
        varint::write(RESERVED, &mut payload);
        varint::write(0, &mut payload);
        frame::write_settings(&payload, out);
    }
}

/// How far the control stream of a visitor was read.
///
/// The stream has to stay open. Its end is a [`Code::ClosedCriticalStream`].
#[derive(Debug, Clone)]
pub struct Reader {
    start: Start,
    state: State,
    /// The settings were read.
    ready: bool,
    credit: u64,
    /// The last push that the visitor wants, if it said so.
    max_push: Option<u64>,
    /// The first push that the visitor does not take any more, if it said so.
    goaway: Option<u64>,
}

#[derive(Debug, Clone)]
enum State {
    Between,
    Payload(Kind, Gather),
    Ignored(u64),
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            start: Start::default(),
            state: State::Between,
            ready: false,
            credit: MOST_CREDIT,
            max_push: None,
            goaway: None,
        }
    }
}

impl Reader {
    /// Read on until the settings are complete or all of `input` was used. The settings
    /// come once.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the stream breaks. The connection has to close.
    pub fn read(&mut self, input: &mut Bytes) -> Result<Option<Settings>, Code> {
        loop {
            match &mut self.state {
                State::Between => {
                    let Some((kind, length)) = self.start.read(input) else {
                        return Ok(None);
                    };
                    self.state = self.begin(kind, length)?;
                }
                State::Payload(kind, payload) => {
                    let Some(payload) = payload.read(input) else {
                        return Ok(None);
                    };
                    let kind = *kind;
                    self.state = State::Between;
                    if kind == Kind::Settings {
                        self.ready = true;
                        return Settings::read(&payload).map(Some);
                    }
                    self.push(kind, &payload)?;
                }
                State::Ignored(0) => self.state = State::Between,
                State::Ignored(_) if input.is_empty() => return Ok(None),
                State::Ignored(left) => drop(take(input, left)),
            }
        }
    }

    /// A request ended, which allows the visitor to send a little more here.
    pub fn earn(&mut self) {
        self.credit = (self.credit + EARNED).min(MOST_CREDIT);
    }

    fn begin(&mut self, kind: Kind, length: u64) -> Result<State, Code> {
        if !self.ready {
            return match kind {
                Kind::Settings if length <= MOST_SETTINGS_BYTES => Ok(payload(kind, length)),
                Kind::Settings => Err(Code::ExcessiveLoad),
                _ => Err(Code::MissingSettings),
            };
        }
        let cost = length.saturating_add(2);
        self.credit = self.credit.checked_sub(cost).ok_or(Code::ExcessiveLoad)?;
        match kind {
            Kind::Goaway | Kind::MaxPushId | Kind::CancelPush => {
                if length > varint::LONGEST as u64 {
                    return Err(Code::FrameError);
                }
                Ok(payload(kind, length))
            }
            Kind::Unknown => Ok(State::Ignored(length)),
            _ => Err(Code::FrameUnexpected),
        }
    }

    /// Frames about pushes. Pitu never pushes, so it only checks them.
    fn push(&mut self, kind: Kind, payload: &[u8]) -> Result<(), Code> {
        let (number, _) = varint::read(payload)
            .filter(|&(_, length)| length == payload.len())
            .ok_or(Code::FrameError)?;
        let allowed = match kind {
            Kind::MaxPushId => {
                let last = self.max_push.replace(number);
                last.is_none_or(|last| number >= last)
            }
            Kind::Goaway => {
                let last = self.goaway.replace(number);
                last.is_none_or(|last| number <= last)
            }
            // There is no push that could be cancelled.
            _ => false,
        };
        allowed.then_some(()).ok_or(Code::IdError)
    }
}

fn payload(kind: Kind, length: u64) -> State {
    // Both limits on the length are far below the smallest `usize`.
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    State::Payload(kind, Gather::new(length))
}
