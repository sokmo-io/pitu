//! How long an exchange with an application may take, which side is late, and how a request without an answer failed.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use http::header::{self, HeaderValue};
use http::{Response, StatusCode};
use pitu_http::Stage;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, sleep_until};

use super::{Answer, CLIENT_CHECK, amount, refuse, seconds, status};
use crate::config::Limits;
use crate::failures::{AnswerFault, Reason};
use crate::limits::{self, MAX_WAITING, Pace};
use crate::load::{self, Asked, Load, Requested, Visitor};
use crate::proxy::Destination;
use crate::turns;
use crate::watch::{Moment, Read, Watch};

/// Why a request got no response from the application.
#[derive(Debug, Clone, Copy)]
pub(super) enum Failure {
    /// The visitor did nothing wrong.
    Application(Reason),
    /// The queue for this many processes of PHP had no turn. It is not always the number of the
    /// site, as with two names for one socket or after a reload.
    AllBusy(u32, turns::NoTurn),
    /// The body from the client was cut off.
    Client(Cut),
    /// PHP cannot take the request as it is.
    Refused(StatusCode),
}

impl Failure {
    pub(super) fn response(self) -> Response<Answer> {
        match self {
            Self::Application(reason) => status(reason.status().unwrap_or(StatusCode::BAD_GATEWAY)),
            Self::AllBusy(..) => {
                let mut response = status(StatusCode::SERVICE_UNAVAILABLE);
                let seconds = HeaderValue::from(turns::LONGEST_WAIT.as_secs());
                response.headers_mut().insert(header::RETRY_AFTER, seconds);
                response
            }
            Self::Client(Cut::TooLarge) => refuse(StatusCode::PAYLOAD_TOO_LARGE),
            Self::Client(Cut::TooSlow) => refuse(StatusCode::REQUEST_TIMEOUT),
            Self::Client(Cut::Unreadable) => refuse(StatusCode::BAD_REQUEST),
            Self::Refused(code) => refuse(code),
        }
    }
}

/// Why hyper got no answer from an application.
pub(super) fn of_hyper(error: &hyper::Error, began: bool) -> Reason {
    if error.is_parse_too_large() {
        Reason::Refused(AnswerFault::Head)
    } else if error.is_parse() {
        // hyper has no public predicate for this parse error. Only compare its fixed
        // description. Never pass an error or its source on to the log.
        if error.to_string() == "invalid content-length parsed" {
            Reason::Refused(AnswerFault::Length)
        } else {
            Reason::Refused(AnswerFault::NotHttp)
        }
    } else if error.is_user() {
        Reason::NotSent
    } else if began {
        Reason::Refused(AnswerFault::Incomplete)
    } else {
        Reason::Closed
    }
}

/// How long a request waits for its application already. All its attempts share one time,
/// also when a connection opened in between.
#[derive(Debug, Default)]
pub(super) struct Wait {
    since: Option<Instant>,
    pub(super) place: Option<load::Place>,
}

impl Wait {
    /// Pause before the next attempt. Returns whether there may be one: not when the time is
    /// over, or when too many requests of the site wait.
    pub(super) async fn pause(
        &mut self,
        destination: &Destination<'_>,
        waiting: &load::Waiting,
    ) -> bool {
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        if self.place.is_none() {
            self.place = waiting.enter(&destination.site.id(), MAX_WAITING);
        }
        let Some(place) = &self.place else {
            return false;
        };
        let limit = seconds(destination.limits().restart_wait_seconds);
        let Some(pause) = limits::retry_pause(now - since, limit, place.number()) else {
            return false;
        };
        sleep(pause).await;
        self.left(destination).is_some_and(|left| !left.is_zero())
    }

    /// This much of the time was for something else.
    pub(super) fn put_off(&mut self, time: Duration) {
        if let Some(since) = &mut self.since {
            *since += time;
        }
    }

    /// What is left of the time, once it has begun.
    pub(super) fn left(&self, destination: &Destination<'_>) -> Option<Duration> {
        let limit = seconds(destination.limits().restart_wait_seconds);
        self.since
            .map(|since| limit.saturating_sub(since.elapsed()))
    }
}

/// Why Pitu stopped to forward a request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    /// More bytes than the site allows.
    TooLarge,
    /// Slower than [`limits::LOWEST_RATE`].
    TooSlow,
    /// The client left or broke the framing.
    Unreadable,
}

/// The way of one request to the application, as far as time matters.
#[derive(Debug)]
pub(crate) struct Transfer {
    progress: Mutex<Progress>,
    /// Tells who waits that the request is over, or that the application took some of it.
    pub(super) done: Notify,
    pub(super) cut: OnceLock<Cut>,
    /// Its place among the open requests. The upload and the answer share this
    /// transfer, so the place is free when both are over.
    place: Option<Place>,
}

/// A head alone needs no shared progress. Even then an early answer can leave
/// two tasks responsible for the same place.
pub(super) enum Reservation {
    Direct(Option<Place>),
    Shared(Arc<Transfer>),
}

impl Reservation {
    pub(super) fn local(place: Option<Place>) -> Self {
        match place {
            Some(place) => Self::Shared(Transfer::shared(Some(place))),
            None => Self::Direct(None),
        }
    }

    pub(super) fn share(&mut self) -> Arc<Transfer> {
        match self {
            Self::Shared(shared) => Arc::clone(shared),
            Self::Direct(place) => {
                let shared = Transfer::shared(place.take());
                *self = Self::Shared(Arc::clone(&shared));
                shared
            }
        }
    }

    pub(super) fn transfer(&self) -> Option<&Transfer> {
        match self {
            Self::Direct(_) => None,
            Self::Shared(shared) => Some(shared),
        }
    }

    pub(super) fn broken(&self, why: Reason) -> Failure {
        self.transfer()
            .map_or(Failure::Application(why), |t| t.broken(why))
    }
}

/// The place of a request in all counts.
#[derive(Debug)]
pub(crate) struct Place {
    _request: Requested,
    /// `None` until Pitu knows who the visitor is.
    visitor: Option<Asked>,
}

impl Place {
    pub(super) fn new(request: Requested) -> Self {
        Self {
            _request: request,
            visitor: None,
        }
    }

    /// Count the request for its visitor too. `peer` opened the connection, and is somebody
    /// else only behind a proxy. Returns whether there was room.
    pub(super) fn count(
        &mut self,
        load: &Load,
        peer: &Arc<Visitor>,
        address: IpAddr,
        limit: u32,
    ) -> bool {
        let limit = amount(limit);
        self.visitor = if peer.is_at(address) {
            peer.ask(limit)
        } else {
            load.visitors.at(address).ask(limit)
        };
        self.visitor.is_some()
    }
}

#[derive(Debug)]
pub(super) struct Progress {
    pub(super) since: Instant,
    pub(super) stage: Stage,
    /// Since when Pitu waits for the client.
    pub(super) waiting: Option<Read>,
    /// hyper goes on to collect parts while the application takes nothing.
    pub(super) collects: bool,
}

/// How long this side may take, and whose fault it is after that. An open body has
/// a limit on the time without a byte, and the answer has one after the last byte.
pub(super) fn overdue(stage: Stage, limits: &Limits) -> (Duration, Failure) {
    let (limit, failure) = match stage {
        Stage::Sending => (
            limits.stream_idle_seconds,
            Failure::Application(Reason::NotRead),
        ),
        Stage::Receiving => (limits.stream_idle_seconds, Failure::Client(Cut::TooSlow)),
        Stage::Sent => (
            limits.response_seconds,
            Failure::Application(Reason::NoAnswer),
        ),
    };
    (seconds(limit), failure)
}

impl Transfer {
    pub(super) fn new(place: Option<Place>) -> Self {
        let progress = Progress {
            since: Instant::now(),
            stage: Stage::Sending,
            waiting: None,
            collects: false,
        };
        Self {
            progress: Mutex::new(progress),
            done: Notify::new(),
            cut: OnceLock::new(),
            place,
        }
    }

    fn shared(place: Option<Place>) -> Arc<Self> {
        #[cfg(test)]
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        Arc::new(Self::new(place))
    }

    /// Who sent the request.
    pub(super) fn visitor(&self) -> Option<Arc<Visitor>> {
        let asked = self.place.as_ref()?.visitor.as_ref()?;
        Some(Arc::clone(asked.visitor()))
    }

    /// The same way without the place, for work that goes on when the visitor has everything.
    pub(super) fn without_place(&self) -> Self {
        Self {
            progress: Mutex::new(Progress {
                waiting: None,
                ..*self.progress()
            }),
            ..Self::new(None)
        }
    }

    pub(super) fn progress(&self) -> MutexGuard<'_, Progress> {
        #[cfg(test)]
        LOCKS.set(LOCKS.get() + 1);
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A part of the request is on its way. If the application takes nothing, that is no
    /// progress, or else a client could put off the end with one byte after the other.
    pub(super) fn moved(&self) {
        let mut progress = self.progress();
        if !progress.collects {
            progress.since = Instant::now();
        }
        progress.stage = Stage::Sending;
        progress.waiting = None;
    }

    /// The application would take more, and the client has not sent it. Returns the earliest
    /// time the read can expire.
    pub(super) fn starved(&self, watch: &Watch, pace: &Pace) -> Instant {
        let mut progress = self.progress();
        progress.stage = Stage::Receiving;
        let collects = progress.collects;
        progress
            .waiting
            .get_or_insert_with(|| watch.read(collects))
            .pace_ends(pace)
    }

    /// The application does not take what is there, so nobody waits for the client.
    pub(super) fn held(&self) {
        let mut progress = self.progress();
        // hyper can still hold the end of a request that is complete.
        if progress.stage != Stage::Sent {
            progress.stage = Stage::Sending;
            progress.waiting = None;
        }
    }

    /// The application did not take what was there, and now it took some of it.
    pub(super) fn took(&self) {
        let mut progress = self.progress();
        progress.since = Instant::now();
        if progress.collects {
            if let Some(read) = &mut progress.waiting {
                read.wanted();
            }
            progress.collects = false;
        }
        drop(progress);
        self.done.notify_one();
    }

    /// The request is complete, or was cut off.
    pub(super) fn finish(&self) {
        let mut progress = self.progress();
        // hyper can have the last bytes long before the application takes them.
        if !progress.collects {
            progress.since = Instant::now();
        }
        progress.stage = Stage::Sent;
        progress.waiting = None;
        drop(progress);
        self.done.notify_one();
    }

    pub(super) fn cut(&self) -> Option<Cut> {
        self.cut.get().copied()
    }

    /// When the application has to take some more of a request that it answered at
    /// `answered`, if it is its turn. A slow client has a limit of its own, see [`Pace`].
    pub(super) fn rest_ends(&self, answered: Instant, rest: Duration) -> Option<Instant> {
        let Progress { since, stage, .. } = *self.progress();
        (stage != Stage::Receiving).then(|| since.max(answered) + rest)
    }

    /// Wait until an application that has answered took nothing for `rest`.
    pub(super) async fn stalled(&self, rest: Duration) {
        let answered = Instant::now();
        loop {
            let now = Instant::now();
            let deadline = match self.rest_ends(answered, rest) {
                Some(deadline) if now >= deadline => return,
                Some(deadline) => deadline,
                // Nobody says when the turn of the application comes.
                None => now + CLIENT_CHECK,
            };
            sleep_until(deadline).await;
        }
    }

    /// The connection to the application broke, for this `reason` unless Pitu cut off the
    /// body of the visitor.
    pub(super) fn broken(&self, reason: Reason) -> Failure {
        self.cut()
            .map_or(Failure::Application(reason), Failure::Client)
    }

    /// Whether the client could have made the request go on until `now`: the application
    /// would take more of it, and the client was allowed to send that.
    pub(crate) fn waits_for_client(&self, now: Moment) -> bool {
        let progress = self.progress();
        !progress.collects
            && progress
                .waiting
                .as_ref()
                .is_some_and(|read| !now.was_held_since(read.since))
    }

    /// Whose fault a `failure` is when no byte moved for too long. It is not the fault of
    /// a client that was not allowed to send.
    pub(super) fn blame(&self, failure: Failure, watch: &Watch) -> Failure {
        let waiting = self.progress().waiting.as_ref().map(|read| read.since);
        if waiting.is_some_and(|since| watch.upload_time().was_held_since(since)) {
            return Failure::Application(Reason::NotRead);
        }
        failure
    }

    /// Wait until one side takes too long.
    pub(super) async fn overdue(&self, limits: &Limits, watch: &Watch) -> Failure {
        loop {
            let Progress {
                since,
                mut stage,
                collects,
                ..
            } = *self.progress();
            // The time to answer begins when the application took the end.
            if stage == Stage::Sent && collects {
                stage = Stage::Sending;
            }
            let (limit, failure) = overdue(stage, limits);
            let deadline = since + limit;
            if Instant::now() >= deadline {
                return self.blame(failure, watch);
            }
            tokio::select! {
                () = sleep_until(deadline) => {}
                () = self.done.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Server as Settings};
    use crate::watch::Uploads;

    const SECOND: Duration = Duration::from_secs(1);

    #[tokio::test(start_paused = true)]
    async fn all_attempts_of_one_request_share_the_time_to_wait() {
        let text = "[[sites]]\nhost = 'shop'\nport = 1\nlimits = { restart_wait_seconds = 10 }";
        let config = Config::parse(text).unwrap();
        let waiting = crate::load::Waiting::default();
        let mut wait = Wait::default();
        let start = Instant::now();
        let mut attempts = 0;
        while attempts < 60
            && wait
                .pause(&Destination::from(&config.sites[0]), &waiting)
                .await
        {
            attempts += 1;
            assert_eq!(waiting.count(), 1);
            assert!(start.elapsed() < SECOND * 10, "an attempt after the time");
            // PHP-FPM takes a connection now and then, and closes it before the first byte.
            if attempts % 10 == 0 {
                wait.place = None;
                assert_eq!(waiting.count(), 0);
            }
        }
        assert!((30..60).contains(&attempts), "{attempts}");
        assert_eq!(start.elapsed().as_secs(), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_to_answer_counts_from_the_end_of_the_request() {
        let limits = Limits {
            response_seconds: 5,
            stream_idle_seconds: 60,
            ..Limits::default()
        };
        let transfer = Arc::new(Transfer::new(None));
        let watch = Watch::new(&Settings::default());
        let overdue = async {
            let start = Instant::now();
            let failure = transfer.overdue(&limits, &watch).await;
            (start.elapsed().as_secs(), failure)
        };
        let sending = async {
            for _ in 0..3 {
                sleep(SECOND * 50).await;
                transfer.moved();
            }
            transfer.finish();
        };
        let ((elapsed, failure), ()) = tokio::join!(overdue, sending);
        assert_eq!(elapsed, 155);
        assert!(matches!(failure, Failure::Application(Reason::NoAnswer)));

        // hyper has the end of the request, and the application does not take it.
        let start = Instant::now();
        let transfer = Transfer::new(None);
        transfer.progress().collects = true;
        let ending = async {
            sleep(SECOND * 30).await;
            transfer.finish();
        };
        let (failure, ()) = tokio::join!(transfer.overdue(&limits, &watch), ending);
        assert_eq!(start.elapsed().as_secs(), 60);
        assert!(matches!(failure, Failure::Application(Reason::NotRead)));

        // An application that reads nothing, and then a client that sends
        // nothing.
        for starved in [false, true] {
            let start = Instant::now();
            let transfer = Transfer::new(None);
            if starved {
                transfer.starved(&watch, &Pace::default());
            }
            let failure = transfer.overdue(&limits, &watch).await;
            assert_eq!(start.elapsed().as_secs(), 60);
            let blamed = matches!(failure, Failure::Client(Cut::TooSlow));
            assert_eq!(blamed, starved);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_client_that_may_send_what_is_wanted_is_waited_for() {
        let uploads = Arc::new(Uploads::default());
        let watch = Watch::of_request(&Settings::default(), Arc::clone(&uploads));
        let time = || watch.upload_time();
        let transfer = Transfer::new(None);
        assert!(!transfer.waits_for_client(time()), "nobody asked for more");
        transfer.starved(&watch, &Pace::default());
        sleep(SECOND * 5).await;
        assert!(transfer.waits_for_client(time()));
        // The own client has parts that the application does not take.
        transfer.held();
        assert!(!transfer.waits_for_client(time()), "it takes nothing");
        // hyper asks for more all the same.
        transfer.progress().collects = true;
        transfer.starved(&watch, &Pace::default());
        assert!(!transfer.waits_for_client(time()), "hyper only collects");
        transfer.took();
        assert!(transfer.waits_for_client(time()));
        // The window of the connection is used up, and opens shortly before the end.
        uploads.set_held(true);
        sleep(SECOND * 5).await;
        assert!(!transfer.waits_for_client(time()), "it may not send");
        uploads.set_held(false);
        sleep(SECOND / 10).await;
        assert!(!transfer.waits_for_client(time()), "it could not send");
        // Another part arrived, and from then on it may send.
        transfer.moved();
        transfer.starved(&watch, &Pace::default());
        sleep(SECOND).await;
        assert!(transfer.waits_for_client(time()));
        transfer.finish();
        assert!(!transfer.waits_for_client(time()), "all of it arrived");
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static LOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
