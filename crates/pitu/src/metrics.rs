//! In-memory counters for a single site and observation window.
//!
//! Record one observation when the response finishes. The planned exporter
//! will combine worker histograms before estimating percentiles.

use std::collections::BTreeMap;
use std::time::Duration;

/// Inclusive upper limits in microseconds. The final bucket has no limit.
pub const BOUNDS_US: [u64; 12] = [
    100, 250, 500, 1_000, 2_000, 5_000, 10_000, 25_000, 50_000, 100_000, 500_000, 1_000_000,
];

/// Non-cumulative counts, with one extra bucket for slow requests.
#[derive(Debug, Default)]
pub struct LatencyHistogram {
    buckets: [u64; BOUNDS_US.len() + 1],
}

impl LatencyHistogram {
    /// Count a duration in the first bucket whose limit includes it.
    pub fn observe(&mut self, latency: Duration) {
        let index = BOUNDS_US.partition_point(|&us| Duration::from_micros(us) < latency);
        self.buckets[index] += 1;
    }

    /// Counts in ascending order of latency, including overflow.
    pub fn buckets(&self) -> &[u64] {
        &self.buckets
    }
}

/// Totals for a primary host and all its aliases.
#[derive(Debug, Default)]
pub struct SiteMetrics {
    /// Completed requests.
    pub requests: u64,
    /// Response body bytes sent to clients.
    pub bytes_sent: u64,
    /// Completed requests by HTTP status code.
    pub statuses: BTreeMap<u16, u64>,
    /// Elapsed time from request arrival to response completion.
    pub latency: LatencyHistogram,
}

impl SiteMetrics {
    /// Record one completed response.
    pub fn record(&mut self, status: u16, bytes_sent: u64, latency: Duration) {
        self.requests += 1;
        self.bytes_sent += bytes_sent;
        *self.statuses.entry(status).or_default() += 1;
        self.latency.observe(latency);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_responses_per_site() {
        let mut shop = SiteMetrics::default();
        let mut blog = SiteMetrics::default();
        shop.record(200, 120, Duration::from_millis(2));
        shop.record(200, 80, Duration::from_millis(4));
        shop.record(503, 0, Duration::from_secs(2));
        blog.record(404, 10, Duration::ZERO);
        assert_eq!(shop.requests, 3);
        assert_eq!(shop.bytes_sent, 200);
        assert_eq!(shop.statuses, BTreeMap::from([(200, 2), (503, 1)]));
        assert_eq!(shop.latency.buckets().iter().sum::<u64>(), shop.requests);
        assert_eq!(blog.requests, 1);
    }

    #[test]
    fn boundaries_are_inclusive_without_rounding() {
        let mut histogram = LatencyHistogram::default();
        histogram.observe(Duration::ZERO);
        for bound in BOUNDS_US {
            let limit = Duration::from_micros(bound);
            histogram.observe(limit);
            histogram.observe(limit + Duration::from_nanos(1));
        }
        assert_eq!(histogram.buckets()[..BOUNDS_US.len()], [2; BOUNDS_US.len()]);
        assert_eq!(histogram.buckets().last(), Some(&1));
    }
}
