//! Decisions about time and size, without a clock, a socket or the engine.
//!
//! The caller passes the time in, so a test can try any order of events.

mod shared;

pub(crate) use shared::Shared;

use std::io::{self, ErrorKind};
use std::time::Duration;

use pitu_http::patience::{Patience, SOCKET_PATIENCE};
use tokio::time::Instant;

use crate::config::Server;

/// Lowest speed of a request body in bytes per second.
///
/// This is not a setting. Someone on a very slow line is still faster, and a
/// client that sends a byte now and then only keeps a connection busy.
pub const LOWEST_RATE: u64 = 500;
/// How long a request body may stand still before its speed matters.
pub const RATE_GRACE: Duration = Duration::from_secs(20);
/// How often to look whether a [`Hold`] is over, at the most. So an upload can end this
/// much too late, but never too early.
const HOLD_CHECK: Duration = Duration::from_secs(1);
/// A shorter hold is no excuse for a visitor who sends nothing, except when it was most
/// of the time.
pub const LONG_HOLD: Duration = Duration::from_secs(1);
/// Pause between two attempts to reach an application that restarts.
pub const RETRY_PAUSE: Duration = Duration::from_millis(250);
/// How many requests of one site may wait for its application at once.
pub const MAX_WAITING: usize = 1_000;
/// How long Pitu reads on after it refused a body. Closing at once would
/// destroy the answer before a client that is still sending could read it.
pub const LINGER: Duration = Duration::from_secs(5);

/// How long a connection is quiet before it gives up the memory of the engine.
///
/// Many clients that arrive together hold that memory at the same time, and the
/// allocator keeps the holes that they leave. So this is short. Shorter still would
/// start the engine again for most requests of a client that asks all the time.
pub const REST: Duration = Duration::from_millis(250);

/// Whether a request body arrives fast enough.
///
/// Only time in which Pitu waits for the client counts, so an application that
/// reads slowly is not held against it. Waiting uses up credit and bytes earn
/// it back. The credit never grows, so a fast start does not pay for a later
/// standstill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    credit: Duration,
    /// Credit before waits that a later part on another stream may still cover.
    before: Option<(Instant, Duration)>,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            credit: RATE_GRACE,
            before: None,
        }
    }
}

impl Pace {
    /// How much longer Pitu may wait for the next bytes.
    pub fn credit(&self) -> Duration {
        self.credit
    }

    /// Account for bytes that arrived after a wait.
    pub fn arrived(&mut self, waited: Duration, bytes: usize) {
        // A shared payment must never refund time spent reading ahead.
        self.before = None;
        let earned = Self::earned(bytes);
        let credit = self.credit.saturating_sub(waited).saturating_add(earned);
        self.credit = credit.min(RATE_GRACE);
    }

    fn earned(bytes: usize) -> Duration {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        Duration::from_micros(bytes.saturating_mul(1_000_000 / LOWEST_RATE))
    }
}

/// The clock for the pace of uploads that share the window of one HTTP/2 connection.
///
/// It stands still while that window is used up. Then no visitor may send, and the
/// uploads that wait are not slow. Time that passed before stays counted.
///
/// The one for single answers only runs [slower](Self::slower).
#[derive(Debug, Clone, Copy, Default)]
pub struct Hold {
    /// How far this clock is behind.
    behind: Duration,
    /// Since when it is held.
    since: Option<Instant>,
    /// How many times slower it runs while it is held, or `None` if it stands still.
    slower: Option<u32>,
}

impl Hold {
    /// A clock that goes on while it is held, so many times slower.
    pub fn slower(by: u32) -> Self {
        Self {
            slower: Some(by),
            ..Self::default()
        }
    }

    /// Hold the clock or let it go on.
    pub fn set(&mut self, now: Instant, is_held: bool) {
        match self.since {
            None if is_held => self.since = Some(now),
            Some(_) if !is_held => {
                self.behind = self.behind(now);
                self.since = None;
            }
            _ => {}
        }
    }

    fn behind(&self, now: Instant) -> Duration {
        let held = self.since.map(|since| now.saturating_duration_since(since));
        let held = held.unwrap_or_default();
        let shown = self.slower.map_or(Duration::ZERO, |by| held / by);
        self.behind + held.saturating_sub(shown)
    }

    /// What this clock shows.
    pub fn read(&self, now: Instant) -> Instant {
        now.checked_sub(self.behind(now)).unwrap_or(now)
    }

    /// When this clock can show `end` at the earliest. While it stands still, that is
    /// always later than `now`.
    pub fn reaches(&self, now: Instant, end: Instant) -> Instant {
        let at = end + self.behind(now);
        if self.since.is_none() {
            return at;
        }
        // The hold can end at any moment, so somebody has to look before the clock is there.
        let check = now + HOLD_CHECK;
        let left = at.saturating_duration_since(now);
        let slowly = self.slower.map(|by| now + left.saturating_mul(by));
        at.max(slowly.map_or(check, |slowly| slowly.min(check)))
    }
}

/// How long to pause before the next attempt to connect, or `None` when the
/// time is up. The last pause is shorter, so that the wait ends on time.
///
/// The first pause depends on the request's place in the queue. Requests that
/// started to wait together would otherwise all connect in the same moment. An
/// application that just came back has a short queue for new connections, and
/// some systems reset those that do not fit.
pub fn retry_pause(waited: Duration, limit: Duration, place: usize) -> Option<Duration> {
    let left = limit.checked_sub(waited).filter(|left| !left.is_zero())?;
    let pause = if waited.is_zero() {
        // 157 shares no factor with 250, so 250 places get 250 different times.
        let spread = u64::try_from(place % 250).unwrap_or(0) * 157 % 250;
        Duration::from_millis(spread + 1)
    } else {
        RETRY_PAUSE
    };
    Some(left.min(pause))
}

/// Whether a failed attempt to connect can succeed a little later: the
/// application restarts, or every local port is in use for a moment.
pub fn passes(failure: ErrorKind) -> bool {
    matches!(
        failure,
        ErrorKind::ConnectionRefused | ErrorKind::AddrNotAvailable
    )
}

/// Whether the system let this process, or all of them, open no more files. Linux and
/// macOS have the same numbers for that, and the standard library has no name for it.
pub fn lacks_files(failure: &io::Error) -> bool {
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    matches!(failure.raw_os_error(), Some(ENFILE | EMFILE))
}

/// Failed accepts in a row that can each be the fault of one connection.
const FEW_FAILURES: u32 = 8;

/// Whether to wait before the next accept, after so many failures in a row.
///
/// Some systems report the error of a connection that is gone already, and nobody else has
/// to wait for that. An error of the system, such as too many open files, comes back each
/// time, and without a pause it would keep a whole core busy.
pub fn accept_waits(failures: u32) -> bool {
    failures > FEW_FAILURES
}

/// The shortest time between two looks at an upload that goes on after its answer.
const LEAST_LOOK: Duration = Duration::from_secs(1);

/// What a client connection is doing, and since when.
#[derive(Debug)]
pub struct Activity {
    phase: Phase,
    since: Instant,
    header: Duration,
    idle: Duration,
    last: Last,
    /// Part of the current request body has not arrived.
    body_open: bool,
    /// Somebody passes that body on, and it has limits of its own.
    uploading: bool,
    /// The number of the current request. An upload can end when another one is there.
    request: u32,
    next: Next,
    /// The client does not take the bytes that are ready for it.
    blocked: bool,
    /// The time that it had for them.
    patience: Patience,
    /// The most that it gets, or none if only the limits above count.
    longest: Option<Duration>,
}

/// The last response.
#[derive(Debug)]
struct Last {
    /// The limit on time without a byte.
    stream: Duration,
    /// It went out as a whole.
    complete: bool,
    /// No application had to work for it.
    refused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No request, not even a part of one.
    Idle,
    /// A part of the request line and headers arrived.
    Head,
    /// The request is with Pitu or the application, which have their own limits.
    Asked,
    /// A response body is open.
    Answering,
    /// The application sent all of the response, and the engine keeps what did not leave.
    Leaving,
    /// The response is over, and its request body still passes.
    Uploading,
    /// Pitu reads and ignores what the client still sends.
    Lingering,
}

/// The start of a head, which can come while the request before it is still open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Nothing of it arrived.
    Missing,
    /// It began, and `header` is still the limit of an earlier one.
    New,
    /// It began, and `header` is its limit.
    Limited,
}

impl Activity {
    /// A connection that was just accepted.
    pub fn new(now: Instant, server: &Server) -> Self {
        let mut activity = Self {
            phase: Phase::Idle,
            since: now,
            header: Duration::ZERO,
            idle: Duration::ZERO,
            last: Last {
                stream: Duration::ZERO,
                complete: false,
                refused: false,
            },
            body_open: false,
            uploading: false,
            request: 0,
            next: Next::Missing,
            blocked: false,
            patience: Patience::default(),
            longest: Some(SOCKET_PATIENCE),
        };
        activity.configure(server);
        activity
    }

    fn configure(&mut self, server: &Server) {
        self.header = Duration::from_secs(server.header_seconds.into());
        self.idle = Duration::from_secs(server.idle_seconds.into());
    }

    /// How long bytes may wait for a client that takes too few of them. Without a limit,
    /// only the time without a byte counts, as for a WebSocket.
    pub fn limit_patience(&mut self, longest: Option<Duration>) {
        self.longest = longest;
    }

    fn enter(&mut self, phase: Phase, now: Instant) {
        self.phase = phase;
        self.since = now;
    }

    /// Give a head that began since the last call its limit. Without one, nobody asks
    /// for the `limit`, so a head that arrives in one piece costs nothing here.
    pub fn limit_head(&mut self, limit: impl FnOnce() -> Duration) {
        if self.next == Next::New {
            self.next = Next::Limited;
            self.header = limit();
        }
    }

    /// When to close the connection, if nothing happens before that.
    pub fn deadline(&self, now: impl FnOnce() -> Instant) -> Option<Instant> {
        let patience = self.longest.and_then(|time| self.patience.deadline(time));
        let of_phase = self.phase_deadline(now);
        // Everything waits for a client that takes nothing, also the application.
        of_phase.into_iter().chain(patience).min()
    }

    fn phase_deadline(&self, now: impl FnOnce() -> Instant) -> Option<Instant> {
        let limit = match self.phase {
            // Never reached, because it moves with each look. The body can end in another
            // task, and nobody tells the connection. So it looks again before any of the
            // limits that follow could be over.
            Phase::Uploading => {
                let next = self.header.min(self.idle).min(self.last.stream);
                return Some(now() + next.max(LEAST_LOOK));
            }
            Phase::Idle | Phase::Head if self.blocked => self.last.stream,
            Phase::Idle => self.idle,
            Phase::Head => self.header,
            Phase::Asked | Phase::Leaving => return None,
            Phase::Answering => self.last.stream,
            Phase::Lingering => LINGER,
        };
        Some(self.since + limit)
    }

    /// When to give up the memory of the engine, if nothing happens before that.
    /// Never while either side still has a part of a message.
    pub fn rest(&self) -> Option<Instant> {
        let quiet = self.phase == Phase::Idle && !self.blocked && !self.body_open;
        quiet.then(|| self.since + REST)
    }

    /// Bytes from the client arrived.
    pub fn received(&mut self, now: Instant) {
        match self.phase {
            Phase::Idle => {
                self.next = Next::New;
                self.phase = Phase::Head;
                // An early head must not give the visitor more time to take the last answer.
                if !self.blocked {
                    self.since = now;
                }
            }
            // The limit counts from the first byte, so more bytes buy no time.
            Phase::Head | Phase::Lingering => {}
            Phase::Asked | Phase::Answering | Phase::Leaving | Phase::Uploading => {
                if !self.body_open && self.next == Next::Missing {
                    self.next = Next::New;
                }
                self.since = now;
            }
        }
    }

    /// The client took some `bytes`.
    pub fn sent(&mut self, now: Instant, bytes: usize) {
        self.patience.moved(bytes, now);
        // The end of a response can still be on its way after it finished.
        if matches!(self.phase, Phase::Idle | Phase::Answering)
            || (self.phase == Phase::Head && self.blocked)
        {
            self.since = now;
        }
        self.blocked = false;
    }

    /// The client did not take bytes that are ready.
    pub fn blocked(&mut self, now: Instant) {
        self.blocked = true;
        self.patience.wait(now);
    }

    /// The client took all that waited. The time that it had for that stays counted, or
    /// else many small answers would each start it again.
    pub fn caught_up(&mut self, now: Instant) {
        self.sent(now, 0);
        self.patience.pause(now);
    }

    /// A complete request head arrived. The limits of the current revision
    /// apply from here on.
    pub fn asked(&mut self, now: Instant, has_body: bool, server: &Server) {
        self.configure(server);
        self.body_open = has_body;
        self.uploading = false;
        self.request = self.request.wrapping_add(1);
        self.next = Next::Missing;
        self.last.complete = false;
        self.last.refused = false;
        self.enter(Phase::Asked, now);
    }

    /// Somebody passes the request body on, until [`body_ended`](Self::body_ended) or
    /// [`upload_ended`](Self::upload_ended). Returns the number of the request.
    pub fn upload_began(&mut self) -> u32 {
        self.uploading = true;
        self.request
    }

    /// The whole body of the current request arrived.
    pub fn body_ended(&mut self, now: impl FnOnce() -> Instant) {
        self.upload_ended(self.request, true, now);
    }

    /// Nobody passes the body of a `request` on any more, and `is_whole` tells whether
    /// all of it arrived. That says nothing about the next request.
    pub fn upload_ended(&mut self, request: u32, is_whole: bool, now: impl FnOnce() -> Instant) {
        if request != self.request {
            return;
        }
        self.body_open &= !is_whole;
        self.uploading = false;
        if self.phase == Phase::Uploading {
            self.enter(self.after(), now());
        }
    }

    /// What follows a request that is over.
    fn after(&self) -> Phase {
        match self.next {
            _ if self.uploading => Phase::Uploading,
            Next::Missing => Phase::Idle,
            Next::New | Next::Limited => Phase::Head,
        }
    }

    /// A response starts, with its limit on time without a byte.
    pub fn answering(&mut self, now: Instant, stream: Duration) {
        self.last.stream = stream;
        self.enter(Phase::Answering, now);
    }

    /// The engine has all of the response. Only the time that its bytes wait for the client
    /// counts from here on, and whoever counts them has that.
    pub fn passed_on(&mut self) {
        self.phase = Phase::Leaving;
    }

    /// The response ended, and is `complete` unless something broke it off.
    pub fn answered(&mut self, now: Instant, complete: bool) {
        self.last.complete = complete;
        self.enter(self.after(), now);
    }

    /// Pitu answers the request itself.
    pub fn refused(&mut self) {
        self.last.refused = true;
    }

    /// See [`refused`](Self::refused).
    pub fn is_refused(&self) -> bool {
        self.last.refused
    }

    /// Whether the last response was complete, and its limit on time without a
    /// byte.
    pub fn result(&self) -> (bool, Duration) {
        (self.last.complete, self.last.stream)
    }

    /// The connection is about to close. Returns whether the client may still
    /// be sending, so that Pitu should read on for a moment.
    pub fn closing(&mut self, now: Instant) -> bool {
        let unread = self.body_open || self.phase == Phase::Head;
        self.enter(Phase::Lingering, now);
        unread
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_error_that_stays_holds_up_the_next_connection() {
        for (failures, expected) in [(1, false), (8, false), (9, true), (u32::MAX, true)] {
            assert_eq!(accept_waits(failures), expected, "{failures}");
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_silent_body_uses_up_its_credit_and_bytes_earn_it_back() {
        let mut pace = Pace::default();
        pace.arrived(SECOND * 15, 1_000);
        assert_eq!(pace.credit(), SECOND * 7);
        pace.arrived(SECOND * 8, 0);
        assert_eq!(pace.credit(), Duration::ZERO);
        pace.arrived(Duration::ZERO, 500);
        assert_eq!(pace.credit(), SECOND);
        // A lot of data is worth no more than the grace.
        for bytes in [1 << 30, usize::MAX] {
            pace.arrived(Duration::ZERO, bytes);
            assert_eq!(pace.credit(), RATE_GRACE);
        }
    }

    #[test]
    fn the_clock_of_uploads_stands_still_while_nobody_may_send() {
        let start = Instant::now();
        let at = |second| start + SECOND * second;
        let mut hold = Hold::default();
        assert_eq!(hold.read(at(5)), at(5));
        assert_eq!(hold.reaches(at(5), at(20)), at(20));
        hold.set(at(15), true);
        hold.set(at(16), true);
        for now in [15, 16, 1_000] {
            // The 15 seconds before stay counted.
            assert_eq!(hold.read(at(now)), at(15));
            assert_eq!(hold.reaches(at(now), at(20)), at(now + 5));
            // Never the past, or somebody would ask again and again.
            assert_eq!(hold.reaches(at(now), at(15)), at(now + 1));
            assert_eq!(hold.reaches(at(now), at(3)), at(now + 1));
        }
        hold.set(at(100), false);
        hold.set(at(200), false);
        assert_eq!(hold.read(at(103)), at(18));
        assert_eq!(hold.reaches(at(103), at(20)), at(105));
        // A clock that goes back changes nothing.
        hold.set(at(300), true);
        hold.set(at(299), false);
        assert_eq!(hold.read(at(300)), at(215));
    }

    #[test]
    fn the_clock_of_answers_runs_slowly_while_the_visitor_holds_up_all() {
        let start = Instant::now();
        let at = |second| start + SECOND * second;
        let mut hold = Hold::slower(10);
        assert_eq!(hold.reaches(at(5), at(60)), at(60));
        hold.set(at(20), true);
        hold.set(at(25), true);
        // The 20 seconds before stay counted.
        for (now, shown) in [(20, 20), (30, 21), (120, 30), (420, 60), (1_020, 120)] {
            assert_eq!(hold.read(at(now)), at(shown), "{now}");
        }
        // It could go on at once, so somebody has to look then.
        for (now, left) in [(20, 40), (120, 30), (320, 10), (410, 1), (420, 0)] {
            assert_eq!(hold.reaches(at(now), at(60)), at(now + left), "{now}");
        }
        // Close to the end nobody looks all the time.
        let half = at(415);
        assert_eq!(hold.reaches(half, at(60)), half + SECOND);
        assert_eq!(hold.reaches(at(500), at(60)), at(500));
        hold.set(at(120), false);
        assert_eq!(hold.read(at(125)), at(35));
        assert_eq!(hold.reaches(at(125), at(60)), at(150));
        // Whoever looks each time finds the end, and does not look often.
        let (mut now, mut looks) = (at(200), 0);
        hold.set(now, true);
        let end = hold.read(now) + SECOND * 60;
        while hold.reaches(now, end) > now {
            now = hold.reaches(now, end);
            looks += 1;
        }
        let taken = now - at(200);
        assert!(taken.abs_diff(SECOND * 600) < SECOND / 1_000, "{taken:?}");
        assert!(looks < 60, "{looks}");
    }

    #[test]
    fn a_connection_rests_only_between_two_requests() {
        let (now, server) = (Instant::now(), Server::default());
        let mut activity = Activity::new(now, &server);
        assert_eq!(activity.rest(), Some(now + REST));
        activity.received(now);
        assert_eq!(activity.rest(), None);
        activity.asked(now, true, &server);
        assert_eq!(activity.rest(), None);
        activity.answering(now, SECOND);
        assert_eq!(activity.rest(), None);
        activity.answered(now, true);
        // The rest of the body can still arrive.
        assert_eq!(activity.rest(), None);
        activity.body_ended(|| now);
        assert_eq!(activity.rest(), Some(now + REST));
        // The client did not take the whole answer yet.
        activity.blocked(now);
        assert_eq!(activity.rest(), None);
        activity.sent(now + SECOND, 1);
        assert_eq!(activity.rest(), Some(now + SECOND + REST));
        activity.closing(now);
        assert_eq!(activity.rest(), None);
    }

    /// Seconds until a client that sends one byte per `pause` is cut off.
    fn survives(pause: Duration, limit: Duration) -> Option<Duration> {
        let (mut pace, mut time) = (Pace::default(), Duration::ZERO);
        while time < limit {
            if pause > pace.credit() {
                return Some(time + pace.credit());
            }
            pace.arrived(pause, 1);
            time += pause;
        }
        None
    }

    #[test]
    fn the_lowest_rate_separates_a_slow_line_from_an_attack() {
        let hour = SECOND * 3600;
        for (micros, cut_off) in [
            (1_990, None),
            (2_000, None),
            // One percent too slow takes a while to show.
            (2_020, Some(2_020)),
            (4_000, Some(40)),
            (1_000_000, Some(20)),
            (30_000_000, Some(20)),
        ] {
            let found = survives(Duration::from_micros(micros), hour);
            match (found, cut_off) {
                (None, None) => {}
                (Some(found), Some(expected)) => {
                    assert!(found.abs_diff(SECOND * expected) < SECOND * 25, "{found:?}");
                }
                _ => panic!("one byte per {micros} µs: {found:?}"),
            }
        }
    }

    #[test]
    fn retries_stop_exactly_at_the_limit() {
        let ms = Duration::from_millis;
        for (waited, limit, pause) in [
            (ms(0), ms(0), None),
            (ms(1), ms(10_000), Some(ms(250))),
            (ms(9_750), ms(10_000), Some(ms(250))),
            (ms(9_900), ms(10_000), Some(ms(100))),
            (ms(10_000), ms(10_000), None),
            (ms(10_001), ms(10_000), None),
        ] {
            let found = retry_pause(waited, limit, 0);
            assert_eq!(found, pause, "{waited:?} of {limit:?}");
        }
    }

    #[test]
    fn only_a_connection_that_never_stood_is_worth_waiting_for() {
        assert!(passes(ErrorKind::ConnectionRefused));
        assert!(passes(ErrorKind::AddrNotAvailable));
        for lasting in [
            ErrorKind::ConnectionReset,
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
            ErrorKind::Other,
        ] {
            assert!(!passes(lasting), "{lasting:?}");
        }
    }

    #[test]
    fn requests_that_wait_together_come_back_apart() {
        let limit = SECOND * 10;
        let first = |place| retry_pause(Duration::ZERO, limit, place).unwrap();
        let mut pauses: Vec<_> = (0..MAX_WAITING).map(first).collect();
        pauses.sort_unstable();
        assert!(pauses[0] > Duration::ZERO);
        assert_eq!(pauses[MAX_WAITING - 1], RETRY_PAUSE);
        // At most four in the same millisecond, also with a full queue.
        assert!(pauses.windows(5).all(|five| five[0] < five[4]));
        // The first ones are spread too.
        let near = |a: usize, b: usize| first(a).abs_diff(first(b)) < SECOND / 100;
        assert!((0..100).all(|place| !near(place, place + 1)));
        assert!(retry_pause(Duration::ZERO, SECOND / 1000, 1).unwrap() <= SECOND / 1000);
        assert!(retry_pause(Duration::ZERO, limit, usize::MAX).is_some());
    }

    /// One thing that happens to a connection.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Event {
        Received,
        Sent,
        Blocked,
        CaughtUp,
        Asked {
            body: bool,
        },
        UploadBegan,
        UploadEnded,
        /// The same of the request before.
        LateEnd,
        BodyEnded,
        Answering,
        Answered,
        Closing,
    }
    use Event::{Answered, Answering, Asked, Blocked, BodyEnded, Closing, Received, Sent};
    use Event::{CaughtUp, LateEnd, UploadBegan, UploadEnded};

    const STREAM: Duration = Duration::from_secs(100);

    fn apply(activity: &mut Activity, event: Event, now: Instant) {
        match event {
            Received => activity.received(now),
            Sent => activity.sent(now, 1),
            Blocked => activity.blocked(now),
            CaughtUp => activity.caught_up(now),
            Asked { body } => activity.asked(now, body, &Server::default()),
            UploadBegan => drop(activity.upload_began()),
            UploadEnded => activity.upload_ended(activity.request, false, || now),
            LateEnd => activity.upload_ended(activity.request.wrapping_sub(1), true, || now),
            BodyEnded => activity.body_ended(|| now),
            Answering => activity.answering(now, STREAM),
            Answered => activity.answered(now, true),
            Closing => drop(activity.closing(now)),
        }
    }

    #[tokio::test]
    async fn a_head_gets_its_limit_once_when_it_begins() {
        let get = Asked { body: false };
        let never = || -> Duration { panic!("nothing began") };
        // Alone, and behind a request that is still open.
        for before in [&[Received][..], &[Received, get, Received]] {
            let now = Instant::now();
            let mut activity = Activity::new(now, &Server::default());
            activity.limit_head(never);
            for &event in before {
                apply(&mut activity, event, now);
            }
            activity.limit_head(|| SECOND * 3);
            for event in [Received, Answering, Received, Answered, Received] {
                if before.len() > 1 || event == Received {
                    apply(&mut activity, event, now);
                }
                activity.limit_head(never);
            }
            assert_eq!(
                activity.deadline(|| now),
                Some(now + SECOND * 3),
                "{before:?}"
            );
            // The one behind it is another.
            apply(&mut activity, get, now);
            apply(&mut activity, Received, now);
            activity.limit_head(|| SECOND * 4);
            apply(&mut activity, Answered, now);
            assert_eq!(
                activity.deadline(|| now),
                Some(now + SECOND * 4),
                "{before:?}"
            );
        }
    }

    fn waiting_answer(start: Instant) -> Activity {
        let mut activity = Activity::new(start, &Server::default());
        let get = Asked { body: false };
        for event in [Received, get, Answering, Answered, Blocked] {
            apply(&mut activity, event, start);
        }
        activity
    }

    #[test]
    fn the_next_head_has_its_time_after_the_last_answer_leaves() {
        let start = Instant::now();
        let mut activity = waiting_answer(start);
        activity.received(start + SECOND);
        activity.limit_head(|| SECOND * 5);
        for second in 2..=15 {
            let now = start + SECOND * second;
            assert!(activity.deadline(|| now).unwrap() > now, "{second}");
            activity.sent(now, 1_000);
            activity.blocked(now);
        }
        let end = start + SECOND * 16;
        activity.sent(end, 1_000);
        activity.caught_up(end);
        for second in 0..=5 {
            let now = end + SECOND * second;
            activity.received(now);
            activity.limit_head(|| panic!("the same head"));
            assert_eq!(activity.deadline(|| now), Some(end + SECOND * 5));
        }
    }

    #[test]
    fn a_partial_head_never_buys_time_for_a_slow_reader() {
        let start = Instant::now();
        for (bytes, seconds) in [(0, 100), (1, 180)] {
            let mut activity = waiting_answer(start);
            for second in 1..seconds {
                let now = start + SECOND * second;
                activity.received(now);
                let deadline = activity.deadline(|| now).unwrap();
                assert!(deadline > now, "{bytes} at {second}");
                if bytes > 0 {
                    activity.sent(now, bytes);
                    activity.blocked(now);
                }
            }
            let end = start + SECOND * seconds;
            assert_eq!(activity.deadline(|| end), Some(end), "{bytes}");
        }
    }

    /// Seconds from the start to the deadline, for events a second apart.
    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one table")]
    async fn every_phase_has_its_own_deadline() {
        let get = Asked { body: false };
        let post = Asked { body: true };
        for (events, expected) in [
            (vec![], Some(60)),
            // Header time counts from the first byte only.
            (vec![Received], Some(1 + 10)),
            (vec![Received, Received, Received], Some(1 + 10)),
            (vec![Received, get], None),
            (vec![Received, get, Answering], Some(3 + 100)),
            (vec![Received, get, Answering, Sent, Sent], Some(5 + 100)),
            (vec![Received, get, Answering, Answered], Some(4 + 60)),
            // The rest of the answer leaves slowly, or not at all.
            (vec![Received, get, Answering, Answered, Sent], Some(5 + 60)),
            (
                vec![Received, get, Answering, Blocked, Answered],
                Some(5 + 100),
            ),
            // Some bytes of it left, and nobody said that more of it waits.
            (
                vec![Received, get, Answering, Blocked, Answered, Sent],
                Some(6 + 60),
            ),
            (
                vec![Received, get, Answering, Blocked, Answered, CaughtUp],
                Some(6 + 60),
            ),
            // The next request does not help a client that still holds up the last one.
            (
                vec![
                    Received, get, Answering, Received, Answered, Blocked, Sent, Blocked,
                ],
                Some(7 + 100),
            ),
            (
                vec![Received, get, Answering, Blocked, Answered, Received, get],
                Some(4 + 180),
            ),
            // A second request that arrived early is a head, not idle time.
            (vec![Received, get, Received, Answering, Answered], Some(15)),
            // The rest of a body is not a second request.
            (
                vec![Received, post, Received, Answering, Answered],
                Some(65),
            ),
            (
                vec![Received, post, BodyEnded, Received, Answering, Answered],
                Some(6 + 10),
            ),
            // A body that goes on after the answer. The connection only looks again.
            (
                vec![Received, post, UploadBegan, Answering, Answered],
                Some(5 + 10),
            ),
            (
                vec![Received, post, UploadBegan, Answering, Answered, Received],
                Some(6 + 10),
            ),
            // It is a quiet one from the end of the body, however that comes.
            (
                vec![Received, post, UploadBegan, Answering, Answered, BodyEnded],
                Some(6 + 60),
            ),
            (
                vec![
                    Received,
                    post,
                    UploadBegan,
                    Answering,
                    Answered,
                    UploadEnded,
                ],
                Some(6 + 60),
            ),
            (
                vec![
                    Received,
                    post,
                    UploadBegan,
                    UploadEnded,
                    Answering,
                    Answered,
                ],
                Some(6 + 60),
            ),
            // Nobody said that the bytes with the end of the body were a head already.
            (
                vec![
                    Received,
                    post,
                    UploadBegan,
                    Answering,
                    Answered,
                    Received,
                    UploadEnded,
                ],
                Some(7 + 60),
            ),
            (
                vec![
                    Received,
                    post,
                    UploadBegan,
                    Answering,
                    Answered,
                    Received,
                    UploadEnded,
                    Received,
                ],
                Some(8 + 10),
            ),
            // The end of another one changes nothing.
            (
                vec![Received, post, UploadBegan, LateEnd, Answering, Answered],
                Some(6 + 10),
            ),
            (
                vec![Received, post, LateEnd, Received, Answering, Answered],
                Some(6 + 60),
            ),
            // The next head has its time from its first byte. Neither more bytes nor the
            // end of the upload in another task give it more.
            (
                vec![
                    Received,
                    post,
                    UploadBegan,
                    Answering,
                    Answered,
                    BodyEnded,
                    Received,
                    UploadEnded,
                    Received,
                    BodyEnded,
                ],
                Some(7 + 10),
            ),
            (vec![Received, Closing, Received, Received], Some(2 + 5)),
        ] {
            let start = Instant::now();
            let mut activity = Activity::new(start, &Server::default());
            let mut now = start;
            for &event in &events {
                now += SECOND;
                apply(&mut activity, event, now);
            }
            let deadline = activity.deadline(|| now).map(|at| (at - start).as_secs());
            assert_eq!(deadline, expected, "{events:?}");
        }
    }

    #[tokio::test]
    async fn no_order_of_events_leaves_a_connection_without_a_limit() {
        const EVENTS: [Event; 13] = [
            Received,
            Sent,
            Blocked,
            CaughtUp,
            Asked { body: false },
            Asked { body: true },
            UploadBegan,
            UploadEnded,
            LateEnd,
            BodyEnded,
            Answering,
            Answered,
            Closing,
        ];
        let start = Instant::now();
        for number in 0..EVENTS.len().pow(5) {
            let mut activity = Activity::new(start, &Server::default());
            let mut rest = number;
            for _ in 0..5 {
                apply(&mut activity, EVENTS[rest % EVENTS.len()], start);
                rest /= EVENTS.len();
            }
            let asked = activity.phase == Phase::Asked;
            let waits = activity.patience.deadline(SOCKET_PATIENCE).is_some();
            assert_eq!(activity.deadline(|| start).is_none(), asked && !waits);
            // Whatever happens, waiting bytes have their limit.
            assert!(!waits || activity.deadline(|| start) <= Some(start + SOCKET_PATIENCE));
            assert!(waits || activity.deadline(|| start) <= Some(start + STREAM));
            // Only an upload that somebody passes on puts the limits off.
            assert!(activity.phase != Phase::Uploading || activity.uploading);
        }
    }

    /// Seconds until the end of a connection that takes `bytes` each `pause` seconds, in
    /// parts that each leave as a whole or not.
    fn takes(bytes: usize, pause: u32, in_whole_parts: bool) -> Option<u32> {
        let start = Instant::now();
        let mut activity = Activity::new(start, &Server::default());
        activity.answering(start, STREAM * 36);
        activity.blocked(start);
        for second in (pause..=3_000).step_by(pause.try_into().unwrap()) {
            let now = start + SECOND * second;
            let end = activity.deadline(|| now).unwrap();
            if end <= now {
                return Some(u32::try_from((end - start).as_secs()).unwrap());
            }
            activity.sent(now, bytes);
            if in_whole_parts {
                activity.caught_up(now);
            }
            activity.blocked(now);
        }
        None
    }

    #[tokio::test]
    async fn a_client_has_to_take_a_least_amount_of_what_waits() {
        for (bytes, pause, end) in [
            (0, 1, Some(180)),
            (1, 1, Some(180)),
            (1_000, 10, Some(180)),
            (160, 1, Some(180)),
            (170, 1, None),
            // Rarely and much, as after a line became slow.
            (29_999, 179, Some(180)),
            (30_000, 179, None),
            (1 << 20, 181, Some(180)),
        ] {
            for in_whole_parts in [false, true] {
                let found = takes(bytes, pause, in_whole_parts);
                assert_eq!(found, end, "{bytes} each {pause} s, {in_whole_parts}");
            }
        }
    }

    #[tokio::test]
    async fn a_quiet_stream_and_a_websocket_have_all_of_their_time() {
        let start = Instant::now();
        let mut stream = Activity::new(start, &Server::default());
        stream.answering(start, STREAM * 36);
        for hour in 0..100 {
            // An event an hour, which the client takes after a moment.
            let now = start + SECOND * 3_599 * hour;
            assert!(stream.deadline(|| now).unwrap() > now, "{hour}");
            stream.blocked(now);
            stream.sent(now + SECOND / 10, 50);
            stream.caught_up(now + SECOND / 10);
        }
        let mut socket = Activity::new(start, &Server::default());
        socket.answering(start, STREAM * 36);
        socket.limit_patience(None);
        socket.blocked(start);
        assert_eq!(socket.deadline(|| start), Some(start + STREAM * 36));
    }

    #[tokio::test]
    async fn only_a_client_that_may_still_be_sending_gets_time_to_read() {
        for (events, lingers) in [
            (vec![], false),
            (vec![Received], true),
            (vec![Asked { body: false }, Answering, Answered], false),
            (vec![Asked { body: true }, Answering, Answered], true),
            (vec![Asked { body: true }, BodyEnded, Answering], false),
        ] {
            let now = Instant::now();
            let mut activity = Activity::new(now, &Server::default());
            for &event in &events {
                apply(&mut activity, event, now);
            }
            assert_eq!(activity.closing(now), lingers, "{events:?}");
        }
    }
}
