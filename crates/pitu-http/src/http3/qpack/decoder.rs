//! Reads field sections. See RFC 9204, section 4.5.

use std::ops::Range;

use super::static_table;
use crate::fields::text::Text;
use crate::fields::{Count, Limits, huffman, integer, text};
use crate::http3::{Code, Error};

/// One header, as it came out of a section. Nobody has looked at its characters yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field<'a> {
    /// The name. It starts with a colon when it belongs to the request line.
    pub name: &'a [u8],
    /// The value.
    pub value: &'a [u8],
    /// No table on the way may keep it, because it is a secret.
    pub is_never_indexed: bool,
}

/// Read a whole field section and give each header to `take`.
///
/// `unpacked` is memory for one header at a time, so one for each thread is enough. It
/// never has more than eight bytes for five of the section.
///
/// # Errors
///
/// [`Error::HeadersTooLarge`] at the first header over a limit. Everything that cannot
/// be read, and every use of a table that does not exist, is a
/// [`Code::DecompressionFailed`]. What `take` got until then is of no use.
pub fn read(
    section: &[u8],
    limits: &Limits,
    unpacked: &mut Vec<u8>,
    mut take: impl FnMut(Field<'_>),
) -> Result<(), Error> {
    let mut rest = section;
    read_prefix(&mut rest)?;
    let mut count = Count::default();
    while let Some(&first) = rest.first() {
        unpacked.clear();
        let (name, value, is_never_indexed) = match first {
            // An entry of the static table.
            0xc0.. => {
                let (name, value) = entry(number(&mut rest, 6)?)?;
                (Place::There(name), Place::There(value), false)
            }
            // A name of the static table. The mark for a secret is the bit before it.
            0x50..0x60 | 0x70..0x80 => {
                let (name, _) = entry(number(&mut rest, 4)?)?;
                let value = unpack(&mut rest, 7, unpacked)?;
                (Place::There(name), value, first & 0x20 != 0)
            }
            0x20..0x40 => {
                let name = unpack(&mut rest, 3, unpacked)?;
                let value = unpack(&mut rest, 7, unpacked)?;
                (name, value, first & 0x10 != 0)
            }
            // The rest is about the dynamic table.
            _ => return Err(Code::DecompressionFailed.into()),
        };
        let (name, value) = (name.get(unpacked), value.get(unpacked));
        count.add(name, value);
        if count.over(limits).is_some() {
            return Err(Error::HeadersTooLarge);
        }
        take(Field {
            name,
            value,
            is_never_indexed,
        });
    }
    Ok(())
}

/// Two numbers that say which entries of the dynamic table the section needs. There
/// must be none, and then the second number has no meaning. Its sign must not make
/// it negative.
fn read_prefix(rest: &mut &[u8]) -> Result<(), Code> {
    let required = number(rest, 8)?;
    let is_negative = rest.first().is_some_and(|first| first & 0x80 != 0);
    number(rest, 7)?;
    if required != 0 || is_negative {
        return Err(Code::DecompressionFailed);
    }
    Ok(())
}

fn number(rest: &mut &[u8], prefix: u32) -> Result<u64, Code> {
    integer::read(rest, prefix).map_err(|_| Code::DecompressionFailed)
}

fn entry(index: u64) -> Result<(&'static [u8], &'static [u8]), Code> {
    static_table::get(index).ok_or(Code::DecompressionFailed)
}

/// Where a name or a value is.
enum Place<'a> {
    There(&'a [u8]),
    Unpacked(Range<usize>),
}

impl<'a> Place<'a> {
    fn get(self, unpacked: &'a [u8]) -> &'a [u8] {
        match self {
            Self::There(text) => text,
            Self::Unpacked(range) => &unpacked[range],
        }
    }
}

fn unpack<'a>(rest: &mut &'a [u8], prefix: u32, unpacked: &mut Vec<u8>) -> Result<Place<'a>, Code> {
    let Text { bytes, is_huffman } =
        text::read(rest, prefix).map_err(|_| Code::DecompressionFailed)?;
    if !is_huffman {
        return Ok(Place::There(bytes));
    }
    let start = unpacked.len();
    huffman::read(bytes, unpacked).map_err(|_| Code::DecompressionFailed)?;
    Ok(Place::Unpacked(start..unpacked.len()))
}
