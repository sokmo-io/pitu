//! Numbers that start inside a byte. See RFC 7541, section 5.1.

use super::Error;

/// The largest number. HTTP/3 needs it, and HTTP/2 has nothing near it.
pub const MOST: u64 = (1 << 62) - 1;

/// The most bytes after the first one. A number can be written with zeros at its
/// end, so without a limit it could go on for ever.
const MOST_MORE: u32 = 9;

/// Read a number from the lowest `prefix` bits of the first byte and the bytes after
/// it. After an error the input is as before.
///
/// # Errors
///
/// [`Error::Cut`] when the input ends first and [`Error::Integer`] for a number over
/// [`MOST`].
///
/// # Panics
///
/// When `prefix` is not between 1 and 8.
pub fn read(input: &mut &[u8], prefix: u32) -> Result<u64, Error> {
    let most = most_in(prefix);
    let (&first, mut rest) = input.split_first().ok_or(Error::Cut)?;
    let mut number = u64::from(first & most);
    if first & most == most {
        let mut shift = 0;
        loop {
            if shift == MOST_MORE * 7 {
                return Err(Error::Integer);
            }
            let (&byte, after) = rest.split_first().ok_or(Error::Cut)?;
            rest = after;
            number += u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                break;
            }
        }
    }
    if number > MOST {
        return Err(Error::Integer);
    }
    *input = rest;
    Ok(number)
}

/// Write a number into the lowest `prefix` bits of a byte and the bytes after it. The
/// other bits of the first byte come from `first`.
///
/// # Panics
///
/// When `prefix` is not between 1 and 8.
#[allow(
    clippy::cast_possible_truncation,
    reason = "each byte gets what fits into it"
)]
pub fn write(output: &mut Vec<u8>, first: u8, prefix: u32, number: u64) {
    let most = most_in(prefix);
    if number < u64::from(most) {
        return output.push(first | number as u8);
    }
    output.push(first | most);
    let mut left = number - u64::from(most);
    while left >= 0x80 {
        output.push(left as u8 | 0x80);
        left >>= 7;
    }
    output.push(left as u8);
}

fn most_in(prefix: u32) -> u8 {
    assert!((1..=8).contains(&prefix), "a prefix of {prefix} bits");
    u8::MAX >> (8 - prefix)
}
