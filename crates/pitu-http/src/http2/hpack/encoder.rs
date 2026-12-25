//! Writes header blocks. See RFC 7541, section 6.

use http::StatusCode;

use super::dynamic_table::DynamicTable;
use super::{TABLE_BYTES, static_table};
use crate::fields::{OVERHEAD, integer, text};

/// A larger header would push out too many others.
const MOST_INDEXED: usize = TABLE_BYTES / 4;

/// Packs the headers of one connection.
#[derive(Debug, Default)]
pub struct Encoder {
    table: DynamicTable,
    /// The smallest size since the last block, when the size has changed.
    smallest: Option<usize>,
}

/// Whether the other side should remember a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indexing {
    /// Keep it for the next answers.
    Add,
    /// It would not come again.
    Without,
    /// It is a secret, and nobody on the way may keep it either.
    Never,
}

impl Indexing {
    /// What fits a header of an answer.
    pub fn of(name: &[u8], value: &[u8], is_sensitive: bool) -> Self {
        if is_sensitive || name == b"set-cookie" {
            return Self::Never;
        }
        // These differ from file to file or from answer to answer.
        let changes: &[&[u8]] = &[
            b"age",
            b"content-length",
            b"content-range",
            // One each second would fill the table within a minute.
            b"date",
            b"etag",
            b"expires",
            b"last-modified",
            b"location",
        ];
        if changes.contains(&name) || name.len() + value.len() + OVERHEAD > MOST_INDEXED {
            return Self::Without;
        }
        Self::Add
    }
}

impl Encoder {
    /// The other side set `SETTINGS_HEADER_TABLE_SIZE`. The next block tells it which
    /// size is used.
    pub fn set_limit(&mut self, limit: u32) {
        let limit = usize::try_from(limit)
            .unwrap_or(usize::MAX)
            .min(TABLE_BYTES);
        if limit == self.table.limit() {
            return;
        }
        let smallest = self.smallest.unwrap_or(limit).min(limit);
        self.smallest = Some(smallest);
        self.table.set_limit(limit);
    }

    /// Start a block at the end of `output`. The other side has to get everything
    /// that is written, in this order.
    pub fn block<'a>(&'a mut self, output: &'a mut Vec<u8>) -> Block<'a> {
        if let Some(smallest) = self.smallest.take() {
            if smallest < self.table.limit() {
                integer::write(output, 0x20, 5, smallest as u64);
            }
            integer::write(output, 0x20, 5, self.table.limit() as u64);
        }
        Block {
            table: &mut self.table,
            output,
        }
    }

    /// The size of the table by the count of the standard.
    pub fn table_size(&self) -> usize {
        self.table.size()
    }

    /// The bytes that the table has on the heap.
    pub fn memory(&self) -> usize {
        self.table.memory()
    }
}

/// A header block that is being written.
#[derive(Debug)]
pub struct Block<'a> {
    table: &'a mut DynamicTable,
    output: &'a mut Vec<u8>,
}

impl Block<'_> {
    /// Write the status, which comes before every header.
    pub fn status(&mut self, status: StatusCode) {
        self.field(b":status", status.as_str().as_bytes(), Indexing::Add);
    }

    /// Write a header. The name has to be in lower case.
    pub fn field(&mut self, name: &[u8], value: &[u8], indexing: Indexing) {
        let in_static = static_table::find(name, value);
        let index = match in_static {
            Some((_, true)) => in_static,
            // The names of the static table have shorter indexes.
            Some((_, false)) if indexing != Indexing::Add => in_static,
            _ => match self.table.find(name, value) {
                Some((index, has_value)) if has_value || in_static.is_none() => {
                    Some((static_table::COUNT + 1 + index, has_value))
                }
                _ => in_static,
            },
        };
        let index = match index {
            Some((index, true)) if indexing != Indexing::Never => {
                return integer::write(self.output, 0x80, 7, index as u64);
            }
            Some((index, _)) => index,
            None => 0,
        };
        let (first, prefix) = match indexing {
            Indexing::Add => (0x40, 6),
            Indexing::Without => (0, 4),
            Indexing::Never => (0x10, 4),
        };
        integer::write(self.output, first, prefix, index as u64);
        if index == 0 {
            text::write(self.output, 0, 7, name);
        }
        text::write(self.output, 0, 7, value);
        if indexing == Indexing::Add {
            self.table.insert(name, value);
        }
    }
}
