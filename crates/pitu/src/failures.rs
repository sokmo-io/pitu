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
    /// The application closed the connection before it answered, or said something before it
    /// had the request.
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
    /// Pitu has no right to open the socket of PHP-FPM.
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

/// Which part of an HTTP answer Pitu could not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnswerFault {
    /// Too many header lines, or too many bytes. hyper does not tell them apart.
    Head,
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
    pub const ALL: [Self; 39] = [
        Self::NotListening,
        Self::NotAccepted,
        Self::Unreachable,
        Self::PortMoved,
        Self::NoLocalPort,
        Self::NoFile,
        Self::Closed,
        Self::InvalidAnswer,
        Self::Refused(AnswerFault::Head),
        Self::Refused(AnswerFault::NotHttp),
        Self::Refused(AnswerFault::Length),
        Self::Refused(AnswerFault::Upgrade),
        Self::Refused(AnswerFault::CannotSend),
        Self::NotSent,
        Self::NotRead,
        Self::NoAnswer,
        Self::CutOff,
        Self::FileRefused,
        Self::FileSlow,
        Self::FileUnread,
        Self::FileCut,
        Self::Busy,
        Self::AllBusy,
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
            Self::AllBusy | Self::Others | Self::NoVisitor | Self::Exposed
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
            | Self::Closed
            | Self::InvalidAnswer
            | Self::Refused(_)
            | Self::NotSent
            | Self::SocketRefused
            | Self::NoProgram => Some(StatusCode::BAD_GATEWAY),
            Self::Busy
            | Self::AllBusy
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
            Self::Unreachable => {
                write!(f, "{app} cannot be reached")
            }
            Self::PortMoved if number == 0 => f.write_str("its socket belongs to another site now"),
            Self::PortMoved => write!(f, "its port {number} belongs to another site now"),
            Self::NoLocalPort => write!(f, "the system has no free port left to connect to {app}"),
            Self::NoFile => write!(f, "the system has no file left to connect to {app}"),
            Self::Closed => write!(
                f,
                "{app} closed the connection before it answered, \
                 or spoke before the request"
            ),
            Self::InvalidAnswer => write!(f, "Pitu refused the answer of {app}"),
            Self::Refused(fault) => app.refused(fault, f),
            Self::NotSent => write!(f, "Pitu could not pass a request on to {app}"),
            Self::NotRead => write!(f, "the request did not reach {app} in time"),
            Self::NoAnswer => {
                write!(f, "{app} did not answer in time")
            }
            Self::CutOff => write!(f, "an answer of {app} broke off in the middle"),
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
            Self::AllBusy => {
                let (processes, are) = if number == 1 {
                    ("process", "is")
                } else {
                    ("processes", "are")
                };
                write!(
                    f,
                    "all {number} PHP {processes} {are} busy. A request had no room in the queue \
                     or waited 10 seconds"
                )
            }
            Self::SocketRefused => f.write_str("Pitu has no right to open the socket of PHP-FPM"),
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

/// What answers the requests of a site, by its port or by 0.
struct App(u32);

impl App {
    fn refused(&self, fault: AnswerFault, f: &mut Formatter<'_>) -> fmt::Result {
        match fault {
            AnswerFault::Head => write!(f, "{self} sent too many headers, or too large ones"),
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

#[derive(Debug, Default)]
struct State {
    ledger: Ledger,
    /// Other messages, in their order. At most [`MOST_MESSAGES`].
    messages: Vec<String>,
    is_over: bool,
}

/// Where the requests of all cores tell why they failed, and the server says what else
/// happens.
#[derive(Debug, Default)]
pub struct Failures {
    state: Mutex<State>,
    news: Condvar,
    lost: crate::metrics::Counter,
}

impl Failures {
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
        let mut lines = lines.filter(|line| !line.is_empty());
        while let Some(line) = lines.next() {
            if !self.quote_line(site, line) {
                self.lost.add((lines.count() as u64).saturating_add(1));
                break;
            }
        }
    }

    fn quote_line(&self, site: &str, line: &str) -> bool {
        if self.state().messages.len() >= MOST_QUOTED {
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
        self.enqueue(message, MOST_QUOTED)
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
        if !self.enqueue(message.into(), MOST_MESSAGES) {
            self.lost.add(1);
        }
    }

    fn enqueue(&self, mut message: String, limit: usize) -> bool {
        if message.len() > MOST_TEXT {
            let mut ends = (0..=MOST_TEXT).rev();
            let end = ends.find(|&end| message.is_char_boundary(end));
            message = [&message[..end.unwrap_or_default()], "..."].concat();
        }
        let mut state = self.state();
        if state.messages.len() >= limit {
            return false;
        }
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
            let mut lines = state.ledger.take(now, clock(), is_over);
            if !messages.is_empty() || !lines.is_empty() {
                // Requests that fail wait for the lock, so the rest happens without it.
                drop(state);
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
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::Reason::{Closed, Full, NoAnswer, NoFileForVisitors, NotListening};
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    /// 26 December 2026.
    const TIME: u64 = 1_798_254_845;

    fn text(lines: &[Line]) -> Vec<String> {
        let line = |line: &Line| line.to_string().split_once(' ').unwrap().1.to_owned();
        lines.iter().map(line).collect()
    }

    /// The second, the lines of single failures, and what a count says.
    type Written = (u64, usize, Option<(u64, u64)>);

    /// `(second, failures)` of one site, and what is written in which second. Somebody looks
    /// each second.
    fn written(failures: &[(u64, u64)], seconds: u64) -> Vec<Written> {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        let mut written: Vec<Written> = Vec::new();
        for second in 0..=seconds {
            let now = start + SECOND * u32::try_from(second).unwrap();
            for &(_, count) in failures.iter().filter(|(at, _)| *at == second) {
                for _ in 0..count {
                    ledger.note(Some("shop"), Closed, 8001, now, TIME + second);
                }
            }
            for line in ledger.take(now, TIME + second, false) {
                assert_eq!(line.time, TIME + second);
                match written.last_mut() {
                    Some((at, count, None)) if *at == second && line.more.is_none() => *count += 1,
                    _ => written.push((second, 1, line.more)),
                }
            }
        }
        assert!(ledger.entries.is_empty(), "something stays");
        written
    }

    #[test]
    fn a_burst_writes_a_few_lines_and_then_a_count() {
        let each_second: Vec<_> = (0..150).map(|second| (second, 10)).collect();
        for (failures, expected) in [
            (&[][..], &[][..]),
            (&[(0, 1)], &[(0, 1, None)]),
            (&[(0, 3)], &[(0, 3, None)]),
            (&[(0, 4)], &[(0, 3, None), (60, 1, Some((1, 1)))]),
            (&[(0, 1_243)], &[(0, 3, None), (60, 1, Some((1_240, 1)))]),
            // Now and then is no burst.
            (&[(0, 1), (100, 1)], &[(0, 1, None), (100, 1, None)]),
            // The last second of the minute, and the first one after it.
            (&[(0, 3), (59, 1)], &[(0, 3, None), (60, 1, Some((1, 1)))]),
            (&[(0, 3), (61, 1)], &[(0, 3, None), (61, 1, None)]),
            // While it goes on, there is one line in a minute.
            (
                &each_second,
                &[
                    (0, 3, None),
                    (60, 1, Some((607, 1))),
                    (120, 1, Some((600, 1))),
                    (180, 1, Some((290, 1))),
                ],
            ),
            // A minute without a failure, and it is news again.
            (
                &[(0, 5), (130, 5)],
                &[
                    (0, 3, None),
                    (60, 1, Some((2, 1))),
                    (130, 3, None),
                    (190, 1, Some((2, 1))),
                ],
            ),
            // Also if the count came in that minute.
            (
                &[(0, 4), (70, 4)],
                &[
                    (0, 3, None),
                    (60, 1, Some((1, 1))),
                    (70, 3, None),
                    (130, 1, Some((1, 1))),
                ],
            ),
            // Three lines, and no quiet minute after the last of them.
            (
                &[(0, 1), (30, 1), (59, 1), (61, 3)],
                &[
                    (0, 1, None),
                    (30, 1, None),
                    (59, 1, None),
                    (120, 1, Some((3, 1))),
                ],
            ),
            // One second less is still the same burst.
            (
                &[(0, 4), (30, 1), (89, 1)],
                &[(0, 3, None), (60, 1, Some((2, 1))), (120, 1, Some((1, 1)))],
            ),
        ] {
            assert_eq!(written(failures, 400), expected, "{failures:?}");
        }
    }

    #[test]
    fn an_application_that_comes_and_goes_every_second_obeys_the_same_limit() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        let failure = "Site shop: the application does not listen on port 8001 (502)";
        let recovery = "Site shop: the application on port 8001 answers again";
        for second in 0..60 {
            let now = start + SECOND * second;
            let time = TIME + u64::from(second);
            ledger.note(Some("shop"), NotListening, 8001, now, time);
            ledger.record((Some("shop".into()), Event::Answered, 8001), now, time);
            let lines = text(&ledger.take(now, time, false));
            if second < 3 {
                assert_eq!(lines, [failure, recovery]);
            } else {
                assert!(lines.is_empty(), "{second}: {lines:?}");
            }
        }
        assert_eq!(
            text(&ledger.take(start + MINUTE, TIME + 60, false)),
            [
                format!("{failure}, and 57 more in the last minute"),
                format!("{recovery}, and 57 more in the last minute"),
            ]
        );
    }

    #[test]
    fn each_site_and_each_reason_has_its_own_lines() {
        let now = Instant::now();
        let mut ledger = Ledger::default();
        for _ in 0..100 {
            for site in ["blog", "shop"] {
                for reason in [NotListening, NoAnswer] {
                    ledger.note(Some(site), reason, 8001, now, TIME);
                }
            }
            ledger.note(None, Full, 97, now, TIME);
            ledger.note(None, NoFileForVisitors, 0, now, TIME);
        }
        assert_eq!(ledger.take(now, TIME, false).len(), 5 * FEW + 1);
        assert_eq!(ledger.take(now, TIME, false), []);
        let end = text(&ledger.take(now, TIME, true));
        assert_eq!(
            end,
            [
                "No room for another connection or request: max_connections is 97, \
                 and 97 more in the last minute",
                "Pitu cannot accept new connections now, because it has no file descriptor left, \
                 again in the last minute",
                "Site blog: the application does not listen on port 8001 (502), \
                 and 97 more in the last minute",
                "Site blog: the application on port 8001 did not answer in time (504), \
                 and 97 more in the last minute",
                "Site shop: the application does not listen on port 8001 (502), \
                 and 97 more in the last minute",
                "Site shop: the application on port 8001 did not answer in time (504), \
                 and 97 more in the last minute",
            ]
        );
    }

    #[test]
    fn a_count_names_the_port_that_failed_and_not_the_one_after_a_reload() {
        let now = Instant::now();
        let mut ledger = Ledger::default();
        for (port, count) in [(8001, 103), (8002, 1)] {
            for _ in 0..count {
                ledger.note(Some("shop"), NotListening, port, now, TIME);
            }
        }
        let on = |port| format!("Site shop: the application does not listen on port {port} (502)");
        let (old, new) = (on(8001), on(8002));
        let count = format!("{old}, and 100 more in the last minute");
        let lines = text(&ledger.take(now, TIME, true));
        assert_eq!(lines, [&old[..], &old, &old, &count, &new]);
    }

    /// Nobody takes the lines for ten minutes.
    #[test]
    fn a_disk_that_takes_nothing_makes_the_ledger_no_larger() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        for second in 0..600 {
            for _ in 0..100 {
                let now = start + SECOND * second;
                let time = TIME + u64::from(second);
                let has_line = ledger.note(Some("shop"), Closed, 8001, now, time);
                assert_eq!(has_line, time == TIME && has_line);
            }
        }
        assert_eq!(ledger.entries.len(), 1);
        let entry = ledger.entries.values().next().unwrap();
        assert_eq!(entry.times.len(), FEW);
        let lines = ledger.take(start + SECOND * 600, TIME + 600, false);
        assert_eq!(lines.len(), FEW + 1);
        let last = text(&lines).pop().unwrap();
        assert!(
            last.ends_with(", and 59,997 more in the last 10 minutes"),
            "{last}"
        );
    }

    #[test]
    fn a_count_that_comes_late_says_how_far_back_it_goes() {
        for (seconds, expected) in [
            (60, "minute"),
            (61, "2 minutes"),
            (115, "2 minutes"),
            (120, "2 minutes"),
            (121, "3 minutes"),
        ] {
            let start = Instant::now();
            let mut ledger = Ledger::default();
            for _ in 0..=FEW {
                ledger.note(Some("shop"), Closed, 8001, start, TIME);
            }
            let lines = text(&ledger.take(start + SECOND * seconds, TIME, false));
            let end = format!(", and 1 more in the last {expected}");
            assert!(lines[FEW].ends_with(&end), "{seconds}: {lines:?}");
        }
    }

    #[tokio::test]
    async fn whoever_says_something_once_hears_whether_the_log_keeps_it() {
        let (writer, allow, lines) = held();
        let failures = writer.failures();
        assert!(failures.keeps("first", Reason::Exposed));
        for number in 1..MOST_KINDS {
            failures.note(Some(&format!("s{number}")), Closed, 8001);
        }
        assert!(!failures.keeps("shop", Reason::Exposed), "there is no room");
        assert!(
            failures.keeps("first", Reason::Exposed),
            "it is still there"
        );
        drop(allow);
        writer.finish().await;
        let lines: Vec<_> = lines.iter().collect();
        let of = |site: &str| lines.iter().filter(|line| line.contains(site)).count();
        assert_eq!((of("Site shop:"), of("More requests failed")), (0, 1));
    }

    /// Nobody takes the lines, and each reload has other sites.
    #[test]
    fn sites_that_come_and_go_make_the_ledger_no_larger() {
        let now = Instant::now();
        let mut ledger = Ledger::default();
        for number in 0..MOST_KINDS + 500 {
            for _ in 0..2 {
                ledger.note(Some(&format!("s{number}")), Closed, 8001, now, TIME);
            }
        }
        assert_eq!(ledger.entries.len(), MOST_KINDS + 1);
        // Those that are there go on.
        ledger.note(Some("s7"), Closed, 8001, now, TIME);
        let lines = text(&ledger.take(now, TIME, true));
        let of_seven = lines.iter().filter(|line| line.starts_with("Site s7:"));
        assert_eq!(of_seven.count(), 3);
        let others: Vec<_> = lines.iter().filter(|l| !l.starts_with("Site ")).collect();
        let other = "More requests failed than the log can tell apart";
        assert_eq!(
            others,
            [other, &format!("{other}, and 999 more in the last minute")]
        );
        // There is room again.
        ledger.note(Some("new"), Closed, 8001, now, TIME);
        assert!(text(&ledger.take(now, TIME, false))[0].starts_with("Site new:"));
    }

    #[test]
    fn a_recovery_retries_only_if_the_ledger_could_not_keep_it() {
        let config = "[[sites]]\nid = 'shop'\nhost = 'example.com'\nport = 8001\n";
        let back = "Site shop: the application on port 8001 answers again";
        for (previous, expected, later) in [
            (0, &[][..], &[back][..]),
            (1, &[None, None], &[]),
            (FEW, &[None, None, None, Some(1)], &[]),
        ] {
            let live = Live::new(crate::config::Config::parse(config).unwrap()).unwrap();
            let failures = Failures::default();
            let answer = || failures.answered(&live, "shop", 8001);
            for _ in 0..previous {
                failures.failed(&live, "shop", 8001, NotListening);
                answer();
            }
            failures.failed(&live, "shop", 8001, NotListening);
            let used = failures.state().ledger.entries.len();
            for number in used..MOST_KINDS {
                failures.note(Some(&format!("s{number}")), Closed, 8001);
            }
            answer();
            let now = Instant::now() + MINUTE;
            let first = failures.state().ledger.take(now, TIME, false);
            let recoveries: Vec<_> = first
                .iter()
                .filter(|line| line.event == Event::Answered)
                .map(|line| line.more.map(|(count, _)| count))
                .collect();
            assert_eq!(recoveries, expected, "{previous} previous recoveries");
            answer();
            answer();
            let lines = failures.state().ledger.take(now, TIME, true);
            assert_eq!(text(&lines), later, "{previous} previous recoveries");
        }
    }

    /// They are tries of Pitu and no requests, and say what is wrong.
    #[test]
    fn a_full_ledger_still_says_that_nobody_can_be_accepted() {
        let now = Instant::now();
        for reason in [NoFileForVisitors, Reason::NoVisitors] {
            let mut ledger = Ledger::default();
            for number in 0..MOST_KINDS {
                ledger.note(Some(&format!("s{number}")), Closed, 8001, now, TIME);
            }
            for _ in 0..5 {
                ledger.note(None, reason, 0, now, TIME);
            }
            let mut lines = ledger.take(now, TIME, true);
            lines.retain(|line| line.site.is_none());
            let found: Vec<_> = lines.iter().map(|line| (line.event, line.more)).collect();
            assert_eq!(
                found,
                [
                    (Event::Failed(reason), None),
                    (Event::Failed(reason), Some((4, 1)))
                ]
            );
        }
    }

    /// Many sites failed together, and all of them work again.
    #[test]
    fn a_burst_that_is_over_leaves_its_place_with_its_count() {
        let start = Instant::now();
        for (last, stays) in [(0, false), (1, true), (59, true)] {
            let mut ledger = Ledger::default();
            for number in 0..MOST_KINDS {
                let site = format!("s{number}");
                for _ in 0..FEW {
                    ledger.note(Some(&site), Closed, 8001, start, TIME);
                }
                ledger.note(Some(&site), Closed, 8001, start + SECOND * last, TIME);
            }
            let lines = ledger.take(start + MINUTE, TIME, false);
            assert_eq!(lines.len(), MOST_KINDS * (FEW + 1));
            assert_eq!(ledger.entries.is_empty(), !stays, "{last}");
            ledger.note(Some("new"), Closed, 8001, start + SECOND * 61, TIME);
            let lines = text(&ledger.take(start + SECOND * 61, TIME, false));
            assert_eq!(lines[0].starts_with("Site new:"), !stays, "{lines:?}");
        }
    }

    /// A mistake in the configuration can quote a value as long as the file.
    #[test]
    fn a_long_message_keeps_its_beginning() {
        let place = "/etc/pitu.toml:3: ";
        for (value, kept) in [
            ("a".repeat(MOST_TEXT - place.len()), None),
            ("a".repeat(MOST_TEXT - place.len() + 1), Some(MOST_TEXT)),
            ("a".repeat(1 << 20), Some(MOST_TEXT)),
            // Two bytes each, so that the limit is between two of them, or inside of one.
            ("\u{e9}".repeat(MOST_TEXT), Some(MOST_TEXT)),
            (
                format!("a{}", "\u{e9}".repeat(MOST_TEXT)),
                Some(MOST_TEXT - 1),
            ),
        ] {
            let failures = Failures::default();
            let message = format!("{place}{value}");
            failures.say(message.clone());
            let state = failures.state();
            let found = &state.messages[0];
            let expected = kept.map_or(message.clone(), |kept| format!("{}...", &message[..kept]));
            assert!(*found == expected, "{} bytes for {kept:?}", found.len());
            // Nor does it keep the memory of the rest.
            assert!(found.capacity() < 2 * MOST_TEXT, "{}", found.capacity());
        }
    }

    /// Each of them is the first one after a quiet time.
    #[test]
    fn a_disk_that_takes_nothing_gets_no_more_than_a_few_lines_later() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        for hour in 0..10 {
            ledger.note(Some("shop"), Closed, 8001, start + MINUTE * 60 * hour, TIME);
        }
        let lines = text(&ledger.take(start + MINUTE * 600, TIME, false));
        assert_eq!(lines.len(), FEW + 1);
        assert!(
            lines[FEW].contains(", and 7 more in the last "),
            "{lines:?}"
        );
    }

    #[test]
    fn somebody_looks_again_when_the_first_minute_ends() {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        assert_eq!(ledger.next(), None);
        ledger.note(Some("b"), Closed, 1, start, TIME);
        ledger.note(Some("a"), Closed, 1, start + SECOND * 5, TIME + 5);
        assert_eq!(ledger.next(), Some(start + MINUTE));
        ledger.take(start + MINUTE, TIME + 60, false);
        assert_eq!(ledger.next(), Some(start + SECOND * 65));
        // A clock that stands behind the start of a minute ends nothing.
        ledger.take(start, TIME, false);
        assert_eq!(ledger.next(), Some(start + SECOND * 65));
    }

    #[test]
    fn each_reason_is_one_line_that_says_what_the_visitor_got() {
        let mut seen = Vec::new();
        for reason in Reason::ALL {
            for site in [None, Some("shop"), Some("a\r\nb\u{2028}c\u{1b}[31m\0")] {
                for more in [None, Some((1_234_567, 1)), Some((1_234_567, 2))] {
                    let line = Line {
                        time: TIME,
                        order: 0,
                        site: site.map(Into::into),
                        event: Event::Failed(reason),
                        number: 8001,
                        more,
                    };
                    let line = line.to_string();
                    assert!(line.starts_with("2026-12-26T03:14:05Z "), "{line}");
                    let is_plain = |c: char| c == ' ' || c.is_ascii_graphic();
                    assert!(line.chars().all(is_plain), "{line:?}");
                    let status = reason
                        .status()
                        .map(|status| format!("({})", status.as_str()));
                    assert!(status.is_none_or(|status| line.contains(&status)), "{line}");
                    assert!(!seen.contains(&line), "{line}");
                    seen.push(line);
                }
            }
        }
    }

    #[test]
    fn a_line_as_a_person_reads_it() {
        let line = |site: Option<&str>, reason, number, more| {
            let site = site.map(Into::into);
            let time = TIME;
            Line {
                time,
                order: 0,
                site,
                event: Event::Failed(reason),
                number,
                more,
            }
            .to_string()
        };
        assert_eq!(
            line(Some("shop"), NotListening, 8001, Some((1_240, 1))),
            "2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502), \
             and 1,240 more in the last minute"
        );
        assert_eq!(
            line(None, NoFileForVisitors, 0, None),
            "2026-12-26T03:14:05Z Pitu cannot accept new connections now, \
             because it has no file descriptor left"
        );
        for (number, expected) in [(0, "0"), (999, "999"), (1_000, "1,000")] {
            assert_eq!(grouped(number), expected);
        }
        assert_eq!(grouped(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[test]
    fn errors_of_the_system_have_their_reason() {
        let numbered = io::Error::from_raw_os_error;
        for (error, dial, once, stays) in [
            (
                ErrorKind::ConnectionRefused.into(),
                Reason::NotListening,
                None,
                Some(Reason::NoVisitors),
            ),
            (
                ErrorKind::AddrNotAvailable.into(),
                Reason::NoLocalPort,
                None,
                Some(Reason::NoVisitors),
            ),
            (
                ErrorKind::TimedOut.into(),
                Reason::NotAccepted,
                None,
                Some(Reason::NoVisitors),
            ),
            // The visitor left before anybody took the connection, however often that is.
            (
                ErrorKind::ConnectionAborted.into(),
                Reason::Unreachable,
                None,
                None,
            ),
            (
                ErrorKind::ConnectionReset.into(),
                Reason::Unreachable,
                None,
                None,
            ),
            (
                numbered(23),
                Reason::NoFile,
                Some(NoFileForVisitors),
                Some(NoFileForVisitors),
            ),
            (
                numbered(24),
                Reason::NoFile,
                Some(NoFileForVisitors),
                Some(NoFileForVisitors),
            ),
        ] {
            assert_eq!(Reason::of_dial(&error), dial, "{error}");
            assert_eq!(Reason::of_accept(&error, false), once, "{error}");
            assert_eq!(Reason::of_accept(&error, true), stays, "{error}");
        }
    }

    /// A writer whose disk takes a line only when the test says so.
    fn held() -> (Writer, std::sync::mpsc::Sender<()>, Receiver<String>) {
        let (allow, allowed) = channel();
        let (written, lines) = channel();
        let writer = Writer::start(move |line| {
            let _ = allowed.recv();
            let _ = written.send(line.to_owned());
        });
        (writer.unwrap(), allow, lines)
    }

    #[tokio::test]
    async fn a_disk_that_takes_nothing_holds_up_no_request_and_no_end() {
        let (writer, allow, lines) = held();
        let failures = writer.failures();
        let start = Instant::now();
        // The writer waits for the disk with the first line.
        for _ in 0..100_000 {
            failures.note(Some("shop"), Closed, 8001);
        }
        assert_eq!(failures.state().ledger.entries.len(), 1);
        writer.finish().await;
        assert!(start.elapsed() < SECOND * 20, "{:?}", start.elapsed());
        assert!(lines.try_recv().is_err());
        // The disk is back, and nothing is lost.
        drop(allow);
        let lines: Vec<_> = lines.iter().collect();
        assert_eq!(lines.len(), FEW + 1);
        assert!(lines[FEW].contains("and 99,997 more"), "{lines:?}");
    }

    /// Let the writer wait for the disk with a first message. Otherwise it could take some of
    /// the others while they are added.
    fn say_the_first(failures: &Failures) {
        failures.say("0".to_owned());
        let start = Instant::now();
        while !failures.state().messages.is_empty() {
            assert!(start.elapsed() < SECOND * 20, "nobody takes the first one");
            std::thread::yield_now();
        }
    }

    #[tokio::test]
    async fn messages_keep_their_order_and_wait_in_a_list_that_ends() {
        let (writer, allow, lines) = held();
        let failures = writer.failures();
        say_the_first(&failures);
        for number in 1..=2 * MOST_MESSAGES {
            failures.say(number.to_string());
        }
        assert_eq!(failures.state().messages.len(), MOST_MESSAGES);
        drop(allow);
        writer.finish().await;
        // The end waits only a moment for a slow disk, and the writer goes on after that.
        let written = std::iter::from_fn(|| lines.recv_timeout(SECOND * 20).ok());
        let written: Vec<usize> = written.map(|line| line.parse().unwrap()).collect();
        assert_eq!(written, Vec::from_iter(0..=MOST_MESSAGES));
    }

    #[tokio::test]
    async fn a_site_that_writes_a_lot_pushes_out_no_message_of_the_server() {
        let (writer, allow, lines) = held();
        let failures = writer.failures();
        say_the_first(&failures);
        failures.quote(
            "shop",
            "PHP message: App\\Shop: \"no\u{e9}l\" \u{1b}[31m\u{2028}.\r\n\n  b",
        );
        for _ in 0..MOST_MESSAGES {
            failures.quote("shop", "x\ny\nz");
        }
        assert_eq!(failures.state().messages.len(), MOST_QUOTED);
        failures.say("the server".to_owned());
        drop(allow);
        writer.finish().await;
        let lines = std::iter::from_fn(|| lines.recv_timeout(SECOND * 20).ok());
        let lines: Vec<_> = lines.collect();
        assert_eq!(lines.len(), 1 + MOST_QUOTED + 1);
        for (line, end) in [
            (
                &lines[1],
                "Site shop: PHP wrote: App\\Shop: \"no\u{e9}l\" \\u{1b}[31m\\u{2028}.",
            ),
            (&lines[2], "Site shop: PHP wrote:   b"),
            (&lines[1 + MOST_QUOTED], "the server"),
        ] {
            assert!(line.ends_with(end), "{line}");
        }
    }

    #[test]
    fn php_has_no_port_in_any_line() {
        for reason in Reason::ALL {
            let line = Line {
                time: TIME,
                order: 0,
                site: Some("shop".into()),
                event: Event::Failed(reason),
                number: 0,
                more: None,
            };
            let line = line.to_string();
            let is_of_app = line.contains("the application on port");
            assert!(!is_of_app && !line.contains("  "), "{line}");
        }
    }

    #[test]
    fn a_slow_writer_keeps_the_order_of_failures_and_answers_in_one_second() {
        let failures = Failures::default();
        let now = Instant::now();
        for _ in 0..2 {
            let mut state = failures.state();
            state
                .ledger
                .note(Some("shop"), NotListening, 8001, now, TIME);
            state
                .ledger
                .record((Some("shop".into()), Event::Answered, 8001), now, TIME);
        }
        failures.end();
        let (send, receive) = channel();
        failures.write(|line| send.send(line.to_owned()).unwrap());
        let lines: Vec<_> = receive.try_iter().collect();
        let failed =
            "2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502)";
        let back = "2026-12-26T03:14:05Z Site shop: the application on port 8001 answers again";
        assert_eq!(lines, [failed, back, failed, back]);
    }

    /// The ledger has them in the order of the sites.
    #[tokio::test]
    async fn lines_are_written_in_the_order_of_their_time() {
        let (writer, allow, lines) = held();
        for (site, time) in [("shop", TIME), ("blog", TIME + 1), ("app", TIME + 2)] {
            let failures = writer.failures();
            let mut state = failures.state();
            state
                .ledger
                .note(Some(site), Closed, 8001, Instant::now(), time);
        }
        drop(allow);
        writer.finish().await;
        let lines: Vec<_> = lines.try_iter().collect();
        let sites = lines.iter().map(|line| line.split(' ').nth(2).unwrap());
        assert_eq!(sites.collect::<Vec<_>>(), ["shop:", "blog:", "app:"]);
    }

    #[tokio::test]
    async fn the_end_writes_what_was_only_counted() {
        let (writer, allow, lines) = held();
        drop(allow);
        for _ in 0..5 {
            writer.failures().note(Some("shop"), Closed, 8001);
        }
        writer.finish().await;
        let lines: Vec<_> = lines.try_iter().collect();
        assert_eq!(lines.len(), FEW + 1);
        assert!(
            lines[FEW].ends_with(", and 2 more in the last minute"),
            "{lines:?}"
        );
    }
}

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
    }
}
