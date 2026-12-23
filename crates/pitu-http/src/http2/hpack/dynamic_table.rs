//! The headers that a connection sent before. See RFC 7541, sections 2.3.2 and 4.

use std::collections::VecDeque;

use super::TABLE_BYTES;
use crate::fields::OVERHEAD;

/// The first piece of memory for names and values.
const FIRST_BYTES: usize = 512;

/// Entries from the oldest to the newest. Their names and values stand behind each
/// other in one piece of memory, so none of them holds on to a buffer.
#[derive(Debug)]
pub struct DynamicTable {
    entries: VecDeque<Entry>,
    /// Has at most `TABLE_BYTES`. The entries that left are still at its start.
    text: Vec<u8>,
    /// The size by the count of the standard, with [`OVERHEAD`] for each entry.
    size: usize,
    limit: usize,
}

/// Eight bytes. `TABLE_BYTES` fits into each number.
#[derive(Debug, Clone, Copy)]
struct Entry {
    start: u16,
    name: u16,
    value: u16,
    mark: Mark,
}

/// Tells most entries apart without a look at their text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    name: u8,
    value: u8,
}

impl Mark {
    fn new(name: &[u8], value: &[u8]) -> Self {
        // Different headers often start in the same way.
        let mix = |text: &[u8]| {
            let end = &text[text.len().saturating_sub(8)..];
            let mix = |sum: u8, &byte: &u8| sum.wrapping_mul(31).wrapping_add(byte);
            let [length, ..] = text.len().to_le_bytes();
            end.iter().fold(length, mix)
        };
        let (name, value) = (mix(name), mix(value));
        Self { name, value }
    }
}

impl Entry {
    fn size(self) -> usize {
        usize::from(self.name) + usize::from(self.value) + OVERHEAD
    }

    fn text(self, text: &[u8]) -> (&[u8], &[u8]) {
        let text = &text[usize::from(self.start)..];
        let (name, rest) = text.split_at(usize::from(self.name));
        (name, &rest[..usize::from(self.value)])
    }
}

impl Default for DynamicTable {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            text: Vec::new(),
            size: 0,
            limit: TABLE_BYTES,
        }
    }
}

impl DynamicTable {
    /// The name and the value of an entry. The newest one has the index 0.
    pub fn get(&self, index: usize) -> Option<(&[u8], &[u8])> {
        let from_oldest = self.entries.len().checked_sub(index)?.checked_sub(1)?;
        Some(self.entries[from_oldest].text(&self.text))
    }

    /// The index of the newest entry with this name, and whether it has the value
    /// too. An entry with the value wins over a newer one without it.
    pub fn find(&self, name: &[u8], value: &[u8]) -> Option<(usize, bool)> {
        let mark = Mark::new(name, value);
        let mut same_name = None;
        for (index, entry) in self.entries.iter().rev().enumerate() {
            let may_match = entry.mark == mark;
            if entry.mark.name != mark.name || (!may_match && same_name.is_some()) {
                continue;
            }
            let (other_name, other_value) = entry.text(&self.text);
            if other_name == name {
                if may_match && other_value == value {
                    return Some((index, true));
                }
                same_name = same_name.or(Some((index, false)));
            }
        }
        same_name
    }

    /// Add an entry, and drop the oldest ones until it fits. One that is larger than
    /// the whole table leaves it empty, which is not an error.
    pub fn insert(&mut self, name: &[u8], value: &[u8]) {
        let bytes = name.len() + value.len();
        let size = bytes + OVERHEAD;
        self.drop_down_to(self.limit.saturating_sub(size));
        if size > self.limit {
            return;
        }
        self.make_room(bytes);
        let entry = Entry {
            start: short(self.text.len()),
            name: short(name.len()),
            value: short(value.len()),
            mark: Mark::new(name, value),
        };
        self.text.extend_from_slice(name);
        self.text.extend_from_slice(value);
        self.entries.push_back(entry);
        self.size += size;
    }

    /// Change how large the table may be, up to [`TABLE_BYTES`].
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.min(TABLE_BYTES);
        self.drop_down_to(self.limit);
        if self.limit == 0 {
            // The other side does not want a table, so its memory can go.
            *self = Self {
                limit: 0,
                ..Self::default()
            };
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// The bytes on the heap.
    pub fn memory(&self) -> usize {
        self.text.capacity() + self.entries.capacity() * size_of::<Entry>()
    }

    fn drop_down_to(&mut self, size: usize) {
        while self.size > size {
            let oldest = self.entries.pop_front().expect("a size without an entry");
            self.size -= oldest.size();
        }
    }

    /// Make room for so many bytes at the end of the text.
    fn make_room(&mut self, bytes: usize) {
        if self.text.len() + bytes <= self.text.capacity() {
            return;
        }
        let unused = self
            .entries
            .front()
            .map_or(self.text.len(), |oldest| usize::from(oldest.start));
        self.text.drain(..unused);
        for entry in &mut self.entries {
            entry.start -= short(unused);
        }
        // Without room for half as much again, the next header would move it all again.
        let needed = self.text.len() + bytes;
        if needed + needed / 2 > self.text.capacity() {
            let larger = (self.text.capacity() * 2).clamp(FIRST_BYTES, TABLE_BYTES);
            self.text
                .reserve_exact(larger.max(needed) - self.text.len());
        }
    }
}

fn short(number: usize) -> u16 {
    u16::try_from(number).expect("the table is smaller than 64 KiB")
}
