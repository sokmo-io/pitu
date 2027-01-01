//! One limit across the workers of a server, including the compressors at rest.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{Instant, sleep_until};

use super::encoder::Encoder;
use super::{OUTPUT, buffer};
use crate::compression::Encoding;
use crate::load::{Gauge, Taken};

const LIMIT: usize = 64;
const KEEP: usize = 2;
const REST: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(in crate::server) struct Pool {
    count: Arc<Gauge>,
    idle: Mutex<Idle>,
}

#[derive(Default)]
struct Idle {
    entries: Vec<(usize, Instant, Compressor)>,
    sweeping: bool,
}

pub(super) struct Compressor {
    pub(super) encoder: Encoder,
    pub(super) buffer: Vec<u8>,
    place: Taken,
}

pub(super) struct Loan {
    pool: Arc<Pool>,
    core: usize,
    compressor: Option<Compressor>,
}

impl Pool {
    pub(super) fn take(self: &Arc<Self>, core: usize, encoding: Encoding) -> Option<Loan> {
        // A core clearing its idle list must not hold up another visitor.
        let spare = self.idle.try_lock().ok().and_then(|mut idle| {
            let entries = &mut idle.entries;
            let found = entries
                .iter()
                .rposition(|(owner, _, c)| *owner == core && c.encoder.encoding() == encoding)
                .or_else(|| {
                    entries
                        .iter()
                        .rposition(|(_, _, c)| c.encoder.encoding() == encoding)
                });
            if let Some(i) = found {
                return Some(entries.swap_remove(i).2);
            }
            // A different format at rest must not block the last place.
            if self.count.count() == LIMIT {
                return entries.pop().map(|entry| entry.2);
            }
            None
        });
        let mut compressor = match spare {
            Some(c) if c.encoder.encoding() == encoding => c,
            other => {
                let (place, buffer) = match other {
                    Some(spare) => (spare.place, spare.buffer),
                    None => (self.count.take(LIMIT)?, Vec::new()),
                };
                Compressor {
                    encoder: Encoder::new(encoding)?,
                    buffer,
                    place,
                }
            }
        };
        // The last visitor may have left in the middle of a block.
        compressor.encoder.start()?;
        if compressor.buffer.is_empty() {
            compressor.buffer = buffer(OUTPUT).ok()?;
        }
        Some(Loan {
            pool: Arc::clone(self),
            core,
            compressor: Some(compressor),
        })
    }

    // A file can use a different level. It must never enter the stream pool.
    pub(super) fn for_file(&self, encoding: Encoding) -> Option<Compressor> {
        // Leave the last place to visitors, even if an idle encoder holds it.
        let place = self.count.take(LIMIT - 1).or_else(|| {
            let mut idle = self.idle.try_lock().ok()?;
            if self.count.count().saturating_sub(idle.entries.len()) >= LIMIT - 1 {
                return None;
            }
            Some(idle.entries.pop()?.2.place)
        })?;
        let mut encoder = Encoder::for_file(encoding)?;
        encoder.start()?;
        Some(Compressor {
            encoder,
            buffer: Vec::new(),
            place,
        })
    }

    fn keep(self: &Arc<Self>, core: usize, compressor: Compressor) {
        let Ok(mut idle) = self.idle.try_lock() else {
            return;
        };
        let encoding = compressor.encoder.encoding();
        let entry = (core, Instant::now() + REST, compressor);
        let own = || {
            let entries = idle.entries.iter().enumerate();
            entries.filter(|(_, (owner, ..))| *owner == core)
        };
        if own().count() < KEEP {
            idle.entries.push(entry);
        } else if own().any(|(_, (.., c))| c.encoder.encoding() == encoding) {
            return;
        } else if let Some((i, _)) = own().next() {
            // Two of one format must not make the other start anew for each visitor.
            idle.entries[i] = entry;
        }
        if !idle.sweeping {
            idle.sweeping = true;
            tokio::spawn(Arc::clone(self).expire());
        }
    }

    async fn expire(self: Arc<Self>) {
        loop {
            let next = {
                let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                idle.entries.retain(|(_, until, _)| *until > now);
                let Some(next) = idle.entries.iter().map(|(_, until, _)| *until).min() else {
                    idle.sweeping = false;
                    return;
                };
                next
            };
            sleep_until(next).await;
        }
    }
}

impl Loan {
    pub(super) fn compressor(&mut self) -> &mut Compressor {
        self.compressor.as_mut().expect("only taken in drop")
    }
}

impl Drop for Loan {
    fn drop(&mut self) {
        if let Some(compressor) = self.compressor.take() {
            self.pool.keep(self.core, compressor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn two_idle_encoders_of_one_format_leave_a_place_for_the_other() {
        for (first, other) in [
            (Encoding::Gzip, Encoding::Zstd),
            (Encoding::Zstd, Encoding::Gzip),
        ] {
            let pool = Arc::new(Pool::default());
            let two = [first, first].map(|encoding| pool.take(0, encoding).unwrap());
            drop(two);
            drop(pool.take(0, other).unwrap());
            let mut kept: Vec<_> = {
                let idle = pool.idle.lock().unwrap();
                let entries = idle.entries.iter();
                entries.map(|(.., c)| c.encoder.encoding().name()).collect()
            };
            kept.sort_unstable();
            assert_eq!(kept, ["gzip", "zstd"]);
            assert_eq!(pool.count.count(), KEEP);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_counts_towards_the_limit_and_leaves_the_last_loan_for_visitors() {
        let pool = Arc::new(Pool::default());
        let mut busy: Vec<_> = (0..LIMIT - 1)
            .map(|_| pool.take(0, Encoding::Gzip).unwrap())
            .collect();
        // Check the vacant last place as well as one held by an idle encoder.
        assert!(pool.for_file(Encoding::Zstd).is_none());
        drop(pool.take(0, Encoding::Gzip).unwrap());
        assert!(pool.for_file(Encoding::Zstd).is_none());
        busy.pop();
        let file = pool.for_file(Encoding::Zstd).unwrap();
        let last = pool.take(0, Encoding::Gzip).unwrap();
        assert!(pool.take(0, Encoding::Gzip).is_none());
        drop(file);
        assert!(pool.take(0, Encoding::Gzip).is_some());
        drop(last);
    }

    #[tokio::test(start_paused = true)]
    async fn all_cores_share_the_limit_including_idle_encoders() {
        let pool = Arc::new(Pool::default());
        let mut busy: Vec<_> = Encoding::ALL
            .into_iter()
            .cycle()
            .take(LIMIT)
            .enumerate()
            .map(|(i, encoding)| pool.take((i / 2) % 2, encoding).unwrap())
            .collect();
        assert!(pool.take(2, Encoding::Gzip).is_none());
        busy.pop();
        let mut other = pool.take(2, Encoding::Gzip).unwrap();
        assert_eq!(other.compressor().encoder.encoding(), Encoding::Gzip);
        assert!(pool.take(0, Encoding::Zstd).is_none());
        drop(other);
        drop(busy);
        assert_eq!(pool.count.count(), 5);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(9_999)).await;
        assert_eq!(pool.count.count(), 5);
        drop(pool.take(2, Encoding::Gzip));
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.count.count(), 1);
        tokio::time::advance(REST).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.count.count(), 0);
    }
}
