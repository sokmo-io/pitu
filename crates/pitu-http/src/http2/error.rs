//! Why a connection or one of its streams ended before its time.

use std::{fmt, io};

use super::frame::{self, Code};
use super::hpack;
use crate::Refusal;

/// Why a connection ended before its time.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The visitor broke a rule. It got `GOAWAY` with the code for that.
    Refused(Rule),
    /// The visitor used up a limit. It got `GOAWAY` with `ENHANCE_YOUR_CALM`.
    Limit(Limit),
    /// The visitor left in the middle of a request or its answer.
    Left,
    /// The connection failed.
    Io(io::Error),
}

/// What a visitor can use up. [RFC 0005] has the numbers.
///
/// [RFC 0005]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0005-http2-for-visitors.md#limits
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Limit {
    /// Requests that end before their answer, whoever ends them.
    Resets,
    /// Frames that do nothing.
    Frames,
    /// The time for a head, or for any other frame but `DATA`.
    Head,
    /// The time in which the visitor takes nothing of what is there.
    Patience,
    /// The work for the headers of one request.
    Headers,
}

/// The rules of HTTP/2 that a visitor can break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rule {
    /// A rule for frames.
    Frame(frame::Rule),
    /// A header block cannot be read.
    Headers(hpack::Error),
    /// A frame for a stream that nobody opened.
    NotOpen,
    /// A request on a stream with an even number, which belongs to the server.
    NotYours,
    /// `DATA` or `HEADERS` after the end of a request.
    AfterEnd,
    /// Trailers that are not the end of the request.
    Trailers,
    /// More bytes than a window had.
    Overrun,
    /// A window above 2^31 - 1.
    Overflow,
    /// The request itself.
    Request(Refusal),
}

impl Rule {
    /// The code that the standard asks for.
    pub fn code(self) -> Code {
        match self {
            Self::Frame(rule) => rule.code(),
            Self::Headers(_) => Code::CompressionError,
            Self::AfterEnd => Code::StreamClosed,
            Self::Overrun | Self::Overflow => Code::FlowControlError,
            Self::NotOpen | Self::NotYours | Self::Trailers | Self::Request(_) => {
                Code::ProtocolError
            }
        }
    }
}

impl Error {
    /// The code for `GOAWAY`.
    pub(super) fn code(&self) -> Code {
        match self {
            Self::Refused(rule) => rule.code(),
            Self::Limit(_) => Code::EnhanceYourCalm,
            Self::Left | Self::Io(_) => Code::NoError,
        }
    }
}

/// What a frame did wrong.
#[derive(Debug)]
pub(super) enum Fault {
    /// The connection has to end.
    Connection(Error),
    /// Only this stream has to end.
    Stream(u32, Rule),
}

impl From<Rule> for Fault {
    fn from(rule: Rule) -> Self {
        Self::Connection(Error::Refused(rule))
    }
}

impl From<frame::Error> for Fault {
    fn from(error: frame::Error) -> Self {
        match error {
            frame::Error::Connection(rule) => Rule::Frame(rule).into(),
            frame::Error::Stream(stream, rule) => Self::Stream(stream, Rule::Frame(rule)),
        }
    }
}

impl From<Limit> for Fault {
    fn from(limit: Limit) -> Self {
        Self::Connection(Error::Limit(limit))
    }
}

impl From<hpack::Error> for Fault {
    fn from(error: hpack::Error) -> Self {
        match error {
            hpack::Error::Work => Limit::Headers.into(),
            error => Rule::Headers(error).into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(rule) => write!(f, "the connection was refused: {rule}"),
            Self::Limit(limit) => write!(f, "the visitor is over a limit: {limit}"),
            Self::Left => f.write_str("the visitor left"),
            Self::Io(_) => f.write_str("the connection to the visitor failed"),
        }
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Resets => "too many requests ended early",
            Self::Frames => "too many frames did nothing",
            Self::Head => "a head took too long",
            Self::Patience => "nothing was taken for too long",
            Self::Headers => "the headers of a request are too much work",
        })
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Frame(rule) => return rule.fmt(f),
            Self::Headers(error) => return error.fmt(f),
            Self::Request(refusal) => return refusal.fmt(f),
            Self::NotOpen => "a frame names a stream that nobody opened",
            Self::NotYours => "a request has an even stream",
            Self::AfterEnd => "a request goes on after its end",
            Self::Trailers => "trailers are not the end of a request",
            Self::Overrun => "a window was used for more than it had",
            Self::Overflow => "a window is too large",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(rule) => Some(rule),
            Self::Io(error) => Some(error),
            Self::Limit(_) | Self::Left => None,
        }
    }
}

impl std::error::Error for Rule {}
