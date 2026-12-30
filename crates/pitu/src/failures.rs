//! Why requests fail, as a few lines for the log.
//!
//! A thousand visitors who meet the same problem are one problem. So the first [`FEW`]
//! failures of a kind have a line each, and the others of that minute are counted in one.
//! [`Ledger`] decides that, without a clock or a file. It holds one entry for each site,
//! event and number of the configuration, so nothing that a visitor sends makes it grow.
//!
//! A line names the site and the numbers of the configuration, and nothing of a request.
//! A thread of its own writes the lines, so a slow disk or a journal that stands still holds
//! up nobody. All messages of a running server take this way, because one that waits for
//! the same log would hold up a reload or the end.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::io::{self, ErrorKind};
use std::mem;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::StatusCode;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::dates;
use crate::limits::lacks_files;
use crate::live::Live;

mod counts;

use counts::Counts;
pub use counts::FailureTotals;

/// So many failures of a kind have a line of their own in a minute.
const FEW: usize = 3;
const MINUTE: Duration = Duration::from_secs(60);
/// How long the end of the server waits for the last lines.
const LAST_LINES: Duration = Duration::from_secs(1);
/// So many kinds have an entry of their own, and those that no site can add. A log that takes
/// nothing keeps all of them, also those of sites that a reload removed.
const MOST_KINDS: usize = 10_000;
/// So many other messages wait for a log that takes nothing. Later ones are lost.
const MOST_MESSAGES: usize = 1_000;
/// So many of them can be there before the next one of a site is lost.
const MOST_QUOTED: usize = MOST_MESSAGES / 2;
/// So many bytes of such a message are kept.
const MOST_TEXT: usize = 4_096;

/// Why a request failed that was not the fault of its visitor.
///
/// The [guide](https://github.com/sokmo-io/pitu/blob/main/docs/configuration.md#when-a-request-fails)
/// says what to do about each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// Nothing listens on the port of the application.
    NotListening,
    /// The application did not take the connection in time.
    NotAccepted,
    /// The system refused a connection to the application for another reason.
    Unreachable,
    /// A reload gave the port or the socket to another site while the request waited.
    PortMoved,
    /// The system has no free port for this end of a connection to the application.
    NoLocalPort,
    /// The system has no file left for a connection to the application.
    NoFile,
    /// The connection was unusable before the first byte of the request.
    Unsent,
    /// The connection closed before the answer began.
    Closed,
    /// The application sent an answer that was refused without a more specific reason.
    InvalidAnswer,
    /// The HTTP client or the visitor could not use this answer.
    Refused(AnswerFault),
    /// Pitu itself could not pass the request on.
    NotSent,
    /// The application did not get the whole request in time. It did not take it, or over
    /// HTTP/2 another upload of the same visitor held this one up.
    NotRead,
    /// The application did not answer in time.
    NoAnswer,
    /// An answer ended in the middle. The visitor has its status already.
    CutOff,
    /// The body broke a framing rule after the answer began.
    InvalidBody,
    /// A PHP upload failed on disk after the answer began.
    LostUpload,
    /// Pitu has no right to read a file of the public folder.
    FileRefused,
    /// The disk did not say in time whether there is a file.
    FileSlow,
    /// A file of the public folder could not be read, for another reason.
    FileUnread,
    /// A file changed while it was sent, or could not be read any more. The visitor has
    /// its status already.
    FileCut,
    /// Every process of PHP-FPM is busy, and so many wait already that its queue is full.
    Busy,
    /// Every process of PHP-FPM is busy, and there was no turn for the request in time.
    AllBusy,
    /// A request could not get or keep a place in Pitu's PHP queue.
    QueueFull,
    /// The socket of PHP-FPM was not found.
    SocketMissing,
    /// Pitu has no right to connect to the application.
    SocketRefused,
    /// No reload found the public folder with the `index.php` of the site.
    NoProgram,
    /// The bodies and answers of slow visitors take all the memory that they may have.
    NoRoom,
    /// The disk has no space for another large body, or less than has to stay free.
    DiskFull,
    /// The large bodies of one visitor take as much of the disk as they may.
    DiskOfVisitor,
    /// The disk did not take a large body or give it back, or not in time.
    NotSaved,
    /// There are as many connections or requests as the configuration allows.
    Full,
    /// One address has as many connections as the configuration allows.
    ManyConnections,
    /// One visitor has as many open requests as the configuration allows.
    ManyRequests,
    /// A visitor of a proxy dropped too many requests.
    Dropped,
    /// All visitors on one connection of a proxy did, together.
    DroppedTogether,
    /// A trusted proxy did not say who the visitor is.
    NoVisitor,
    /// A visitor used HTTPS, and a trusted proxy asked for the page without it, across the
    /// internet.
    Exposed,
    /// Whatever has no room for an entry of its own.
    Others,
    /// The system has no file left for a new visitor.
    NoFileForVisitors,
    /// The system gives Pitu no new visitors, for another reason.
    NoVisitors,
}

/// Which part of an answer Pitu could not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnswerFault {
    /// Too many header lines, or too many bytes. hyper does not tell them apart.
    Head,
    /// The answer began but its head never ended.
    Incomplete,
    /// A buffered answer ended before its announced length.
    Short,
    /// The status line or headers are malformed.
    NotHttp,
    /// An invalid or contradictory body length.
    Length,
    /// The application switched protocols without agreement.
    Upgrade,
    /// The HTTP/1.1 engine for visitors could not write it.
    CannotSend,
}

impl Reason {
    /// Every reason.
    pub const ALL: [Self; 46] = [
        Self::NotListening,
        Self::NotAccepted,
        Self::Unreachable,
        Self::PortMoved,
        Self::NoLocalPort,
        Self::NoFile,
        Self::Unsent,
        Self::Closed,
        Self::InvalidAnswer,
        Self::Refused(AnswerFault::Head),
        Self::Refused(AnswerFault::Incomplete),
        Self::Refused(AnswerFault::Short),
        Self::Refused(AnswerFault::NotHttp),
        Self::Refused(AnswerFault::Length),
        Self::Refused(AnswerFault::Upgrade),
        Self::Refused(AnswerFault::CannotSend),
        Self::NotSent,
        Self::NotRead,
        Self::NoAnswer,
        Self::CutOff,
        Self::InvalidBody,
        Self::LostUpload,
        Self::FileRefused,
        Self::FileSlow,
        Self::FileUnread,
        Self::FileCut,
        Self::Busy,
        Self::AllBusy,
        Self::QueueFull,
        Self::SocketMissing,
        Self::SocketRefused,
        Self::NoProgram,
        Self::NoRoom,
        Self::DiskFull,
        Self::DiskOfVisitor,
        Self::NotSaved,
        Self::Full,
        Self::ManyConnections,
        Self::ManyRequests,
        Self::Dropped,
        Self::DroppedTogether,
        Self::NoVisitor,
        Self::Exposed,
        Self::Others,
        Self::NoFileForVisitors,
        Self::NoVisitors,
    ];

    /// Why a connection to an application could not be opened.
    pub fn of_dial(error: &io::Error) -> Self {
        match error.kind() {
            _ if lacks_files(error) => Self::NoFile,
            ErrorKind::ConnectionRefused => Self::NotListening,
            ErrorKind::PermissionDenied => Self::SocketRefused,
            ErrorKind::AddrNotAvailable => Self::NoLocalPort,
            ErrorKind::TimedOut => Self::NotAccepted,
            _ => Self::Unreachable,
        }
    }

    /// Why a visitor could not be accepted. One who left before that is no failure, however
    /// often it happens. Other errors only count when they stay.
    pub fn of_accept(error: &io::Error, stays: bool) -> Option<Self> {
        match error.kind() {
            _ if lacks_files(error) => Some(Self::NoFileForVisitors),
            ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset => None,
            _ => stays.then_some(Self::NoVisitors),
        }
    }

    /// Whether Pitu meets it at each try, and not once for each visitor. Linux even says
    /// that there is no file when nobody waits. So a number would say nothing.
    fn is_of_tries(self) -> bool {
        matches!(self, Self::NoFileForVisitors | Self::NoVisitors)
    }

    /// How many of a burst have a line of their own.
    fn lines(self) -> usize {
        let is_state = matches!(
            self,
            Self::AllBusy | Self::QueueFull | Self::Others | Self::NoVisitor | Self::Exposed
        );
        if is_state || self.is_of_tries() {
            1
        } else {
            FEW
        }
    }

    /// What the visitor gets, if each of them gets the same answer.
    pub fn status(self) -> Option<StatusCode> {
        match self {
            Self::NotListening
            | Self::NotAccepted
            | Self::Unreachable
            | Self::PortMoved
            | Self::NoLocalPort
            | Self::NoFile
            | Self::Unsent
            | Self::Closed
            | Self::InvalidAnswer
            | Self::Refused(_)
            | Self::NotSent
            | Self::SocketMissing
            | Self::SocketRefused
            | Self::NoProgram => Some(StatusCode::BAD_GATEWAY),
            Self::Busy
            | Self::AllBusy
            | Self::QueueFull
            | Self::NoRoom
            | Self::DiskFull
            | Self::DiskOfVisitor
            | Self::NotSaved => Some(StatusCode::SERVICE_UNAVAILABLE),
            Self::NotRead | Self::NoAnswer => Some(StatusCode::GATEWAY_TIMEOUT),
            Self::ManyRequests | Self::Dropped | Self::DroppedTogether => Some(StatusCode::TOO_MANY_REQUESTS),
            // The application answers instead of a file.
            Self::FileRefused
            | Self::FileSlow
            | Self::FileUnread
            // Most get a 503 when Pitu is full. Without a handshake there is no way to say so.
            | Self::Full
            | Self::ManyConnections
            // These requests went on.
            | Self::NoVisitor
            | Self::Exposed
            | Self::Others
            // The answer has begun.
            | Self::CutOff
            | Self::InvalidBody
            | Self::LostUpload
            | Self::FileCut
            | Self::NoFileForVisitors
            | Self::NoVisitors => None,
        }
    }

    /// `number` is the port of the application, 0 for PHP-FPM, the number of its processes, or the
    /// limit that was reached.
    #[expect(clippy::too_many_lines, reason = "one line of the log for each")]
    fn describe(self, number: u32, f: &mut Formatter<'_>) -> fmt::Result {
        let app = App(number);
        match self {
            Self::NotListening if number == 0 => {
                f.write_str("PHP-FPM does not listen on its socket")
            }
            Self::NotListening => write!(f, "the application does not listen on port {number}"),
            Self::NotAccepted => write!(f, "{app} did not take the connection in time"),
            Self::Unreachable => write!(f, "{app} cannot be reached"),
            Self::PortMoved if number == 0 => f.write_str("its socket belongs to another site now"),
            Self::PortMoved => write!(f, "its port {number} belongs to another site now"),
            Self::NoLocalPort => write!(f, "the system has no free port left to connect to {app}"),
            Self::NoFile => write!(f, "the system has no file left to connect to {app}"),
            Self::Unsent => write!(
                f,
                "Pitu could not use the connection to {app} to send the request"
            ),
            Self::Closed => write!(f, "{app} closed the connection before it answered"),
            Self::InvalidAnswer => write!(f, "Pitu refused the answer of {app}"),
            Self::Refused(fault) => app.refused(fault, f),
            Self::NotSent => write!(f, "Pitu could not pass a request on to {app}"),
            Self::NotRead => write!(f, "the request did not reach {app} in time"),
            Self::NoAnswer => {
                write!(f, "{app} did not answer in time")
            }
            Self::CutOff => write!(f, "an answer of {app} broke off in the middle"),
            Self::InvalidBody => write!(f, "{app} sent an invalid body"),
            Self::LostUpload => {
                f.write_str("Pitu could not read the request body from disk after PHP-FPM answered")
            }
            Self::FileRefused => write!(
                f,
                "Pitu has no right to read a file of the public folder, so {app} got the request"
            ),
            Self::FileSlow => write!(
                f,
                "the disk did not find a file of the public folder in time, so {app} got the \
                 request"
            ),
            Self::FileUnread => write!(
                f,
                "Pitu could not read a file of the public folder, so {app} got the request"
            ),
            Self::FileCut => f.write_str(
                "a file of the public folder changed or could not be read any more while it was \
                 sent",
            ),
            Self::Busy => f.write_str("every process of PHP-FPM is busy, and its queue is full"),
            Self::QueueFull => write!(f, "the queue for {} is full", Processes(number)),
            Self::AllBusy => write!(
                f,
                "a request waited {} seconds in the queue for {}",
                crate::turns::LONGEST_WAIT.as_secs(),
                Processes(number)
            ),
            Self::SocketMissing => f.write_str("Pitu could not find the socket of PHP-FPM"),
            Self::SocketRefused if number == 0 => {
                f.write_str("Pitu has no right to open the socket of PHP-FPM")
            }
            Self::SocketRefused => write!(f, "Pitu has no right to connect to {app}"),
            Self::NoProgram => f.write_str(
                "the socket or the public folder with its index.php cannot be used, see the last \
                 reload",
            ),
            Self::NoRoom => f.write_str(
                "slow visitors of PHP sites hold as much memory as they may, and there is no room \
                 for another body",
            ),
            Self::DiskFull => f.write_str(
                "the disk has no room for a large body. All of them may take half of what is \
                 free, one visitor a quarter, and about 1 GiB stays free",
            ),
            Self::DiskOfVisitor => f.write_str(
                "one visitor has several large bodies on the disk, and all of them may take a \
                 quarter of what is free",
            ),
            Self::NotSaved => f.write_str(
                "Pitu could not keep a large body on the disk, or not in time. If a line of the \
                 last start or reload names the folder for uploads, it says why",
            ),
            Self::Full => write!(
                f,
                "No room for another connection or request: max_connections is {number}"
            ),
            Self::ManyConnections => write!(
                f,
                "No room for another connection from one address: max_connections_per_ip is \
                 {number}. If this is a proxy, name it in trusted_proxies"
            ),
            Self::ManyRequests => write!(
                f,
                "No room for another request of one visitor: max_requests_per_ip is {number}"
            ),
            Self::Dropped => f.write_str(
                "a visitor behind a proxy dropped too many requests, so Pitu refuses new ones of \
                 this visitor for some seconds",
            ),
            Self::DroppedTogether => f.write_str(
                "the visitors on one connection of a proxy dropped too many requests together, so \
                 Pitu refuses new ones on this connection for a moment",
            ),
            Self::NoVisitor => f.write_str(
                "a trusted proxy did not say who the visitor is, so the request counts for the \
                 proxy. Compare the header in trusted_proxies with what the proxy sends",
            ),
            Self::Exposed => f.write_str(
                "visitors use HTTPS, but a trusted proxy asks for their pages over plain HTTP \
                 across the internet. Let the proxy use HTTPS to this server",
            ),
            Self::Others => f.write_str("More requests failed than the log can tell apart"),
            Self::NoFileForVisitors => f.write_str(
                "Pitu cannot accept new connections now, because it has no file descriptor left",
            ),
            Self::NoVisitors => f.write_str(
                "Pitu cannot accept new connections now, because the system gives it none",
            ),
        }
    }
}

struct Processes(u32);

impl Display for Processes {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let noun = if self.0 == 1 { "process" } else { "processes" };
        write!(f, "{} PHP {noun}", self.0)
    }
}

/// What answers the requests of a site, by its port or by 0.
struct App(u32);

impl App {
    fn refused(&self, fault: AnswerFault, f: &mut Formatter<'_>) -> fmt::Result {
        match fault {
            AnswerFault::Head => write!(f, "{self} sent too many headers, or too large ones"),
            AnswerFault::Incomplete => write!(f, "an answer of {self} broke off in the headers"),
            AnswerFault::Short => write!(f, "{self} sent less than its Content-Length"),
            AnswerFault::NotHttp => write!(f, "{self} did not send a valid HTTP answer"),
            AnswerFault::Length => {
                write!(f, "{self} sent an invalid or conflicting Content-Length")
            }
            AnswerFault::Upgrade => write!(f, "{self} tried to switch protocols without agreement"),
            AnswerFault::CannotSend => f.write_str("Pitu could not send an answer over HTTP/1.1"),
        }
    }
}

impl Display for App {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            0 => f.write_str("PHP-FPM"),
            port => write!(f, "the application on port {port}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    Failed(Reason),
    Answered,
}

/// One line for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// Seconds since 1970.
    time: u64,
    /// A failure and the next answer can come in the same second, in either order.
    order: usize,
    /// The `id` of the site, if it is about one.
    site: Option<Box<str>>,
    event: Event,
    number: u32,
    /// How many more there were, and in how many minutes.
    more: Option<(u64, u64)>,
}

impl Display for Line {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} ", dates::utc(self.time))?;
        if let Some(site) = &self.site {
            // The configuration allows no such name, and a line must stay one.
            write!(f, "Site {}: ", site.escape_debug())?;
        }
        match self.event {
            Event::Failed(reason) => {
                reason.describe(self.number, f)?;
                if let Some(status) = reason.status() {
                    write!(f, " ({})", status.as_str())?;
                }
            }
            Event::Answered => write!(f, "{} answers again", App(self.number))?,
        }
        if let Some((count, minutes)) = self.more {
            if matches!(self.event, Event::Failed(reason) if reason.is_of_tries()) {
                f.write_str(", again in the last ")?;
            } else {
                write!(f, ", and {} more in the last ", grouped(count))?;
            }
            match minutes {
                1 => f.write_str("minute")?,
                _ => write!(f, "{minutes} minutes")?,
            }
        }
        Ok(())
    }
}

/// A number with commas, such as `1,240`.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.char_indices() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// The site, the reason and the number. A reload can change the number, and a count must not
/// name the new one for what happened before.
type Kind = (Option<Box<str>>, Event, u32);

/// The failures of one kind that nobody has read about yet.
#[derive(Debug)]
struct Entry {
    /// When the current minute began.
    since: Instant,
    /// When the last one happened.
    last: Instant,
    /// How many failures had a line of their own since the burst began.
    lines: usize,
    /// The time and order of each that still waits for its line. At most [`FEW`].
    times: Vec<(u64, usize)>,
    /// The others of this minute.
    more: u64,
}

/// Decides which failures have a line of their own, and which are only counted.
#[derive(Debug, Default)]
struct Ledger {
    entries: BTreeMap<Kind, Entry>,
    /// At most [`FEW`] for each entry, reset when the writer takes the lines.
    order: usize,
    /// Shared with [`Failures`], which reads them without the lock.
    counts: Arc<Counts>,
}

impl Ledger {
    /// A request failed at `now`, which the clock on the wall shows as `time`. Returns
    /// whether there is a line to write.
    fn note(
        &mut self,
        site: Option<&str>,
        reason: Reason,
        number: u32,
        now: Instant,
        time: u64,
    ) -> bool {
        self.record(
            (site.map(Into::into), Event::Failed(reason), number),
            now,
            time,
        )
    }

    fn record(&mut self, mut kind: Kind, now: Instant, time: u64) -> bool {
        let reserved = matches!(kind.1, Event::Failed(reason) if reason.is_of_tries());
        if self.entries.len() >= MOST_KINDS && !reserved && !self.entries.contains_key(&kind) {
            if kind.1 == Event::Answered {
                return false;
            }
            kind = (None, Event::Failed(Reason::Others), 0);
        }
        let event = kind.1;
        // What the log names, with a line of its own or not.
        if let Event::Failed(reason) = event {
            self.counts.add(reason);
        }
        let entry = self.entries.entry(kind).or_insert_with(|| Entry {
            since: now,
            last: now,
            lines: 0,
            times: Vec::new(),
            more: 0,
        });
        if now.saturating_duration_since(entry.last) >= MINUTE {
            // It is news again. Lines that still wait for the disk stay, and no others join
            // them.
            entry.lines = entry.times.len();
            if entry.more == 0 {
                entry.since = now;
            }
        }
        entry.last = now;
        let limit = match event {
            Event::Failed(reason) => reason.lines(),
            Event::Answered => FEW,
        };
        if entry.lines == limit {
            entry.more = entry.more.saturating_add(1);
            return false;
        }
        entry.lines += 1;
        entry.times.push((time, self.order));
        self.order += 1;
        true
    }

    /// The lines to write now, in no special order. The count of a burst comes once a minute,
    /// and `is_end` asks for it at once. A minute without another failure ends the burst.
    fn take(&mut self, now: Instant, time: u64, is_end: bool) -> Vec<Line> {
        let mut lines = Vec::new();
        let last = mem::take(&mut self.order);
        self.entries.retain(|(site, event, number), entry| {
            let line = |(time, order), more| Line {
                time,
                order,
                site: site.clone(),
                event: *event,
                number: *number,
                more,
            };
            lines.extend(entry.times.drain(..).map(|stamp| line(stamp, None)));
            let passed = now.saturating_duration_since(entry.since);
            if passed < MINUTE && !is_end {
                return true;
            }
            entry.since = now;
            let more = mem::take(&mut entry.more);
            if more > 0 {
                // Whoever writes the lines can have been held up for longer.
                let minutes = passed.as_secs().div_ceil(60).max(1);
                lines.push(line((time, last), Some((more, minutes))));
            }
            now.saturating_duration_since(entry.last) < MINUTE && !is_end
        });
        lines
    }

    /// When to look again, if nothing happens before that.
    fn next(&self) -> Option<Instant> {
        self.entries
            .values()
            .map(|entry| entry.since + MINUTE)
            .min()
    }
}

/// PHP can run out of room while the server can still add messages. One line at the
/// first refusal covers both until the writer takes this queue.
#[derive(Debug)]
struct Gap {
    after: usize,
    count: u64,
}

impl Gap {
    fn line(&self) -> String {
        let what = if self.count == 1 {
            "log message is"
        } else {
            "log messages are"
        };
        timed(format_args!(
            "{} {what} missing because too many were waiting.",
            grouped(self.count)
        ))
    }
}

#[derive(Debug, Default)]
struct State {
    ledger: Ledger,
    /// Other messages, in their order. At most [`MOST_MESSAGES`].
    messages: Vec<String>,
    gap: Option<Gap>,
    is_over: bool,
}

/// Where the requests of all cores tell why they failed, and the server says what else
/// happens.
#[derive(Debug)]
pub struct Failures {
    state: Mutex<State>,
    news: Condvar,
    lost: crate::metrics::Counter,
    counts: Arc<Counts>,
}

impl Default for Failures {
    fn default() -> Self {
        let state = State::default();
        Self {
            counts: Arc::clone(&state.ledger.counts),
            state: Mutex::new(state),
            news: Condvar::new(),
            lost: crate::metrics::Counter::default(),
        }
    }
}

impl Failures {
    /// How often each reason happened, also without a line of its own.
    pub fn totals(&self) -> FailureTotals {
        self.counts.totals()
    }

    pub(crate) fn messages_lost(&self) -> u64 {
        self.lost.get()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request failed. `site` is the `id` of its site if that is known, and `number` the
    /// port of the application, or the limit if that was the reason.
    ///
    /// This never waits for a file. Whoever writes the lines holds the lock only to take
    /// them.
    pub fn note(&self, site: Option<&str>, reason: Reason, number: u32) {
        let has_line = {
            let (now, time) = (Instant::now(), clock());
            self.state().ledger.note(site, reason, number, now, time)
        };
        // A burst wakes nobody.
        if has_line {
            self.news.notify_one();
        }
    }

    /// Keep the mark and the line in the same order on every core.
    pub(crate) fn failed(&self, live: &Live, id: &str, port: u16, reason: Reason) {
        let mut state = self.state();
        let kind = (Some(id.into()), Event::Failed(reason), port.into());
        let has_line = state.ledger.record(kind.clone(), Instant::now(), clock());
        live.set_failed_if(id, port, true, || state.ledger.entries.contains_key(&kind));
        drop(state);
        if has_line {
            self.news.notify_one();
        }
    }

    pub(crate) fn answered(&self, live: &Live, id: &str, port: u16) {
        let mut state = self.state();
        let mut has_line = false;
        live.set_failed_if(id, port, false, || {
            let kind = (Some(id.into()), Event::Answered, port.into());
            has_line = state.ledger.record(kind.clone(), Instant::now(), clock());
            // A count needs no new line. Only a missing entry calls for another try.
            has_line || state.ledger.entries.contains_key(&kind)
        });
        drop(state);
        if has_line {
            self.news.notify_one();
        }
    }

    /// Pass on what the program of a site wrote for the log, a line for each of its lines. A
    /// site that writes a lot cannot push out the messages of the server.
    pub fn quote(&self, site: &str, text: &str) {
        let lines = text.lines().map(str::trim_end);
        let lines = lines.filter(|line| !line.is_empty());
        // Count outside the lock so a refusal can include the rest in the same gap.
        let total = lines.clone().count();
        for (index, line) in lines.enumerate() {
            if !self.quote_line(site, line, total - index) {
                break;
            }
        }
    }

    fn quote_line(&self, site: &str, line: &str, remaining: usize) -> bool {
        if self.room(MOST_QUOTED, remaining).is_none() {
            return false;
        }
        let line = line.strip_prefix("PHP message: ").unwrap_or(line);
        let time = dates::utc(clock());
        let mut message = format!("{time} Site {}: PHP wrote: ", site.escape_debug());
        for character in line.chars() {
            match character {
                '"' | '\'' | '\\' => message.push(character),
                // The end of a line or a colour of the terminal could look like another line.
                _ => message.extend(character.escape_debug()),
            }
        }
        // Another writer may have taken the last place while we formatted the line.
        self.enqueue(message, MOST_QUOTED, remaining)
    }

    /// The same, for something that is said only once. Returns whether the log keeps it. A
    /// full one has a single line for all that found no room.
    pub fn keeps(&self, site: &str, reason: Reason) -> bool {
        self.note(Some(site), reason, 0);
        let kind = (Some(site.into()), Event::Failed(reason), 0);
        self.state().ledger.entries.contains_key(&kind)
    }

    /// Write a message. This never waits for a file either. Of a long one, only the beginning
    /// is kept, where the place in the configuration is.
    pub fn say(&self, message: impl Into<String>) {
        self.enqueue(message.into(), MOST_MESSAGES, 1);
    }

    /// Record a refusal before the writer can take the queue, even at shutdown.
    fn room(&self, limit: usize, remaining: usize) -> Option<MutexGuard<'_, State>> {
        let mut state = self.state();
        let after = state.messages.len();
        if after < limit {
            return Some(state);
        }
        let gap = state.gap.get_or_insert(Gap { after, count: 0 });
        gap.count = gap.count.saturating_add(remaining as u64);
        self.lost.add(remaining as u64);
        None
    }

    fn enqueue(&self, mut message: String, limit: usize, remaining: usize) -> bool {
        if message.len() > MOST_TEXT {
            let mut ends = (0..=MOST_TEXT).rev();
            let end = ends.find(|&end| message.is_char_boundary(end));
            message = [&message[..end.unwrap_or_default()], "..."].concat();
        }
        let Some(mut state) = self.room(limit, remaining) else {
            return false;
        };
        state.messages.push(message);
        drop(state);
        self.news.notify_one();
        true
    }

    /// Hand each line to `report` until the end.
    fn write(&self, report: impl Fn(&str)) {
        let mut state = self.state();
        loop {
            let is_over = state.is_over;
            let now = Instant::now();
            let messages = mem::take(&mut state.messages);
            let gap = state.gap.take();
            let mut lines = state.ledger.take(now, clock(), is_over);
            if !messages.is_empty() || !lines.is_empty() {
                // Requests that fail wait for the lock, so the rest happens without it.
                drop(state);
                let mut messages = messages.into_iter();
                if let Some(gap) = gap {
                    for message in messages.by_ref().take(gap.after) {
                        report(&message);
                    }
                    report(&gap.line());
                }
                for message in messages {
                    report(&message);
                }
                lines.sort_by_key(|line| (line.time, line.order));
                for line in lines {
                    report(&line.to_string());
                }
                state = self.state();
            } else if is_over {
                return;
            } else {
                let next = state.ledger.next();
                state = match next.map(|next| next.saturating_duration_since(now)) {
                    Some(time) => {
                        let woken = self.news.wait_timeout(state, time);
                        woken.unwrap_or_else(PoisonError::into_inner).0
                    }
                    None => self
                        .news
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                };
            }
        }
    }

    fn end(&self) {
        self.state().is_over = true;
        self.news.notify_one();
    }
}

/// Give a server message the same UTC time as a request failure.
pub fn timed(message: impl Display) -> String {
    format!("{} {message}", dates::utc(clock()))
}

/// Seconds since 1970.
fn clock() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

/// The thread that writes the lines. It ends when this is dropped.
#[derive(Debug)]
pub struct Writer {
    failures: Arc<Failures>,
    ended: oneshot::Receiver<()>,
}

impl Writer {
    /// Hand each line to `report`, on a thread of its own.
    ///
    /// # Errors
    ///
    /// Returns an error if the thread cannot start.
    pub fn start(report: impl Fn(&str) + Send + 'static) -> io::Result<Self> {
        let failures = Arc::new(Failures::default());
        let (end, ended) = oneshot::channel();
        let own = Arc::clone(&failures);
        thread::Builder::new()
            .name("failures".into())
            .spawn(move || {
                own.write(report);
                let _ = end.send(());
            })?;
        Ok(Self { failures, ended })
    }

    /// Where to tell about failures, and what else to write.
    pub fn failures(&self) -> Arc<Failures> {
        Arc::clone(&self.failures)
    }

    /// Write what is left. A disk that takes nothing holds up the end only for a moment.
    pub async fn finish(mut self) {
        self.failures.end();
        let _ = timeout(LAST_LINES, &mut self.ended).await;
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.failures.end();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod metrics {
    use super::*;

    #[test]
    fn metrics_lost_messages_include_the_rest_of_the_quote() {
        let log = Failures::default();
        for _ in 0..499 {
            log.say("kept");
        }
        log.quote("shop", "last\n");
        assert_eq!(log.messages_lost(), 0);
        log.quote("shop", "one\r\n  \n\ntwo\nthree");
        assert_eq!(log.messages_lost(), 3);
        for _ in 0..500 {
            log.say("kept");
        }
        assert_eq!(log.messages_lost(), 3);
        log.say("lost");
        log.quote("shop", "another\n");
        for _ in 0..20 {
            log.note(None, Reason::Full, 1);
        }
        let _held = log.state();
        assert_eq!(log.messages_lost(), 5);
        assert!(log.totals().iter().any(|total| total == (Reason::Full, 20)));
    }
}
