//! Reads header blocks. See RFC 7541, sections 3 and 6.

use std::ops::Range;

use super::dynamic_table::DynamicTable;
use super::{Error, TABLE_BYTES, static_table};
use crate::fields::text::Text;
use crate::fields::{Count, Limits, huffman, integer, text};

/// The most changes of the table size before the first header of a block. The
/// smallest size and the last one are enough to tell.
const MOST_SIZE_UPDATES: usize = 2;
/// The work for names in one block, for each byte that a list of headers may have. A list
/// that is only too large stays far below.
const MOST_NAMES: usize = 8;

/// Unpacks the header blocks of one connection, in the order of their arrival.
#[derive(Debug, Default)]
pub struct Decoder {
    table: DynamicTable,
}

/// One header, as it came out of a block. Nobody has looked at its characters yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field<'a> {
    /// The name. It starts with a colon when it belongs to the request line.
    pub name: &'a [u8],
    /// The value.
    pub value: &'a [u8],
    /// No table on the way may keep it, because it is a secret.
    pub is_never_indexed: bool,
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

impl Decoder {
    /// Read a whole header block and give each header to `take`.
    ///
    /// Over a limit `take` gets nothing more, but the rest of the block is still read,
    /// because the next block builds on it. The work for that has a limit too.
    /// [`Count::over`] tells it afterwards, and what `take` got until then is
    /// of no use.
    ///
    /// `unpacked` is memory for one header at a time, so one for each thread is
    /// enough. It never has more than eight bytes for five of the block, and a name
    /// from the table.
    ///
    /// # Errors
    ///
    /// The connection has to end, see [`Error`].
    pub fn read(
        &mut self,
        block: &[u8],
        limits: &Limits,
        unpacked: &mut Vec<u8>,
        mut take: impl FnMut(Field<'_>),
    ) -> Result<Count, Error> {
        let mut rest = block;
        self.read_size_updates(&mut rest)?;
        let mut count = Count::default();
        let mut names = limits.bytes.saturating_mul(MOST_NAMES);
        while let Some(&first) = rest.first() {
            unpacked.clear();
            let mut take = |name: &[u8], value: &[u8], is_never_indexed| {
                count.add(name, value);
                if count.over(limits).is_none() {
                    take(Field {
                        name,
                        value,
                        is_never_indexed,
                    });
                }
            };
            match first {
                0x80.. => {
                    let (name, value) = self.entry(integer::read(&mut rest, 7)?)?;
                    take(name, value, false);
                }
                0x40..0x80 => {
                    let is_known = first != 0x40;
                    let name = self.read_name(&mut rest, 6, unpacked)?;
                    // The entry can push out the one that its name comes from.
                    let name = match name {
                        Place::There(name) => {
                            if is_known {
                                names = names.checked_sub(name.len()).ok_or(Error::Work)?;
                            }
                            unpacked.extend_from_slice(name);
                            0..name.len()
                        }
                        Place::Unpacked(range) => range,
                    };
                    let value = unpack(text::read(&mut rest, 7)?, unpacked)?;
                    let (name, value) = (&unpacked[name], value.get(unpacked));
                    take(name, value, false);
                    self.table.insert(name, value);
                }
                0x20..0x40 => return Err(Error::SizeUpdate),
                ..0x20 => {
                    let name = self.read_name(&mut rest, 4, unpacked)?;
                    let value = unpack(text::read(&mut rest, 7)?, unpacked)?;
                    take(name.get(unpacked), value.get(unpacked), first >= 0x10);
                }
            }
        }
        Ok(count)
    }

    /// The size of the table by the count of the standard.
    pub fn table_size(&self) -> usize {
        self.table.size()
    }

    /// The bytes that the table has on the heap.
    pub fn memory(&self) -> usize {
        self.table.memory()
    }

    fn read_size_updates(&mut self, rest: &mut &[u8]) -> Result<(), Error> {
        for _ in 0..MOST_SIZE_UPDATES {
            if !matches!(rest.first(), Some(0x20..0x40)) {
                break;
            }
            let size = usize::try_from(integer::read(rest, 5)?).ok();
            let size = size.filter(|&size| size <= TABLE_BYTES);
            self.table.set_limit(size.ok_or(Error::TableSize)?);
        }
        Ok(())
    }

    fn entry(&self, index: u64) -> Result<(&[u8], &[u8]), Error> {
        let index = usize::try_from(index).map_err(|_| Error::Index)?;
        let entry = match index.checked_sub(static_table::COUNT + 1) {
            None => static_table::get(index),
            Some(index) => self.table.get(index),
        };
        entry.ok_or(Error::Index)
    }

    /// The name of a header that is not in a table as a whole.
    fn read_name<'a, 'block: 'a>(
        &'a self,
        rest: &mut &'block [u8],
        prefix: u32,
        unpacked: &mut Vec<u8>,
    ) -> Result<Place<'a>, Error> {
        match integer::read(rest, prefix)? {
            0 => unpack(text::read(rest, 7)?, unpacked),
            index => Ok(Place::There(self.entry(index)?.0)),
        }
    }
}

fn unpack<'a>(text: Text<'a>, unpacked: &mut Vec<u8>) -> Result<Place<'a>, Error> {
    if !text.is_huffman {
        return Ok(Place::There(text.bytes));
    }
    let start = unpacked.len();
    huffman::read(text.bytes, unpacked)?;
    Ok(Place::Unpacked(start..unpacked.len()))
}
