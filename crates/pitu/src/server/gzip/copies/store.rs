//! Oldest use first. A slice already with an engine keeps paying for the entire allocation.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyper::body::Bytes;

use super::{Key, Outcome, Release};
use crate::files::folder::{Folder, Folders};
use crate::load::{Gauge, Held};

const IDLE: Duration = Duration::from_secs(600);
// Of 16 MiB, reserve one for the table and queue, one for the worker's buffers.
const ROOM: usize = 14 << 20;
const SLOTS: usize = 1024;
const OVERHEAD: usize = 1024;

pub(in crate::server::gzip) enum CopyOf {
    Plain,
    Encoded(Bytes),
}

struct Charge {
    _server: Held,
    _site: Held,
}

struct Data {
    bytes: Box<[u8]>,
    _charge: Charge,
}

// Bytes::is_unique always returns false for Bytes::from_owner. Each answer
// keeps one reference here until the engine drops its last slice.
struct Reader(Arc<Data>);

impl AsRef<[u8]> for Reader {
    fn as_ref(&self) -> &[u8] {
        &self.0.bytes
    }
}

fn charge(length: usize) -> usize {
    OVERHEAD + length.next_power_of_two()
}

enum Kept {
    Plain { _charge: Charge },
    Encoded(Arc<Data>),
}

impl Kept {
    fn freed(&self) -> usize {
        match self {
            Self::Plain { .. } => OVERHEAD,
            Self::Encoded(data) if Arc::strong_count(data) == 1 => charge(data.bytes.len()),
            Self::Encoded(_) => 0,
        }
    }
}

struct Entry {
    key: Key,
    release: Release,
    used: Instant,
    kept: Kept,
}

pub(super) struct Store {
    entries: VecDeque<Entry>,
    pub(super) used: Arc<Gauge>,
    pub(super) room: usize,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            used: Arc::default(),
            room: ROOM,
        }
    }
}

impl Store {
    pub(super) fn get(&mut self, key: Key, now: Instant) -> Option<CopyOf> {
        let i = self.entries.iter().rposition(|e| e.key == key)?;
        let mut entry = self.entries.remove(i)?;
        if now.saturating_duration_since(entry.used) >= IDLE {
            return None;
        }
        entry.used = now;
        let result = match &entry.kept {
            Kept::Plain { .. } => CopyOf::Plain,
            Kept::Encoded(data) => CopyOf::Encoded(Bytes::from_owner(Reader(Arc::clone(data)))),
        };
        self.entries.push_back(entry);
        Some(result)
    }

    pub(super) fn sweep(&mut self, now: Instant, folders: &Folders) {
        self.entries.retain(|e| {
            folders.keeps(&e.release.site, &e.release.folder)
                && now.saturating_duration_since(e.used) < IDLE
        });
    }

    fn reserve(&mut self, folder: &Arc<Folder>, size: usize) -> Option<Charge> {
        // Plan both limits before dropping anything. While the store is locked,
        // readers can give up their last slice but cannot acquire a new copy.
        let mut remove = [false; SLOTS];
        let mut slots = 0;
        let mut freed = 0;
        let mut own = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.release.folder.as_ptr() == Arc::as_ptr(folder));
        let count = own.clone().count();
        let local = (folder.compressed.count() + size).saturating_sub(self.room / 2);
        while count - slots >= SLOTS / 2 || freed < local {
            let (i, entry) = own.next()?;
            remove[i] = true;
            slots += 1;
            freed += entry.kept.freed();
        }
        let mut all = self.entries.iter().enumerate();
        let total = (self.used.count() + size).saturating_sub(self.room);
        while self.entries.len() - slots >= SLOTS || freed < total {
            let (i, entry) = all.find(|(i, _)| !remove[*i])?;
            remove[i] = true;
            slots += 1;
            freed += entry.kept.freed();
        }
        if slots > 0 {
            let mut marks = remove.into_iter();
            self.entries.retain(|_| !marks.next().unwrap_or(false));
        }
        Some(Charge {
            _site: folder.compressed.hold(size),
            _server: self.used.hold(size),
        })
    }

    pub(super) fn put(
        &mut self,
        key: Key,
        release: Release,
        folder: &Arc<Folder>,
        result: Outcome,
    ) {
        let size = match &result {
            Outcome::Plain => OVERHEAD,
            Outcome::Encoded(b) => charge(b.len()),
        };
        let Some(charge) = self.reserve(folder, size) else {
            return;
        };
        let kept = match result {
            Outcome::Plain => Kept::Plain { _charge: charge },
            Outcome::Encoded(bytes) => Kept::Encoded(Arc::new(Data {
                bytes: Box::from(bytes.as_slice()),
                _charge: charge,
            })),
        };
        self.entries.push_back(Entry {
            key,
            release,
            used: Instant::now(),
            kept,
        });
    }
}
