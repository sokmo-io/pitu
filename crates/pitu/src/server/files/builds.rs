//! Original build files that would take several turns on the disk.
//! The file must still open and match on every request, even after a permission change.
//!
//! The [store of compressed copies](crate::server::gzip) follows the same rule for its room. It
//! counts a result that is ready, though, while this one has to hold the room before it reads.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::SystemTime;

use hyper::body::Bytes;

use super::{ANSWER_BUFFER, Facts, Folder, Source, Wanted, facts};
use crate::compression::file_varies;
use crate::files::kind::media_type;
use crate::load::{Gauge, Held};
use crate::server::gzip::settled;

// Each file counts for at least 128 KiB, so 14 fit and the list has 16 slots. Allow 16 KiB
// for each slot: its decoded path (at most 32 names of 255 bytes), owners and the slot itself.
const ROOM: usize = (2 << 20) - 16 * 16 * 1024;
const MOST: usize = 256 * 1024;

struct Data {
    bytes: Bytes,
    // A copy without an entry still counts until the last visitor drops its last slice.
    _charge: Held,
}

// Bytes cannot say whether an owner is shared, so each answer has one reference to the data.
struct Reader(Arc<Data>);

impl AsRef<[u8]> for Reader {
    fn as_ref(&self) -> &[u8] {
        &self.0.bytes
    }
}

struct Entry {
    // Facts alone could name another file: a read-only image can have the numbers and times of
    // the one that was mounted in its place before.
    folder: Weak<Folder>,
    name: Wanted,
    file: Facts,
    size: usize,
    /// `None` while the first visitor reads it.
    data: Option<Arc<Data>>,
}

impl Entry {
    fn is_in(&self, folder: &Arc<Folder>) -> bool {
        self.folder.as_ptr() == Arc::as_ptr(folder)
    }

    fn matches(&self, folder: &Arc<Folder>, name: &Wanted) -> bool {
        self.is_in(folder) && self.name == *name
    }

    /// Whether its room comes back at once without it.
    fn is_unused(&self) -> bool {
        (self.data.as_ref()).is_some_and(|data| Arc::strong_count(data) == 1)
    }
}

type Entries = VecDeque<Entry>;

/// What to do for a visitor.
enum Start<'a> {
    Kept(Arc<Data>),
    Read(Mark<'a>, Held),
    /// Another visitor reads it, or there is no room.
    Stream,
}

/// Others stream this file until its bytes are there. Dropped without them, also by an error or
/// a panic, it lets the next visitor try.
struct Mark<'a> {
    builds: &'a Builds,
    folder: &'a Arc<Folder>,
    name: &'a Wanted,
}

impl Mark<'_> {
    fn keep(self, data: &Arc<Data>) {
        let mut entries = self.builds.lock();
        let own = entries
            .iter_mut()
            .find(|e| e.matches(self.folder, self.name));
        if let Some(entry) = own {
            entry.data = Some(Arc::clone(data));
        }
    }
}

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        let is_open = |e: &Entry| e.data.is_none() && e.matches(self.folder, self.name);
        self.builds.lock().retain(|entry| !is_open(entry));
    }
}

pub(in crate::server) struct Builds {
    clock: fn() -> SystemTime,
    used: Arc<Gauge>,
    entries: Mutex<Entries>,
}

impl Builds {
    pub(in crate::server) fn new(clock: fn() -> SystemTime) -> Self {
        Self {
            clock,
            used: Arc::default(),
            entries: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::server) fn sweep(&self) {
        self.lock().retain(|entry| entry.folder.strong_count() != 0);
    }

    pub(super) fn read(
        &self,
        folder: &Arc<Folder>,
        name: &Wanted,
        source: &mut Source,
    ) -> io::Result<Option<Bytes>> {
        let file = source.facts;
        let size = usize::try_from(file.length).unwrap_or(usize::MAX);
        if size <= ANSWER_BUFFER
            || size > MOST
            || file_varies(media_type(name.name()), file.length)
            || !settled(file, (self.clock)())
        {
            return Ok(None);
        }
        let (data, mark) = match self.start(folder, name, file, size.next_power_of_two()) {
            Start::Stream => return Ok(None),
            Start::Kept(data) => (Ok(data), None),
            Start::Read(mark, charge) => {
                let data = source.read(0, size).map(|bytes| {
                    Arc::new(Data {
                        bytes,
                        _charge: charge,
                    })
                });
                (data, Some(mark))
            }
        };
        let now = facts(&source.file.metadata()?);
        if now != file {
            source.facts = now;
            return Ok(None);
        }
        let data = data?;
        if let Some(mark) = mark {
            mark.keep(&data);
        }
        Ok(Some(Bytes::from_owner(Reader(data))))
    }

    fn start<'a>(
        &'a self,
        folder: &'a Arc<Folder>,
        name: &'a Wanted,
        file: Facts,
        size: usize,
    ) -> Start<'a> {
        let mut entries = self.lock();
        let place = entries.iter().position(|e| e.matches(folder, name));
        if let Some(entry) = place.and_then(|i| entries.remove(i)) {
            let data = entry.data.clone();
            if data.is_none() || entry.file == file {
                entries.push_back(entry);
                return data.map_or(Start::Stream, Start::Kept);
            }
        }
        let Some(charge) = self.reserve(&mut entries, folder, size) else {
            return Start::Stream;
        };
        entries.push_back(Entry {
            folder: Arc::downgrade(folder),
            name: name.clone(),
            file,
            size,
            data: None,
        });
        let mark = Mark {
            builds: self,
            folder,
            name,
        };
        Start::Read(mark, charge)
    }

    /// Make room for so many bytes, at most half of all for one folder. Plan both limits before
    /// dropping anything: while the list is locked, visitors can let go of a copy but not take one.
    fn reserve(&self, entries: &mut Entries, folder: &Arc<Folder>, size: usize) -> Option<Held> {
        let own = entries.iter().filter(|e| e.is_in(folder)).map(|e| e.size);
        let mut local = (own.sum::<usize>() + size).saturating_sub(ROOM / 2);
        let mut total = (self.used.count() + size).saturating_sub(ROOM);
        let mut stays = vec![true; entries.len()];
        for only_own in [true, false] {
            for (entry, stays) in entries.iter().zip(&mut stays) {
                let is_own = entry.is_in(folder);
                let missing = if only_own { local } else { total };
                if missing == 0 || !*stays || !entry.is_unused() || (only_own && !is_own) {
                    continue;
                }
                *stays = false;
                total = total.saturating_sub(entry.size);
                if is_own {
                    local = local.saturating_sub(entry.size);
                }
            }
        }
        if local > 0 || total > 0 {
            return None;
        }
        let mut stays = stays.into_iter();
        entries.retain(|_| stays.next().unwrap_or(true));
        self.used.try_hold(size, ROOM)
    }
}

#[cfg(test)]
mod tests;
