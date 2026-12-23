//! What is told to a visitor who breaks a rule.

use std::fmt;

/// Why a request or a whole connection cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The connection has to close with this code, because nothing after the mistake
    /// can be trusted.
    Connection(Code),
    /// The headers of one request are too large. The answer is 431, and other
    /// requests go on.
    HeadersTooLarge,
    /// The stream ended before a request was there. It ends with
    /// [`Code::RequestIncomplete`], and other requests go on.
    Incomplete,
}

impl From<Code> for Error {
    fn from(code: Code) -> Self {
        Self::Connection(code)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(code) => write!(f, "the connection cannot go on: {code}"),
            Self::HeadersTooLarge => f.write_str("the headers are too large"),
            Self::Incomplete => f.write_str("the stream ended before the request did"),
        }
    }
}

impl std::error::Error for Error {}

macro_rules! codes {
    ($($(#[$doc:meta])+ $name:ident = $value:literal, $standard:literal;)+) => {
        /// The error codes of RFC 9114, section 8.1, and RFC 9204, section 6.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Code { $($(#[$doc])+ $name,)+ }

        impl Code {
            /// Every code.
            pub const ALL: &[Self] = &[$(Self::$name,)+];

            /// The number that goes to the visitor.
            pub const fn value(self) -> u64 {
                match self { $(Self::$name => $value,)+ }
            }

            /// The name in the standard.
            pub const fn name(self) -> &'static str {
                match self { $(Self::$name => $standard,)+ }
            }
        }
    };
}

codes! {
    /// Nothing is wrong. The connection or the stream just ends.
    NoError = 0x100, "H3_NO_ERROR";
    /// A rule is broken, and no other code says it better.
    GeneralProtocolError = 0x101, "H3_GENERAL_PROTOCOL_ERROR";
    /// The mistake is on this side.
    InternalError = 0x102, "H3_INTERNAL_ERROR";
    /// A stream that may not exist, or exists already.
    StreamCreationError = 0x103, "H3_STREAM_CREATION_ERROR";
    /// A stream ended that has to stay open.
    ClosedCriticalStream = 0x104, "H3_CLOSED_CRITICAL_STREAM";
    /// A frame that is not allowed here or now.
    FrameUnexpected = 0x105, "H3_FRAME_UNEXPECTED";
    /// A frame whose length does not fit its content.
    FrameError = 0x106, "H3_FRAME_ERROR";
    /// Work without a purpose.
    ExcessiveLoad = 0x107, "H3_EXCESSIVE_LOAD";
    /// A number of a stream or a push that is out of its range.
    IdError = 0x108, "H3_ID_ERROR";
    /// The settings contradict each other or the standard.
    SettingsError = 0x109, "H3_SETTINGS_ERROR";
    /// The control stream does not start with the settings.
    MissingSettings = 0x10a, "H3_MISSING_SETTINGS";
    /// Nobody looked at the request, so it can be sent again.
    RequestRejected = 0x10b, "H3_REQUEST_REJECTED";
    /// The answer is not wanted any more, or cannot be finished.
    RequestCancelled = 0x10c, "H3_REQUEST_CANCELLED";
    /// The stream ended before the request did.
    RequestIncomplete = 0x10d, "H3_REQUEST_INCOMPLETE";
    /// The request breaks the rules for a message.
    MessageError = 0x10e, "H3_MESSAGE_ERROR";
    /// The other side of a tunnel broke.
    ConnectError = 0x10f, "H3_CONNECT_ERROR";
    /// The request needs HTTP/1.1.
    VersionFallback = 0x110, "H3_VERSION_FALLBACK";
    /// Packed headers that cannot be read.
    DecompressionFailed = 0x200, "QPACK_DECOMPRESSION_FAILED";
    /// A mistake in the stream that fills our table.
    EncoderStreamError = 0x201, "QPACK_ENCODER_STREAM_ERROR";
    /// A mistake in the stream that reports about the visitor's table.
    DecoderStreamError = 0x202, "QPACK_DECODER_STREAM_ERROR";
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
