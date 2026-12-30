//! How often each reason happened, as in RFC 0013.

use super::Reason;
use crate::metrics::Counter;

impl Reason {
    /// The value of the label `reason` of `pitu_failures_total`. Whoever watches the numbers
    /// has these names in rules of their own, so they stay as they are.
    pub fn label(self) -> &'static str {
        use super::AnswerFault;
        match self {
            Self::NotListening => "not_listening",
            Self::NotAccepted => "not_accepted",
            Self::Unreachable => "unreachable",
            Self::PortMoved => "port_moved",
            Self::NoLocalPort => "no_local_port",
            Self::NoFile => "no_file",
            Self::Unsent => "unsent",
            Self::Closed => "closed",
            Self::InvalidAnswer => "invalid_answer",
            Self::Refused(AnswerFault::Head) => "headers_too_large",
            Self::Refused(AnswerFault::Incomplete) => "headers_cut_off",
            Self::Refused(AnswerFault::Short) => "answer_too_short",
            Self::Refused(AnswerFault::NotHttp) => "not_http",
            Self::Refused(AnswerFault::Length) => "invalid_length",
            Self::Refused(AnswerFault::Upgrade) => "unasked_upgrade",
            Self::Refused(AnswerFault::CannotSend) => "cannot_send",
            Self::NotSent => "not_sent",
            Self::NotRead => "not_read",
            Self::NoAnswer => "no_answer",
            Self::CutOff => "answer_cut_off",
            Self::InvalidBody => "invalid_body",
            Self::LostUpload => "upload_lost",
            Self::FileRefused => "file_refused",
            Self::FileSlow => "file_slow",
            Self::FileUnread => "file_unread",
            Self::FileCut => "file_cut_off",
            Self::Busy => "php_backlog_full",
            Self::AllBusy => "queue_timeout",
            Self::QueueFull => "queue_full",
            Self::SocketMissing => "socket_missing",
            Self::SocketRefused => "connect_not_allowed",
            Self::NoProgram => "php_unusable",
            Self::NoRoom => "body_memory_full",
            Self::DiskFull => "disk_full",
            Self::DiskOfVisitor => "visitor_disk_full",
            Self::NotSaved => "body_not_saved",
            Self::Full => "server_full",
            Self::ManyConnections => "too_many_connections",
            Self::ManyRequests => "too_many_requests",
            Self::Dropped => "visitor_dropped_requests",
            Self::DroppedTogether => "connection_dropped_requests",
            Self::NoVisitor => "proxy_names_no_visitor",
            Self::Exposed => "proxy_without_https",
            Self::Others => "others",
            Self::NoFileForVisitors => "no_file_for_visitors",
            Self::NoVisitors => "no_visitors",
        }
    }

    /// Its place in [`Reason::ALL`], which has the order of the type.
    fn slot(self) -> Option<usize> {
        Self::ALL.binary_search(&self).ok()
    }
}

/// One number for each reason, so nothing that a visitor sends adds another. Whoever reads
/// them does not wait for the log.
#[derive(Debug)]
pub(super) struct Counts([Counter; Reason::ALL.len()]);

impl Default for Counts {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Counter::default()))
    }
}

impl Counts {
    pub(super) fn add(&self, reason: Reason) {
        if let Some(slot) = reason.slot() {
            self.0[slot].add(1);
        }
    }

    pub(super) fn totals(&self) -> FailureTotals {
        FailureTotals(self.0.each_ref().map(Counter::get))
    }
}

/// How often each reason happened since the server started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureTotals([u64; Reason::ALL.len()]);

impl Default for FailureTotals {
    fn default() -> Self {
        Self([0; Reason::ALL.len()])
    }
}

impl FailureTotals {
    /// Every reason with its number, also those that never happened.
    pub fn iter(&self) -> impl Iterator<Item = (Reason, u64)> + '_ {
        Reason::ALL.into_iter().zip(self.0)
    }
}
