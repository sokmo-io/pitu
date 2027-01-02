//! Site and server metrics as in RFC 0013. Only tests enable the index.

mod certificates;
mod index;
mod server;

pub use certificates::CertificateMetrics;
pub(crate) use certificates::{Dates, LastFailure};
pub(crate) use index::Index;
pub use server::ServerTotals;
pub(crate) use server::{Counter, Counts};

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use http::StatusCode;

/// Inclusive upper limits in microseconds. The final bucket has no limit. Those of 5, 10 and 300 seconds are the
/// default times to connect, to wait for a restart and to answer. They stay when a default changes, for the graphs.
pub const BOUNDS_US: [u64; 16] = [
    100,
    250,
    500,
    1_000,
    2_000,
    5_000,
    10_000,
    25_000,
    50_000,
    100_000,
    500_000,
    1_000_000,
    5_000_000,
    10_000_000,
    60_000_000,
    300_000_000,
];

const SEPARATE: [u16; 17] = [
    101, 200, 201, 204, 206, 301, 302, 304, 308, 400, 403, 404, 429, 500, 502, 503, 504,
];
const NONE: usize = SEPARATE.len() + 5;

/// The five remaining classes follow the individual codes. A nonstandard
/// status still proves there was a head, even though it shares the last slot.
fn slot(status: Option<StatusCode>) -> usize {
    let Some(code) = status.map(|status| status.as_u16()) else {
        return NONE;
    };
    match SEPARATE.binary_search(&code) {
        Ok(index) => index,
        Err(_) if code <= 599 => SEPARATE.len() + usize::from(code / 100) - 1,
        Err(_) => NONE,
    }
}

/// What Pitu knows about an answer before it lets go of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The final head handed to the engine. Omit interim heads.
    Head(StatusCode),
    /// An empty body at handoff, clean EOF or a successful part known to be last.
    /// An exhausted reader after an error does not prove this.
    BodyEnded,
    /// A proven HTTP or PHP answer failure, excluding upload errors.
    SourceFailed,
    /// A limit of Pitu stopped this request.
    Limit,
    /// The engine abandoned a body known to be open.
    Left,
    /// A local failure, lost attribution or a possibly final part.
    Uncertain,
}

/// How the handoff to the visitor engine ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The engine took all of the answer, even if the visitor received nothing.
    Complete,
    /// The application broke off the answer.
    Application,
    /// Pitu stopped the exchange.
    Limit,
    /// An open body was abandoned.
    Left,
    /// No reliable end or single cause.
    Unknown,
}

/// One answer, including a cancellation before its head.
#[derive(Debug)]
pub struct Answer<'a> {
    row: Option<&'a SiteMetrics>,
    head: Option<StatusCode>,
    end: Option<End>,
    received: u64,
    sent: u64,
    elapsed: Duration,
}

impl Answer<'_> {
    /// Keep the first final head even if the engine substitutes a different one.
    pub fn note(&mut self, evidence: Evidence) {
        if self.row.is_none() {
            return;
        }
        let next = match evidence {
            Evidence::Head(status) => {
                self.head.get_or_insert(status);
                return;
            }
            Evidence::BodyEnded => End::Complete,
            Evidence::SourceFailed => End::Application,
            Evidence::Limit => End::Limit,
            Evidence::Left => End::Left,
            Evidence::Uncertain => End::Unknown,
        };
        self.end = Some(combine(self.end, next));
    }

    /// Supply the body byte totals and elapsed time so far.
    pub fn measure(&mut self, received: u64, sent: u64, elapsed: Duration) {
        if self.row.is_some() {
            self.received = received;
            self.sent = sent;
            self.elapsed = elapsed;
        }
    }

    /// Record exactly once. Without other evidence, dropping a handed-off
    /// open body means abandonment. Before handoff there is no such evidence.
    pub fn finish(&mut self) -> End {
        let end = *self.end.get_or_insert(if self.head.is_some() {
            End::Left
        } else {
            End::Unknown
        });
        if let Some(row) = self.row.take() {
            row.record(self, end);
        }
        end
    }
}

impl Drop for Answer<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// RFC 0013 counts handoff. A proven last part wins even if a failure
/// follows. Otherwise only a single cause is reliable: the order in which
/// two sides report failure cannot tell us which one broke the answer.
fn combine(previous: Option<End>, next: End) -> End {
    match (previous, next) {
        (Some(End::Complete), _) | (_, End::Complete) => End::Complete,
        (Some(other), _) if other != next => End::Unknown,
        _ => next,
    }
}

/// One site's counters. Only the owning worker writes its row. Readers
/// can see a request in one count before it appears in another.
#[derive(Debug, Default)]
#[repr(align(128))]
pub struct SiteMetrics {
    statuses: [AtomicU64; NONE + 1],
    ends: [AtomicU64; 5],
    received: AtomicU64,
    sent: AtomicU64,
    buckets: [AtomicU64; BOUNDS_US.len() + 1],
    duration_us: AtomicU64,
}

impl SiteMetrics {
    /// Start one observation. Dropping it records whatever is known.
    pub fn answer(&self) -> Answer<'_> {
        Answer {
            row: Some(self),
            head: None,
            end: None,
            received: 0,
            sent: 0,
            elapsed: Duration::ZERO,
        }
    }

    fn record(&self, answer: &Answer<'_>, end: End) {
        let elapsed = answer.elapsed;
        let bucket = BOUNDS_US.partition_point(|&us| Duration::from_micros(us) < elapsed);
        add(&self.statuses[slot(answer.head)], 1);
        add(&self.ends[end as usize], 1);
        add(&self.received, answer.received);
        add(&self.sent, answer.sent);
        add(&self.buckets[bucket], 1);
        add(
            &self.duration_us,
            u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
        );
    }

    /// Responses in the RFC 0013 slot shared by this status.
    pub fn responses(&self, status: Option<StatusCode>) -> u64 {
        self.statuses[slot(status)].load(Relaxed)
    }

    /// Answers with this end.
    pub fn answers(&self, end: End) -> u64 {
        self.ends[end as usize].load(Relaxed)
    }

    /// Request body bytes read by the end of the answer.
    pub fn received_bytes(&self) -> u64 {
        self.received.load(Relaxed)
    }

    /// Response body bytes handed to the engine.
    pub fn response_body_bytes(&self) -> u64 {
        self.sent.load(Relaxed)
    }

    /// Sum of elapsed times in whole microseconds.
    pub fn duration_us(&self) -> u64 {
        self.duration_us.load(Relaxed)
    }

    /// Disjoint counts in ascending order of latency, including overflow.
    pub fn buckets(&self) -> [u64; BOUNDS_US.len() + 1] {
        self.buckets.each_ref().map(|cell| cell.load(Relaxed))
    }

    /// All ended requests, including cancellations and the overflow bucket.
    pub fn requests(&self) -> u64 {
        self.buckets().into_iter().fold(0, u64::saturating_add)
    }

    fn cells(&self) -> impl Iterator<Item = &AtomicU64> {
        self.statuses
            .iter()
            .chain(&self.ends)
            .chain(&self.buckets)
            .chain([&self.received, &self.sent, &self.duration_us])
    }
}

// Read each worker cell once. The buckets stay disjoint until publication.
impl<'a> std::iter::Sum<&'a SiteMetrics> for SiteMetrics {
    fn sum<I: Iterator<Item = &'a Self>>(workers: I) -> Self {
        let total = Self::default();
        for worker in workers {
            for (to, from) in total.cells().zip(worker.cells()) {
                add(to, from.load(Relaxed));
            }
        }
        total
    }
}

// The sole writer can saturate without a compare-and-swap loop.
fn add(cell: &AtomicU64, amount: u64) {
    cell.store(cell.load(Relaxed).saturating_add(amount), Relaxed);
}

#[cfg(test)]
mod tests;
