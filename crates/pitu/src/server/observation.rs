//! One owner from admission to the last part handed to a visitor engine.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use http::{Response, StatusCode};
use hyper::body::Body;
use tokio::time::Instant;

use super::transfer::Cut;
use super::{Answer, Arriving, BoxError};
use crate::config::Site;
use crate::failures::Reason;
use crate::metrics::{Evidence, Index, SiteMetrics};
use crate::request::announced_length;
use crate::watch::Watch;

/// The index cannot cross a wait. Even a refusal before lookup drops it
/// when the gateway returns from choosing the receiver.
pub(super) fn begin(
    index: Option<Arc<Index>>,
    core: usize,
    watch: &Arc<Watch>,
    guard: &mut Option<Box<Guard>>,
) -> impl FnOnce(&Site) {
    let started = index.map(|index| (index, Instant::now()));
    move |site| {
        if let Some((index, start)) = started {
            *guard = index
                .row(&site.id(), core)
                .map(|row| Box::new(Guard::new(row, start, watch)));
        }
    }
}

pub(super) struct Guard {
    row: Arc<SiteMetrics>,
    start: Instant,
    watch: Arc<Watch>,
    received: Option<Arc<AtomicU64>>,
    head: Option<StatusCode>,
    expected: Option<NonZeroU64>,
    sent: u64,
    waiting: bool,
    end: Option<Evidence>,
}

impl Guard {
    pub(super) fn new(row: Arc<SiteMetrics>, start: Instant, watch: &Arc<Watch>) -> Self {
        Self {
            row,
            start,
            watch: Arc::clone(watch),
            received: None,
            head: None,
            expected: None,
            sent: 0,
            waiting: false,
            end: None,
        }
    }

    pub(super) fn upload(&mut self, body: Arriving) -> Arriving {
        if body.is_end_stream() {
            return body;
        }
        // An early response can end while the application keeps reading.
        let count = self.received.get_or_insert_default();
        Arriving::Measured(Box::new(body), Arc::downgrade(count))
    }

    pub(super) fn handoff(
        mut self: Box<Self>,
        response: &Response<Answer>,
        head: bool,
    ) -> Option<Box<Self>> {
        let status = response.status();
        self.head = Some(status);
        if head || matches!(status.as_u16(), 101 | 204 | 304) {
            self.end = Some(Evidence::BodyEnded);
            return None;
        }
        let body = response.body();
        let length = announced_length(response.headers()).or_else(|| body.size_hint().exact());
        self.expected = length.and_then(NonZeroU64::new);
        if body.is_end_stream() || length == Some(0) {
            self.ended(body);
            return None;
        }
        Some(self)
    }

    /// A pending read rules out the preceding part being final, but says
    /// nothing about the next part, even if it arrives on the next wake.
    pub(super) fn pending(&mut self) {
        self.waiting = true;
    }

    /// Only a successful read or an empty handoff can prove completion.
    pub(super) fn part(&mut self, body: &Answer, size: Option<usize>) -> bool {
        self.waiting = false;
        self.sent = self.sent.saturating_add(size.unwrap_or_default() as u64);
        if size.is_none() || body.is_end_stream() {
            self.ended(body);
            return true;
        }
        false
    }

    fn ended(&mut self, body: &Answer) {
        self.end = Some(match self.expected {
            Some(n) if n.get() != self.sent => match body {
                Answer::Incoming(_) | Answer::Own(_) | Answer::Early(_) | Answer::Php(_) => {
                    Evidence::SourceFailed
                }
                _ => Evidence::Uncertain,
            },
            _ => Evidence::BodyEnded,
        });
    }

    pub(super) fn broken(&mut self, evidence: Evidence) {
        self.end = Some(evidence);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut answer = self.row.answer();
        if let Some(status) = self.head {
            answer.note(Evidence::Head(status));
        }
        if let Some(end) = self.end {
            answer.note(end);
        }
        if self.watch.connection_expired() {
            answer.note(Evidence::Uncertain);
        } else if self.watch.expired() {
            answer.note(Evidence::Limit);
        } else if self.end.is_none()
            && !self.waiting
            && self.expected.is_none_or(|n| n.get() <= self.sent)
        {
            answer.note(Evidence::Uncertain);
        }
        answer.measure(
            self.received.as_ref().map_or(0, |n| n.load(Relaxed)),
            self.sent,
            self.start.elapsed(),
        );
    }
}

/// Use the same evidence for the log even when the metrics index is off.
pub(super) fn failure(
    source: &Answer,
    error: &BoxError,
    cut: Option<Cut>,
) -> (Evidence, Option<Reason>) {
    use Evidence::{Limit, SourceFailed, Uncertain};
    use pitu_http::Error;
    use std::io::{self, ErrorKind};

    let upload = match cut {
        Some(Cut::TooLarge | Cut::TooSlow) => Limit,
        Some(Cut::Unreadable) | None => Uncertain,
    };
    if matches!(source, Answer::Incoming(_)) && error.is::<hyper::Error>() {
        if cut.is_some() {
            return (upload, None);
        }
        // hyper wraps the chunk decoder's error in a body read error.
        let invalid = error
            .source()
            .and_then(|e| e.downcast_ref::<io::Error>())
            .is_some_and(|e| matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::InvalidData));
        let reason = if invalid {
            Reason::InvalidBody
        } else {
            Reason::CutOff
        };
        return (SourceFailed, Some(reason));
    }
    match error.downcast_ref::<Error>() {
        Some(Error::Upload(_)) if matches!(source, Answer::Php(_)) => {
            (Uncertain, Some(Reason::LostUpload))
        }
        Some(Error::Upload(_) | Error::UploadLength) => (upload, None),
        Some(Error::Refused(_)) if cut.is_none() => (SourceFailed, Some(Reason::InvalidBody)),
        Some(Error::Cut | Error::Io(_)) if cut.is_none() => (SourceFailed, Some(Reason::CutOff)),
        _ => (Uncertain, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_guard_fits_one_pointer_in_the_future() {
        assert!(size_of::<Guard>() <= 64);
        assert_eq!(size_of::<Option<Box<Guard>>>(), size_of::<usize>());
    }
}
