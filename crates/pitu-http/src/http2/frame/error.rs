//! What a visitor can do wrong, and the code that it gets for it.

use std::fmt;

/// The error codes of RFC 9113, section 7.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs, reason = "the names are those of the standard")]
pub enum Code {
    NoError = 0x0,
    ProtocolError = 0x1,
    InternalError = 0x2,
    FlowControlError = 0x3,
    SettingsTimeout = 0x4,
    StreamClosed = 0x5,
    FrameSizeError = 0x6,
    RefusedStream = 0x7,
    Cancel = 0x8,
    CompressionError = 0x9,
    ConnectError = 0xa,
    EnhanceYourCalm = 0xb,
    InadequateSecurity = 0xc,
    Http11Required = 0xd,
}

/// A frame that breaks a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The connection has to end with `GOAWAY`.
    Connection(Rule),
    /// Only this stream has to end, with `RST_STREAM`. The next call of
    /// [`Reader::next`](super::Reader::next) goes on after the frame.
    Stream(u32, Rule),
}

impl Error {
    /// The code for `GOAWAY` or `RST_STREAM`.
    pub fn code(self) -> Code {
        let (Self::Connection(rule) | Self::Stream(_, rule)) = self;
        rule.code()
    }
}

/// The rules for frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rule {
    /// The connection does not start with the preface and `SETTINGS`.
    Preface,
    /// The frame is larger than [`MOST_PAYLOAD`](super::MOST_PAYLOAD).
    TooLarge,
    /// The frame does not have the size of its type.
    Size,
    /// The frame belongs to a stream but names none.
    NeedsStream,
    /// The frame belongs to the connection but names a stream.
    NeedsConnection,
    /// The padding is as long as the frame, or longer.
    Padding,
    /// Something else came before the end of a header block.
    OpenBlock,
    /// `CONTINUATION` without an open header block.
    NoOpenBlock,
    /// The header block has more bytes than allowed.
    LargeBlock,
    /// The header block has more frames than allowed.
    LongBlock,
    /// A client sent `PUSH_PROMISE`.
    Push,
    /// A client sent `PRIORITY_UPDATE` for an idle push stream.
    IdlePush,
    /// A setting is neither 0 nor 1.
    Switch,
    /// `SETTINGS_MAX_FRAME_SIZE` is out of its range.
    MaxFrameSize,
    /// `SETTINGS_INITIAL_WINDOW_SIZE` is over 2^31 - 1.
    InitialWindowSize,
    /// The frame has more settings than allowed.
    ManySettings,
    /// A window should grow by 0.
    NoIncrement,
}

impl Rule {
    /// The code that the standard asks for.
    pub fn code(self) -> Code {
        match self {
            Self::TooLarge | Self::Size => Code::FrameSizeError,
            Self::InitialWindowSize => Code::FlowControlError,
            // These are limits of our own.
            Self::LargeBlock | Self::LongBlock | Self::ManySettings => Code::EnhanceYourCalm,
            Self::Preface
            | Self::NeedsStream
            | Self::NeedsConnection
            | Self::Padding
            | Self::OpenBlock
            | Self::NoOpenBlock
            | Self::Push
            | Self::IdlePush
            | Self::Switch
            | Self::MaxFrameSize
            | Self::NoIncrement => Code::ProtocolError,
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Preface => "the connection does not start as HTTP/2 does",
            Self::TooLarge => "a frame is too large",
            Self::Size => "a frame does not have the size of its type",
            Self::NeedsStream => "a frame names no stream",
            Self::NeedsConnection => "a frame for the connection names a stream",
            Self::Padding => "the padding is longer than the frame",
            Self::OpenBlock => "a header block was interrupted",
            Self::NoOpenBlock => "a header block goes on without a start",
            Self::LargeBlock => "a header block is too large",
            Self::LongBlock => "a header block has too many frames",
            Self::Push => "a client sent a push promise",
            Self::IdlePush => "a priority update names an idle push stream",
            Self::Switch => "a setting is neither 0 nor 1",
            Self::MaxFrameSize => "the setting for the frame size is out of range",
            Self::InitialWindowSize => "the setting for the window is out of range",
            Self::ManySettings => "a frame has too many settings",
            Self::NoIncrement => "a window should grow by nothing",
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(rule) => rule.fmt(f),
            Self::Stream(stream, rule) => write!(f, "stream {stream}: {rule}"),
        }
    }
}

impl std::error::Error for Error {}
