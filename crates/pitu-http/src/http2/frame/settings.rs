//! What each side tells about itself. See RFC 9113, section 6.5.2.

use super::{MOST_31_BITS, Rule};

/// The bytes of one setting.
pub const SETTING_BYTES: usize = 6;

/// One setting with a value that is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// The most bytes for the table of the encoder that sends to this side.
    HeaderTableSize(u32),
    /// Whether a server may push. It never does here.
    EnablePush(bool),
    /// How many streams the other side may have open.
    MaxConcurrentStreams(u32),
    /// The window of each stream at its start. A change moves the open ones too.
    InitialWindowSize(u32),
    /// The largest frame that this side reads.
    MaxFrameSize(u32),
    /// The largest head that this side reads, by the count of
    /// [`Limits`](crate::fields::Limits).
    MaxHeaderListSize(u32),
    /// `CONNECT` can open a WebSocket. See RFC 8441, section 3.
    EnableConnectProtocol(bool),
    /// The priorities of RFC 7540 have no effect. See RFC 9218, section 2.1.
    NoRfc7540Priorities(bool),
    /// Something that nobody here knows, which has no effect.
    Unknown(u16, u32),
}

impl Setting {
    fn read(bytes: [u8; SETTING_BYTES]) -> Result<Self, Rule> {
        let [a, b, value @ ..] = bytes;
        let (id, value) = (u16::from_be_bytes([a, b]), u32::from_be_bytes(value));
        let switch = || match value {
            0 | 1 => Ok(value == 1),
            _ => Err(Rule::Switch),
        };
        Ok(match id {
            0x1 => Self::HeaderTableSize(value),
            0x2 => Self::EnablePush(switch()?),
            0x3 => Self::MaxConcurrentStreams(value),
            0x4 if value > MOST_31_BITS => return Err(Rule::InitialWindowSize),
            0x4 => Self::InitialWindowSize(value),
            0x5 if !(1 << 14..1 << 24).contains(&value) => return Err(Rule::MaxFrameSize),
            0x5 => Self::MaxFrameSize(value),
            0x6 => Self::MaxHeaderListSize(value),
            0x8 => Self::EnableConnectProtocol(switch()?),
            0x9 => Self::NoRfc7540Priorities(switch()?),
            _ => Self::Unknown(id, value),
        })
    }

    /// The bytes of a setting.
    pub fn to_bytes(self) -> [u8; SETTING_BYTES] {
        let (id, value) = match self {
            Self::HeaderTableSize(value) => (0x1, value),
            Self::EnablePush(value) => (0x2, value.into()),
            Self::MaxConcurrentStreams(value) => (0x3, value),
            Self::InitialWindowSize(value) => (0x4, value),
            Self::MaxFrameSize(value) => (0x5, value),
            Self::MaxHeaderListSize(value) => (0x6, value),
            Self::EnableConnectProtocol(value) => (0x8, value.into()),
            Self::NoRfc7540Priorities(value) => (0x9, value.into()),
            Self::Unknown(id, value) => (id, value),
        };
        let mut bytes = [0; SETTING_BYTES];
        bytes[..2].copy_from_slice(&u16::to_be_bytes(id));
        bytes[2..].copy_from_slice(&u32::to_be_bytes(value));
        bytes
    }
}

/// The settings of one frame. All of them have been checked. They take effect in
/// their order, so the last one of a kind stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings<'a>(&'a [u8]);

impl<'a> Settings<'a> {
    pub(super) fn check(payload: &'a [u8]) -> Result<Self, Rule> {
        let settings = Self(payload);
        settings.read().try_for_each(|setting| setting.map(drop))?;
        Ok(settings)
    }

    /// Each setting in its order.
    pub fn iter(self) -> impl Iterator<Item = Setting> + 'a {
        self.read().filter_map(Result::ok)
    }

    fn read(self) -> impl Iterator<Item = Result<Setting, Rule>> + 'a {
        let settings = self.0.chunks_exact(SETTING_BYTES);
        settings
            .filter_map(|bytes| bytes.try_into().ok())
            .map(Setting::read)
    }
}
