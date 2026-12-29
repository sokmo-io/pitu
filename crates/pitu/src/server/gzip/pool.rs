//! One limit across the workers of a server, including the compressors at rest.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{Instant, sleep_until};
use zlib_rs::{Deflate, DeflateConfig};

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

struct Compressor {
    encoder: Deflate,
    _place: Taken,
}

pub(super) struct Loan {
    pool: Arc<Pool>,
    core: usize,
    compressor: Option<Compressor>,
}

impl Pool {
    pub(super) fn take(self: &Arc<Self>, core: usize) -> Option<Loan> {
        // A core clearing its idle list must not hold up another visitor.
        let spare = self.idle.try_lock().ok().and_then(|mut idle| {
            let entries = &mut idle.entries;
            let local = entries.iter().rposition(|(owner, ..)| *owner == core);
            local
                .or_else(|| entries.len().checked_sub(1))
                .map(|i| entries.swap_remove(i).2)
        });
        let compressor = if let Some(mut spare) = spare {
            // The last visitor may have left in the middle of a block.
            spare.encoder.reset();
            spare
        } else {
            let place = self.count.take(LIMIT)?;
            // The safe constructor asserts success even on allocation failure.
            let encoder = std::panic::catch_unwind(|| {
                Deflate::new_with_config(DeflateConfig {
                    level: 4,
                    window_bits: 15 + 16, // gzip wrapper
                    ..DeflateConfig::default()
                })
            })
            .ok()?;
            Compressor {
                encoder,
                _place: place,
            }
        };
        Some(Loan {
            pool: Arc::clone(self),
            core,
            compressor: Some(compressor),
        })
    }

    fn keep(self: &Arc<Self>, core: usize, compressor: Compressor) {
        let Ok(mut idle) = self.idle.try_lock() else {
            return;
        };
        if idle
            .entries
            .iter()
            .filter(|(owner, ..)| *owner == core)
            .count()
            >= KEEP
        {
            return;
        }
        idle.entries.push((core, Instant::now() + REST, compressor));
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
    pub(super) fn encoder(&mut self) -> &mut Deflate {
        &mut self
            .compressor
            .as_mut()
            .expect("only taken in drop")
            .encoder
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
    async fn all_cores_share_the_limit_including_idle_encoders() {
        let pool = Arc::new(Pool::default());
        let mut busy: Vec<_> = (0..LIMIT).map(|i| pool.take(i % 2).unwrap()).collect();
        assert!(pool.take(2).is_none());
        busy.pop();
        let other = pool.take(2).unwrap();
        assert!(pool.take(0).is_none());
        drop(other);
        drop(busy);
        assert_eq!(pool.count.count(), 5);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(9_999)).await;
        assert_eq!(pool.count.count(), 5);
        drop(pool.take(2));
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.count.count(), 1);
        tokio::time::advance(REST).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.count.count(), 0);
    }
}
