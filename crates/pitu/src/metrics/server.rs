//! Server totals are independent of the current routes.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use pitu_http::http2::Unserved;

use crate::failures::{FailureTotals, Failures};
use crate::live::Live;
use crate::load::Load;

#[derive(Debug, Default)]
pub(crate) struct Counts {
    pub(crate) core_stalls: Arc<Counter>,
    refused: Counter,
    streams: Counter,
    headers: Counter,
    success: Counter,
    failure: Counter,
}

// Several workers can report a refusal at once.
#[derive(Debug, Default)]
pub(crate) struct Counter(AtomicU64);

impl Counter {
    pub(crate) fn add(&self, n: u64) {
        let mut old = self.get();
        loop {
            let next = old.saturating_add(n);
            match self.0.compare_exchange_weak(old, next, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(value) => old = value,
            }
        }
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

impl Counts {
    pub(crate) fn refused(&self, limit: Unserved) {
        match limit {
            Unserved::Streams => self.streams.add(1),
            Unserved::Headers => self.headers.add(1),
            Unserved::Rule(_) => self.refused.add(1),
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServerTotals {
    pub refused_without_site: u64,
    pub http2_stream_limit: u64,
    pub http2_header_limit: u64,
    pub failures: FailureTotals,
    pub failure_messages_lost: u64,
    pub rate_table_full: u64,
    pub application_repeats: u64,
    pub reload_success: u64,
    pub reload_failure: u64,
    pub core_stalls: u64,
    pub visitor: usize,
    pub application: usize,
}

impl Live {
    pub(crate) fn refused_without_site(&self) {
        if let Some(counts) = &self.counts {
            counts.refused.add(1);
        }
    }

    /// Only the command knows whether the reload task finished.
    #[doc(hidden)]
    pub fn record_reload(&self, published: bool) {
        if let Some(counts) = &self.counts {
            if published {
                counts.success.add(1);
            } else {
                counts.failure.add(1);
            }
        }
    }

    /// Read the server's own admission and log counts without their locks.
    #[doc(hidden)]
    pub fn server_metrics(&self, load: &Load, log: Option<&Failures>) -> Option<ServerTotals> {
        let counts = self.counts.as_ref()?;
        Some(ServerTotals {
            refused_without_site: counts.refused.get(),
            http2_stream_limit: counts.streams.get(),
            http2_header_limit: counts.headers.get(),
            failures: log.map(Failures::totals).unwrap_or_default(),
            failure_messages_lost: log.map_or(0, Failures::messages_lost),
            rate_table_full: load.rate_table_full(),
            application_repeats: load.application_repeats(),
            reload_success: counts.success.get(),
            reload_failure: counts.failure.get(),
            core_stalls: counts.core_stalls.get(),
            visitor: load.connections.count(),
            application: load.upstreams.count(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::failures::Reason;

    #[test]
    fn metrics_counts_saturate() {
        let count = Counter::default();
        count.add(u64::MAX - 1);
        count.add(3);
        count.add(1);
        assert_eq!(count.get(), u64::MAX);
    }

    #[test]
    fn metrics_places_include_idle_and_kept_work() {
        let config = Config::parse("[[sites]]\nhost='example.com'\nport=1\n").unwrap();
        let live = Live::new(config).unwrap().with_metrics(1);
        let load = Load::new(1);
        let log = Failures::default();
        let totals = || live.server_metrics(&load, Some(&log)).unwrap();
        let visitor = load.connections.take(1).unwrap();
        let idle = load.upstreams.take(2).unwrap();
        let php = load.upstreams.take(2).unwrap();
        let kept = load.kept.take(1).unwrap();
        assert_eq!((totals().visitor, totals().application), (1, 2));
        drop((visitor, idle, php, kept));
        assert_eq!(totals(), ServerTotals::default());
        for _ in 0..1001 {
            log.say("message");
        }
        assert_eq!(totals().failure_messages_lost, 1);
        assert_eq!(totals().failures, FailureTotals::default());
        for _ in 0..5 {
            log.note(Some("shop"), Reason::Closed, 8001);
        }
        let failures = totals().failures;
        let closed = failures
            .iter()
            .find(|(reason, _)| *reason == Reason::Closed);
        assert_eq!(closed, Some((Reason::Closed, 5)));
    }
}
