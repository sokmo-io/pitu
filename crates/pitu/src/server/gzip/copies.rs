//! One file worker for all cores. Only the key of the current job remains in the queue
//! while the disk or encoder is busy, so a second visitor cannot start it again.

mod store;

use std::collections::VecDeque;
use std::os::unix::fs::FileExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{Pool, buffer, encoder::Action};
use crate::compression::Encoding;
use crate::files::answer::Facts;
use crate::files::folder::{Folder, Folders, facts};
use crate::files::path::Wanted;
pub(super) use store::CopyOf;
use store::Store;

const MOST: u64 = 1 << 20;
const QUEUE: usize = 8;
const PART: usize = 16 * 1024;

#[derive(PartialEq, Eq, Clone, Copy)]
struct Key {
    file: Facts,
    encoding: Encoding,
}

struct Release {
    site: Box<str>,
    folder: Weak<Folder>,
}

enum Outcome {
    Plain,
    Encoded(Vec<u8>),
}

struct Job {
    key: Key,
    release: Release,
    wanted: Wanted,
}

#[derive(Default)]
struct State {
    store: Store,
    active: Option<Key>,
    waiting: VecDeque<Job>,
}

pub(in crate::server) struct Copies {
    clock: fn() -> SystemTime,
    state: Mutex<State>,
    work: Condvar,
    stopped: AtomicBool,
}

pub(in crate::server) struct Worker(Arc<Copies>);

impl Drop for Worker {
    fn drop(&mut self) {
        // Like Disk, never join a thread that could be stuck in a filesystem call.
        self.0.stopped.store(true, Ordering::Release);
        let _left = std::mem::take(&mut *self.0.lock());
        self.0.work.notify_one();
    }
}

// Two writes of the same length can share every fact within one tick of the disk.
fn settled(file: Facts, now: SystemTime) -> bool {
    let Ok(since_epoch) = now.duration_since(UNIX_EPOCH) else {
        return false;
    };
    let (seconds, nanos) = file.changed;
    (i128::from(seconds) + 2, nanos)
        <= (
            i128::from(since_epoch.as_secs()),
            i64::from(since_epoch.subsec_nanos()),
        )
}

impl Copies {
    pub(in crate::server) fn new(clock: fn() -> SystemTime) -> Arc<Self> {
        Arc::new(Self {
            clock,
            state: Mutex::default(),
            work: Condvar::new(),
            stopped: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::server) fn start(self: &Arc<Self>, pool: Arc<Pool>) -> Worker {
        let shared = Arc::clone(self);
        let started = thread::Builder::new()
            .name("file compression".into())
            .spawn(move || shared.run(&pool));
        if started.is_err() {
            self.stopped.store(true, Ordering::Release);
        }
        Worker(Arc::clone(self))
    }

    pub(in crate::server) fn sweep(&self, folders: &Folders) {
        let mut state = self.lock();
        state
            .waiting
            .retain(|job| folders.keeps(&job.release.site, &job.release.folder));
        state.store.sweep(Instant::now(), folders);
    }

    pub(super) fn find(
        &self,
        site: &crate::config::Site,
        folder: &Arc<Folder>,
        wanted: &Wanted,
        file: Facts,
        encoding: Encoding,
    ) -> Option<CopyOf> {
        if wanted.in_storage || file.length > MOST {
            return None;
        }
        let key = Key { file, encoding };
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        if self.stopped.load(Ordering::Acquire) {
            return None;
        }
        if let Some(ready) = state.store.get(key, Instant::now()) {
            return Some(ready);
        }
        if state.waiting.len() + usize::from(state.active.is_some()) < QUEUE
            && state.active != Some(key)
            && !state.waiting.iter().any(|job| job.key == key)
            && settled(file, (self.clock)())
        {
            state.waiting.push_back(Job {
                key,
                release: Release {
                    site: site.id().into(),
                    folder: Arc::downgrade(folder),
                },
                wanted: wanted.clone(),
            });
            self.work.notify_one();
        }
        None
    }

    fn run(&self, pool: &Pool) {
        loop {
            let mut state = self.lock();
            while state.waiting.is_empty() && !self.stopped.load(Ordering::Acquire) {
                state = self
                    .work
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if self.stopped.load(Ordering::Acquire) {
                return;
            }
            drop(state);
            self.next(pool, thread::sleep);
        }
    }

    fn next(&self, pool: &Pool, mut sleep: impl FnMut(Duration)) {
        let mut state = self.lock();
        let Some(job) = state.waiting.pop_front() else {
            return;
        };
        state.active = Some(job.key);
        drop(state);
        let mut since = Instant::now();
        let made = catch_unwind(AssertUnwindSafe(|| {
            job.make(pool, &self.stopped, self.clock, || {
                sleep(rest(since.elapsed()));
                since = Instant::now();
            })
        }));
        self.finish(job, made.ok().flatten());
    }

    fn finish(&self, job: Job, made: Option<Outcome>) {
        // Closing the last handle of a retired folder may wait for the disk. Drop it
        // after the lock that shutdown needs.
        let folder = job.release.folder.upgrade();
        let mut state = self.lock();
        state.active = None;
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        if let (Some(result), Some(folder)) = (made, folder.as_ref()) {
            state.store.put(job.key, job.release, folder, result);
        }
    }
}

fn rest(step: Duration) -> Duration {
    step.saturating_mul(4)
        .clamp(Duration::from_millis(1), Duration::from_millis(10))
}

impl Job {
    // Reopen through the same checked path even at the end. A renamed file can still
    // be read to completion through its old descriptor.
    fn open(&self) -> Option<std::fs::File> {
        let (file, now) = self.release.folder.upgrade()?.file(&self.wanted).ok()??;
        (now == self.key.file).then_some(file)
    }

    fn make(
        &self,
        pool: &Pool,
        stopped: &AtomicBool,
        clock: impl FnOnce() -> SystemTime,
        mut pause: impl FnMut(),
    ) -> Option<Outcome> {
        let source = self.open()?;
        let mut compressor = pool.for_file(self.key.encoding)?;
        let length = usize::try_from(self.key.file.length).ok()?;
        let mut input = buffer(PART).ok()?;
        // One byte past the saving threshold proves there is no point continuing.
        let mut output = buffer(length * 9 / 10 + 1).ok()?;
        let began = clock();
        let (mut at, mut used, mut read, mut made) = (0, 0, 0, 0);
        loop {
            if stopped.load(Ordering::Acquire) {
                return None;
            }
            if used == read && at < length {
                used = 0;
                read = PART.min(length - at);
                source.read_exact_at(&mut input[..read], at as u64).ok()?;
                at += read;
            }
            let action = if at == length {
                Action::Finish
            } else {
                Action::Write
            };
            let end = output.len().min(made + PART);
            let step = compressor
                .encoder
                .step(&input[used..read], &mut output[made..end], action)
                .ok()?;
            used += step.used;
            made += step.made;
            pause();
            if made == output.len() || step.complete {
                break;
            }
            if step.used == 0 && step.made == 0 {
                return None;
            }
        }
        if stopped.load(Ordering::Acquire)
            || !settled(self.key.file, began)
            || facts(&source.metadata().ok()?) != self.key.file
        {
            return None;
        }
        self.open()?;
        if made == output.len() {
            return Some(Outcome::Plain);
        }
        if used != read || at != length {
            return None;
        }
        output.truncate(made);
        Some(Outcome::Encoded(output))
    }
}

#[cfg(test)]
mod tests;
