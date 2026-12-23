//! The frames of HTTP/2. See RFC 9113, sections 4 and 6, RFC 8441 and RFC 9218.
//!
//! [`Reader`] turns the bytes of a visitor into frames and knows every rule that
//! needs no stream: sizes, padding, settings, and which frame may follow which.
//! [`mod@write`] has the frames that a server sends.

mod error;
mod head;
mod reader;
mod settings;
pub mod write;

pub use error::{Code, Error, Rule};
pub use head::{Head, flag, kind};
pub use reader::{Data, Frame, Reader, read_preface};
pub use settings::{Setting, Settings};

/// The bytes before each frame.
pub const HEAD_BYTES: usize = 9;

/// The most bytes in one frame from a visitor. It is what every connection starts
/// with, and Pitu never announces more.
pub const MOST_PAYLOAD: u32 = 16_384;

/// The largest window and the highest stream. The bit above them is reserved.
pub const MOST_31_BITS: u32 = (1 << 31) - 1;

/// What a client sends before its first frame. See RFC 9113, section 3.4.
pub const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
