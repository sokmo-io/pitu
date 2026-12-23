//! Names and values: a mark for Huffman, a length and the bytes. See RFC 7541,
//! section 5.2.

use super::{Error, huffman, integer};

/// A text as it was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text<'a> {
    /// The bytes, packed or not.
    pub bytes: &'a [u8],
    /// The bytes are packed with the Huffman code.
    pub is_huffman: bool,
}

/// Read a text whose length has `prefix` bits in the first byte. The mark for Huffman
/// is the bit above them. After an error the input is as before.
///
/// # Errors
///
/// [`Error::Cut`] when the input ends first and [`Error::Integer`] for a length that
/// is no number.
///
/// # Panics
///
/// When `prefix` is not between 1 and 7.
pub fn read<'a>(input: &mut &'a [u8], prefix: u32) -> Result<Text<'a>, Error> {
    let mark = mark(prefix);
    let is_huffman = input.first().is_some_and(|first| first & mark != 0);
    let mut rest = *input;
    let length = integer::read(&mut rest, prefix)?;
    let length = usize::try_from(length).map_err(|_| Error::Integer)?;
    let (bytes, rest) = rest.split_at_checked(length).ok_or(Error::Cut)?;
    *input = rest;
    Ok(Text { bytes, is_huffman })
}

/// Write a text, packed when that is shorter. The bits above the mark come from
/// `first`.
///
/// # Panics
///
/// When `prefix` is not between 1 and 7.
pub fn write(output: &mut Vec<u8>, first: u8, prefix: u32, text: &[u8]) {
    let mark = mark(prefix);
    let packed = huffman::length(text);
    if packed < text.len() {
        integer::write(output, first | mark, prefix, packed as u64);
        huffman::write(output, text);
    } else {
        integer::write(output, first, prefix, text.len() as u64);
        output.extend_from_slice(text);
    }
}

fn mark(prefix: u32) -> u8 {
    assert!((1..=7).contains(&prefix), "a prefix of {prefix} bits");
    1 << prefix
}
