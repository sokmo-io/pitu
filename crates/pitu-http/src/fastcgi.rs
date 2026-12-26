//! A FastCGI client for PHP-FPM. [RFC 0009] has the reasons for its rules.
//!
//! - [`Params`] writes the names and values of a request.
//! - [`Records`] reads what PHP-FPM sends. It gets bytes and decides, without a socket.
//! - [`Exchange`] is one request on its way together with its answer. Each has a connection
//!   of its own, because a process of PHP-FPM that waits on one serves nobody else.
//!
//! Like the rest of this crate, nothing here has a clock.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md

mod exchange;
mod params;
mod records;
mod sending;

pub use exchange::Exchange;
pub use params::{Params, TooLong};
pub use records::{Piece, Records};

/// The only version there is.
const VERSION: u8 = 1;
/// The number of the request. A connection has only one.
const REQUEST: [u8; 2] = [0, 1];
/// Each record begins with so many bytes.
const HEADER: usize = 8;
/// The most bytes in one record. PHP counts the padding too, so there is none.
const MOST: usize = 65_535;

const BEGIN: u8 = 1;
const END: u8 = 3;
const PARAMS: u8 = 4;
const STDIN: u8 = 5;
const STDOUT: u8 = 6;
const STDERR: u8 = 7;

/// The start of a record with `length` bytes, which are at most [`MOST`].
const fn header(kind: u8, length: usize) -> [u8; HEADER] {
    let [.., high, low] = length.to_be_bytes();
    [VERSION, kind, REQUEST[0], REQUEST[1], high, low, 0, 0]
}
