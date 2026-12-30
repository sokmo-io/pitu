//! Requests to PHP-FPM. [RFC 0009] has the reasons.
//!
//! One process of PHP serves one connection at a time, and there are few of them. So Pitu
//! connects when it has all of a request, and takes the answer as fast as PHP writes it.
//! After the first byte of a request has left, nobody sends that request again.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv6Addr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use http::request::Parts;
use http::{Method, Request, Response, StatusCode, Version, header};
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper::ext::ReasonPhrase;
use pitu_http::answer::Reason as Phrase;
use pitu_http::fastcgi::{Params, TooLong};
use pitu_http::{Error, Settings, Stage};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::runtime::Handle;
use tokio::time::Instant;

use super::collecting::{Collected, Rest, for_disk};
use super::exchange::{Socket, advance, why};
use super::{
    Answer, Arriving, BoxError, Failure, Gateway, Owner, Transfer, Upload, Wait, amount, overdue,
    rest, seconds, settings,
};
use crate::client::Client;
use crate::config::{Limits, Site};
use crate::cores::Working;
use crate::failures::{AnswerFault, Reason};
use crate::forwarding::strip_hop_by_hop;
use crate::live::Revision;
use crate::load::{Held, Taken};
use crate::proxy::Destination;
use crate::turns::{LONGEST_WAIT, Turn, Turns};
use crate::watch::{Alarm, Watch};

/// So much of an answer waits for one visitor.
const AHEAD: usize = 512 * 1024;
/// So much of all bodies and answers waits together.
pub(super) const TOGETHER: usize = 32 * 1024 * 1024;
/// Nothing is read ahead above this. An answer can wait at PHP, and a form cannot.
const FOR_ANSWERS: usize = TOGETHER / 4 * 3;
/// The most that is read from PHP at once.
const PART: usize = 64 * 1024;
/// The only program that runs, from the public folder of the site.
const PROGRAM: &str = "/index.php";
/// One request for this goes in front of all others.
const HEALTH: &str = "/up";

type Exchange = pitu_http::fastcgi::Exchange<Socket<UnixStream>, Rest>;

/// The two ends of the connection of a visitor, as far as only PHP asks for them.
#[derive(Debug, Clone, Copy)]
pub(super) struct Ends {
    /// The port of the visitor.
    pub(super) client: u16,
    /// The address of this server.
    pub(super) server: IpAddr,
}

/// Who asks, as PHP hears it.
pub(super) struct Caller {
    /// The one that the visitor speaks.
    pub(super) version: Version,
    /// The visitor, as far as Pitu believes it.
    pub(super) client: Client,
    pub(super) ends: Ends,
    pub(super) program: Option<Program>,
}

/// A part of a body that counts for exactly as long as it is in memory.
struct Counted {
    bytes: Bytes,
    _held: Held,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub(super) fn counted(bytes: Bytes, held: Held) -> Bytes {
    Bytes::from_owner(Counted { bytes, _held: held })
}

/// The program of a site and the socket of the PHP-FPM that runs it.
#[derive(Clone)]
pub(super) struct Program {
    folder: Arc<Path>,
    socket: PathBuf,
    /// The queue at the socket, if there is one.
    turns: Option<Arc<Turns>>,
}

impl Program {
    pub(super) fn of(revision: &Revision, site: &Site) -> Option<Self> {
        let of_site = revision.folders().of(site)?;
        let (folder, socket) = of_site.program()?;
        Some(Self {
            folder: Arc::clone(&folder.real),
            socket: socket.to_owned(),
            turns: of_site.turns().cloned(),
        })
    }

    /// Whether a request may go there with this turn.
    fn accepts(&self, turn: Option<&Turn>) -> bool {
        is_right(self.turns.as_ref(), turn)
    }
}

/// Whether this is what a request needs at a PHP-FPM with this queue, or without one. A turn of
/// another queue would take a place there for nothing.
fn is_right(turns: Option<&Arc<Turns>>, turn: Option<&Turn>) -> bool {
    match (turns, turn) {
        (Some(turns), Some(turn)) => turn.is_of(turns),
        (None, None) => true,
        _ => false,
    }
}

/// What the attempts of one request found out.
#[derive(Default)]
struct Tried {
    /// One failed, so the next one takes the settings of the moment.
    has_failed: AtomicBool,
    /// The last one failed for a reason that passes.
    passes: AtomicBool,
    /// A reload gave the site another queue in the meantime.
    is_elsewhere: AtomicBool,
}

/// How long a request waits in queues. All of them share one time.
struct Queueing {
    who: IpAddr,
    in_front: bool,
    waited: Duration,
}

/// Whether a request asks if the site is well, as Laravel answers it. It must not be possible to
/// hide anything else in one.
fn is_health(parts: &Parts, length: u64) -> bool {
    let target = parts.uri.path_and_query();
    let is_plain = matches!(parts.method, Method::GET | Method::HEAD) && length == 0;
    is_plain && target.is_some_and(|target| target.as_str() == HEALTH)
}

/// A request without its body, and what else PHP hears of it.
struct Asking {
    parts: Parts,
    caller: Box<Caller>,
    length: u64,
    settings: Settings,
}

/// A reload gave the socket to another site while Pitu connected to it. The system never says
/// this about a socket with a path.
const LOST: ErrorKind = ErrorKind::AddrNotAvailable;

/// Why PHP-FPM did not take a connection, and whether that passes.
fn why_not(error: &io::Error) -> (Reason, bool) {
    match error.kind() {
        // Without a socket, PHP-FPM starts again just now.
        ErrorKind::NotFound => (Reason::SocketMissing, true),
        ErrorKind::ConnectionRefused => (Reason::NotListening, true),
        // Its queue is full.
        ErrorKind::WouldBlock => (Reason::Busy, true),
        LOST => (Reason::PortMoved, true),
        _ => (Reason::of_dial(error), false),
    }
}

impl Gateway {
    /// Let PHP-FPM answer a request, and wait for the head of its answer.
    pub(super) async fn php(
        self: &Arc<Self>,
        request: Request<Upload<Arriving>>,
        mut caller: Box<Caller>,
        destination: &Destination<'_>,
        many: bool,
        watch: &Watch,
    ) -> Result<Response<Answer>, Failure> {
        // PHP is read as fast as it writes, whatever the engine of the visitor can send.
        let settings = settings(many, false);
        let (parts, body) = request.into_parts();
        let transfer = Arc::clone(&body.transfer);
        let own = caller.program.take();
        // Nobody should send a large file only to hear that there is no program.
        let found = self.program(destination.site, own.as_ref(), &AtomicBool::new(false));
        found.map_err(Failure::Application)?;
        let body = self.collect(body, destination.limits(), watch).await?;
        let owner = Owner::of(destination);
        let asking = Asking {
            parts,
            caller,
            length: body.length,
            settings,
        };
        let of_request = (&*transfer, &owner, watch);
        let asked = self.ask(&asking, body, (own, destination), of_request);
        let (mut exchange, turn, mut response) = asked.await?;
        strip_hop_by_hop(response.headers_mut());
        *response.version_mut() = Version::HTTP_11;
        if let Some(phrase) = response.extensions_mut().remove::<Phrase>() {
            // Both allow the same characters.
            if let Ok(phrase) = ReasonPhrase::try_from(phrase.as_bytes()) {
                response.extensions_mut().insert(phrase);
            }
        }
        let first = exchange.ready_bytes();
        let first = (first > 0).then(|| self.load.passing.hold(first));
        if exchange.is_over() {
            let body = whole(&mut exchange).await?;
            let answer = match first {
                Some(held) if !body.is_empty() => Answer::Whole(Whole::new(body, held)),
                _ => Answer::Text(Full::default()),
            };
            return Ok(response.map(|()| answer));
        }
        let waiting = Arc::new(Waiting::default());
        let answer = FromPhp {
            size: exchange.size_hint(),
            most: usize::MAX,
            waiting: Arc::clone(&waiting),
            gateway: Arc::clone(self),
            owner: owner.clone(),
        };
        // Without a body, the connection of the visitor can be over before the task begins. A
        // server that stops has to know of the work by then.
        let working = exchange.is_end_stream().then(|| self.later.begin());
        let reading = Reading {
            exchange,
            turn,
            first,
            working,
            waiting,
            transfer,
            gateway: Arc::clone(self),
            owner,
            response: seconds(destination.limits().response_seconds),
        };
        let idle = seconds(destination.limits().stream_idle_seconds);
        tokio::spawn(reading.run(rest(destination.limits()), idle));
        Ok(response.map(|()| Answer::Php(Box::new(answer))))
    }

    /// Wait until it is the turn of a request at the queue of `program`, if that has one. There
    /// is no turn either if a reload gives the socket to another site meanwhile.
    async fn turn(
        &self,
        destination: &Destination<'_>,
        program: &Program,
        queueing: &mut Queueing,
        wait: &mut Wait,
    ) -> Result<Option<Turn>, Failure> {
        let Some(turns) = &program.turns else {
            return Ok(None);
        };
        let left = LONGEST_WAIT.saturating_sub(queueing.waited);
        let start = Instant::now();
        let mut waits = pin!(turns.admit(queueing.who, queueing.in_front, left));
        // Most requests have a turn at once, and do not have to hear of a reload.
        let at_once = poll_fn(|cx| {
            Poll::Ready(match waits.as_mut().poll(cx) {
                Poll::Ready(turn) => Some(turn),
                Poll::Pending => None,
            })
        });
        let mut told = at_once.await;
        while told.is_none() {
            // Before the look, or a reload in between would wake nobody.
            let published = self.view.live().published();
            if self.is_lost(destination.site, &program.socket) {
                break;
            }
            told = tokio::select! {
                biased;
                turn = &mut waits => Some(turn),
                () = published => None,
            };
        }
        let waited = start.elapsed();
        queueing.waited += waited;
        // Nobody tried to connect meanwhile.
        wait.put_off(waited);
        match told {
            Some(Err(why)) => {
                let processes = u32::try_from(turns.processes());
                Err(Failure::AllBusy(processes.unwrap_or(u32::MAX), why))
            }
            Some(Ok(turn)) => Ok(Some(turn)),
            None => Ok(None),
        }
    }

    /// Send a request, again and again for as long as nothing of it has left, and wait for the
    /// head of its answer.
    async fn ask(
        self: &Arc<Self>,
        asking: &Asking,
        mut body: Collected,
        (own, destination): (Option<Program>, &Destination<'_>),
        (transfer, owner, watch): (&Transfer, &Owner, &Watch),
    ) -> Result<(Box<Exchange>, Option<Turn>, Response<()>), Failure> {
        // Before Pitu connects, because no process has to see that this is too large.
        let first = own.as_ref().map(|own| asking.params(&own.folder));
        let mut first = first.transpose()?;
        let is_head = asking.parts.method == Method::HEAD;
        let tried = Tried::default();
        let mut wait = Wait::default();
        let who = transfer.visitor().map(|visitor| visitor.address());
        let mut queueing = Queueing {
            who: who.unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            in_front: is_health(&asking.parts, asking.length),
            waited: Duration::ZERO,
        };
        let mut turn = None;
        loop {
            let program = || self.program(destination.site, own.as_ref(), &tried.has_failed);
            let next = program().map_err(Failure::Application)?;
            if !next.accepts(turn.as_ref()) {
                // Whoever waits holds no place somewhere else.
                drop(turn.take());
                turn = self
                    .turn(destination, &next, &mut queueing, &mut wait)
                    .await?;
                if !next.accepts(turn.as_ref()) {
                    // Only a reload does this, so each round needs another one.
                    continue;
                }
            }
            let opened = self.open_php(destination, &mut wait, program, &tried, turn.as_ref());
            let (socket, folder) = match opened.await {
                Ok(opened) => opened,
                Err(_) if tried.is_elsewhere.swap(false, Ordering::Relaxed) => continue,
                Err(failure) => {
                    // Others can try meanwhile, and this one joins them again.
                    turn = None;
                    if tried.passes.swap(false, Ordering::Relaxed)
                        && wait.pause(destination, &self.load.waiting).await
                    {
                        continue;
                    }
                    return Err(failure);
                }
            };
            wait.place = None;
            transfer.moved();
            let params = match (first.take(), &own) {
                (Some(params), Some(own)) if Arc::ptr_eq(&own.folder, &folder) => params,
                _ => asking.params(&folder)?,
            };
            let Collected {
                ready,
                rest,
                length,
            } = body;
            let settings = asking.settings;
            let exchange = Exchange::new(socket, params, is_head, ready, rest, length, settings);
            // On the heap, because the task that reads ahead takes it.
            let exchange = Box::new(exchange.map_err(|error| transfer.broken(why(&error)))?);
            let mut at_php = AtPhp {
                exchange: Some(exchange),
                turn: turn.take(),
                transfer,
                gateway: self,
                owner,
                limit: seconds(destination.limits().response_seconds),
            };
            let head = at_php.head(destination.limits(), watch).await?;
            let Some(mut exchange) = at_php.exchange.take() else {
                return Err(Failure::Application(Reason::NotSent));
            };
            let own_turn = at_php.turn.take();
            let is_last = head.is_err() || exchange.is_over();
            self.log.wrote(owner, &exchange.take_said(is_last));
            let failure = match head {
                Ok(head) => return Ok((exchange, own_turn, head)),
                // Pitu reads the body from the disk.
                Err(Error::Upload(_)) => Failure::Application(Reason::NotSaved),
                Err(error) => transfer.broken(why(&error)),
            };
            // PHP-FPM took the connection and closed it before the first byte left, as a
            // restart does with everybody in the queue.
            let Some((ready, rest)) = exchange.into_body() else {
                return Err(failure);
            };
            let count = self.load.for_php.hold(ready.len());
            body = Collected {
                ready: counted(ready, count),
                rest,
                length,
            };
            // The connection is closed, so the place is free.
            drop(own_turn);
            tried.has_failed.store(true, Ordering::Relaxed);
            if !wait.pause(destination, &self.load.waiting).await {
                return Err(failure);
            }
        }
    }

    /// What the next attempt of a request asks for, or why there is none. The first one belongs
    /// to the release where the request began, its `own`. Once that failed or its socket belongs
    /// to another site, the request takes the settings of the moment.
    fn program(
        &self,
        site: &Site,
        own: Option<&Program>,
        has_failed: &AtomicBool,
    ) -> Result<Program, Reason> {
        let is_lost = own.is_some_and(|own| self.is_lost(site, &own.socket));
        if is_lost || has_failed.load(Ordering::Relaxed) {
            let now = self.view.current();
            let id = site.id();
            let mut sites = now.config().sites.iter();
            // A site that is gone or has an application now ends as it began.
            if let Some(site) = sites.find(|site| site.has_id(&id) && site.php.is_some()) {
                return Program::of(&now, site).ok_or(Reason::NoProgram);
            }
        }
        if is_lost {
            return Err(Reason::PortMoved);
        }
        own.cloned().ok_or(Reason::NoProgram)
    }

    /// Whether a reload gave this socket of a site to another one in the meantime.
    fn is_lost(&self, site: &Site, socket: &Path) -> bool {
        let revision = self.view.current();
        revision.folders().is_given_away(socket, site)
    }

    /// Connect to PHP-FPM once, if `turn` is one of its queue. `tried` says whether another
    /// attempt can help, because it starts again or its queue is full.
    async fn open_php(
        &self,
        destination: &Destination<'_>,
        wait: &mut Wait,
        program: impl Fn() -> Result<Program, Reason>,
        tried: &Tried,
        turn: Option<&Turn>,
    ) -> Result<(Socket<UnixStream>, Arc<Path>), Failure> {
        let connect = || async {
            // `gone` has the reason.
            let program = program().map_err(|_| ErrorKind::NotFound)?;
            if !program.accepts(turn) {
                tried.is_elsewhere.store(true, Ordering::Relaxed);
                return Err(ErrorKind::NotFound.into());
            }
            let stream = UnixStream::connect(&program.socket).await?;
            // Only now, or this could change between the look and the connection.
            if self.is_lost(destination.site, &program.socket) {
                return Err(LOST.into());
            }
            Ok((stream, program.folder))
        };
        let dial = || async {
            let dialed = connect().await;
            if dialed.is_err() && !tried.is_elsewhere.load(Ordering::Relaxed) {
                tried.has_failed.store(true, Ordering::Relaxed);
            }
            dialed
        };
        // Nothing of this comes back before the next reload.
        let gone = || program().err();
        let why = |error: &io::Error| {
            let (reason, passes) = why_not(error);
            tried.passes.store(passes, Ordering::Relaxed);
            // Whoever pauses gives its turn back first, and this does not have it.
            (reason, false)
        };
        let ((stream, folder), place) = self.reach(destination, wait, dial, why, gone).await?;
        Ok((Socket::new(stream, place), folder))
    }

    /// Wait for `end` with a connection to PHP that no visitor waits for. There is no place for
    /// it if so many are kept already that another one could take the files of other sites. A
    /// reload can lower that number, and then some of them have to go.
    async fn keep_for_php(&self, end: impl Future<Output = ()>) -> Option<Taken> {
        let mut end = pin!(end);
        loop {
            // Before the look, or a reload in between would wake nobody.
            let published = self.view.live().published();
            let most = amount(self.view.current().config().kept_for_php());
            let place = self.load.kept.take(most)?;
            tokio::select! {
                biased;
                () = &mut end => return Some(place),
                () = published => {}
            }
        }
    }
}

/// A request at PHP-FPM whose answer has not begun.
///
/// PHP does not notice that a visitor left before it writes, and works on. So if this is
/// dropped, the connection stays until then, and with it the place among the processes. Nothing
/// more of the request leaves: the visitor may have heard that it failed.
struct AtPhp<'a> {
    exchange: Option<Box<Exchange>>,
    turn: Option<Turn>,
    transfer: &'a Transfer,
    gateway: &'a Arc<Gateway>,
    owner: &'a Owner,
    /// How long PHP may work on then.
    limit: Duration,
}

impl AtPhp<'_> {
    async fn head(
        &mut self,
        limits: &Limits,
        watch: &Watch,
    ) -> Result<Result<Response<()>, Error>, Failure> {
        match &mut self.exchange {
            Some(exchange) => head(&mut **exchange, self.transfer, limits, watch).await,
            None => Err(Failure::Application(Reason::NotSent)),
        }
    }
}

impl Drop for AtPhp<'_> {
    fn drop(&mut self) {
        let Some(mut exchange) = self.exchange.take() else {
            return;
        };
        // Without a byte of the request, no script begins.
        let has_place = self.turn.is_some() && exchange.sent_bytes() > 0;
        // There is no runtime any more when the server ends.
        let runtime = Handle::try_current().ok().filter(|_| has_place);
        // It can say why there is no answer.
        let said = exchange.take_said(runtime.is_none());
        self.gateway.log.wrote(self.owner, &said);
        let Some(runtime) = runtime else { return };
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        turn.drop_request();
        exchange.give_up();
        let (transfer, limit) = (self.transfer.without_place(), self.limit);
        let (gateway, owner) = (Arc::clone(self.gateway), self.owner.clone());
        runtime.spawn(async move {
            let end = until_php_writes(&mut exchange, &transfer, limit, |exchange, cx| {
                exchange.poll_head(cx).map(drop)
            });
            let place = gateway.keep_for_php(end).await;
            gateway.log.wrote(&owner, &exchange.take_said(true));
            // In this order, or the next request comes before the process is free.
            drop(exchange);
            drop((place, turn));
        });
    }
}

/// Wait for the next sign of a script whose visitor left, or for the end of the time.
async fn until_php_writes(
    exchange: &mut Exchange,
    transfer: &Transfer,
    limit: Duration,
    mut poll: impl FnMut(&mut Exchange, &mut Context<'_>) -> Poll<()>,
) {
    let deadline = Instant::now() + limit;
    let mut alarm = Alarm::default();
    poll_fn(|cx| {
        let sign = advance(exchange, transfer, cx, &mut poll);
        if sign.is_ready() {
            return sign;
        }
        alarm.poll(cx, deadline)
    })
    .await;
}

/// Send a request and wait for the head of its answer, as long as the limits allow.
async fn head<S, B>(
    exchange: &mut pitu_http::fastcgi::Exchange<S, B>,
    transfer: &Transfer,
    limits: &Limits,
    watch: &Watch,
) -> Result<Result<Response<()>, Error>, Failure>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error = BoxError> + Unpin,
{
    let mut alarm = Alarm::default();
    poll_fn(|cx| {
        let head = advance(exchange, transfer, cx, |exchange, cx| {
            exchange.poll_head(cx)
        });
        if let Poll::Ready(head) = head {
            return Poll::Ready(Ok(head));
        }
        let (limit, failure) = match overdue(exchange.stage(), limits) {
            // The visitor sent everything, so it is the disk that gives nothing.
            (_, Failure::Client(_)) => (for_disk(limits), Failure::Application(Reason::NotSaved)),
            overdue => overdue,
        };
        ready!(alarm.poll(cx, transfer.progress().since + limit));
        Poll::Ready(Err(transfer.blame(failure, watch)))
    })
    .await
}

impl Asking {
    fn params(&self, folder: &Path) -> Result<Params, Failure> {
        let params = params(self, folder);
        params.map_err(|TooLong| Failure::Refused(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE))
    }
}

/// Everything that PHP gets as `$_SERVER`. Only the headers come from the visitor, and each
/// of their names begins with `HTTP_`.
fn params(asking: &Asking, folder: &Path) -> Result<Params, TooLong> {
    let Asking {
        parts: request,
        caller,
        length,
        ..
    } = asking;
    let Caller {
        version,
        client,
        ends,
        ..
    } = &**caller;
    let folder = folder.as_os_str().as_bytes();
    let program = [folder, PROGRAM.as_bytes()].concat();
    let target = request.uri.path_and_query();
    let target = target.map_or("/", |target| target.as_str());
    let host = request.headers.get(header::HOST);
    let host = host.map_or(&b""[..], |host| host.as_bytes());
    // It is one of the names of the site, and maybe a port.
    let name = host.split(|&byte| byte == b':').next().unwrap_or_default();
    let mut params = Params::new();
    let mut add = |name: &str, value: &[u8]| params.add(name.as_bytes(), value);
    add("SCRIPT_FILENAME", &program)?;
    add("DOCUMENT_ROOT", folder)?;
    add("SCRIPT_NAME", PROGRAM.as_bytes())?;
    add("DOCUMENT_URI", PROGRAM.as_bytes())?;
    add("REQUEST_URI", target.as_bytes())?;
    let query = request.uri.query().unwrap_or_default();
    add("QUERY_STRING", query.as_bytes())?;
    add("REQUEST_METHOD", request.method.as_str().as_bytes())?;
    add("REQUEST_SCHEME", client.scheme().as_bytes())?;
    if client.is_secure {
        add("HTTPS", b"on")?;
    }
    if *length > 0 || request.headers.contains_key(header::CONTENT_LENGTH) {
        add("CONTENT_LENGTH", length.to_string().as_bytes())?;
    }
    let version: &[u8] = match *version {
        Version::HTTP_10 => b"HTTP/1.0",
        Version::HTTP_2 => b"HTTP/2.0",
        _ => b"HTTP/1.1",
    };
    add("SERVER_PROTOCOL", version)?;
    add("SERVER_SOFTWARE", b"Pitu")?;
    add("SERVER_NAME", name)?;
    let text = |address: IpAddr| address.to_canonical().to_string();
    add("SERVER_ADDR", text(ends.server).as_bytes())?;
    add("SERVER_PORT", client.port.to_string().as_bytes())?;
    add("REMOTE_ADDR", text(client.address).as_bytes())?;
    // Behind a proxy, nobody knows the port of the visitor.
    if !client.proxy.is_some_and(|proxy| proxy.names_visitor) {
        add("REMOTE_PORT", ends.client.to_string().as_bytes())?;
    }
    add("GATEWAY_INTERFACE", b"CGI/1.1")?;
    params.add_headers(&request.headers)?;
    Ok(params)
}

pub(super) fn length(bytes: &Bytes) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// The parts of an answer that wait for the visitor.
#[derive(Debug, Default)]
struct Waiting(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    parts: VecDeque<(Bytes, Held)>,
    bytes: usize,
    /// How the answer ended, after its last part.
    end: Option<Result<(), Error>>,
    /// Nobody wants the rest.
    is_gone: bool,
    /// There was some of it left then.
    is_dropped: bool,
    visitor: Option<Waker>,
    reading: Option<Waker>,
}

impl Waiting {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the visitor left before the end of an answer that is here. If not, the task
    /// hears of it.
    fn is_dropped(&self, cx: &Context<'_>) -> bool {
        let mut state = self.state();
        state.reading = Some(cx.waker().clone());
        state.is_dropped
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        change(&mut state);
        let visitor = state.visitor.take();
        drop(state);
        if let Some(visitor) = visitor {
            visitor.wake();
        }
    }
}

/// Everything came with the head. Only an answer shorter than it says can fail now.
async fn whole<S: AsyncRead + AsyncWrite + Unpin>(
    exchange: &mut pitu_http::fastcgi::Exchange<S, Rest>,
) -> Result<Bytes, Failure> {
    let mut body = Bytes::new();
    while let Some(part) = exchange.data().await {
        body = part.map_err(|_| Failure::Application(Reason::Refused(AnswerFault::Short)))?;
    }
    Ok(body)
}

/// The body of an answer that came with its head. It counts until all of it left.
pub(super) struct Whole {
    bytes: Bytes,
    most: usize,
}

impl Whole {
    fn new(bytes: Bytes, held: Held) -> Self {
        Self {
            bytes: counted(bytes, held),
            most: usize::MAX,
        }
    }

    /// Hand over at most this many bytes at once.
    pub(super) fn limit_parts(&mut self, bytes: usize) {
        self.most = bytes;
    }
}

impl Body for Whole {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        if self.bytes.is_empty() {
            return Poll::Ready(None);
        }
        let most = self.most;
        let part = take(&mut self.bytes, most);
        Poll::Ready(Some(Ok(Frame::data(part))))
    }

    fn is_end_stream(&self) -> bool {
        self.bytes.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(length(&self.bytes))
    }
}

/// The first `most` bytes, or all of them. Nothing stays behind that holds the memory.
fn take(bytes: &mut Bytes, most: usize) -> Bytes {
    if bytes.len() <= most {
        return std::mem::take(bytes);
    }
    bytes.split_to(most)
}

/// The body of an answer from PHP.
pub(super) struct FromPhp {
    waiting: Arc<Waiting>,
    /// The visitor can have this much at once. An answer is complete when the last of it is with
    /// an engine, and that must not be long before it leaves.
    most: usize,
    /// What is left, as far as the script announced it.
    size: SizeHint,
    gateway: Arc<Gateway>,
    owner: Owner,
}

impl FromPhp {
    /// The answer ends too early.
    pub(super) fn note_cut_off(&self, reason: Reason) {
        self.gateway.log.failed(&self.owner, reason);
    }

    /// Hand over at most this many bytes at once.
    pub(super) fn limit_parts(&mut self, bytes: usize) {
        self.most = bytes;
    }
}

impl Body for FromPhp {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let waiting = Arc::clone(&self.waiting);
        let mut state = waiting.state();
        if let Some((first, held)) = state.parts.front_mut() {
            let part = take(first, self.most);
            held.shrink(first.len());
            let is_gone = first.is_empty();
            state.bytes -= part.len();
            // Room for more is there with whole parts, so the task sleeps until then.
            let reading = if is_gone {
                state.parts.pop_front();
                state.reading.take()
            } else {
                None
            };
            drop(state);
            if let Some(reading) = reading {
                reading.wake();
            }
            if let Some(left) = self.size.exact() {
                self.size.set_exact(left.saturating_sub(length(&part)));
            }
            // An engine can hold it for as long as the visitor takes nothing.
            let held = self.gateway.load.passing.hold(part.len());
            let part = counted(part, held);
            return Poll::Ready(Some(Ok(Frame::data(part))));
        }
        if let Some(end) = &mut state.end {
            return Poll::Ready(std::mem::replace(end, Ok(())).err().map(Err));
        }
        state.visitor = Some(cx.waker().clone());
        // Nothing may be read ahead now, but whoever asks for a part gets it.
        let reading = state.reading.take();
        drop(state);
        if let Some(reading) = reading {
            reading.wake();
        }
        Poll::Pending
    }

    fn is_end_stream(&self) -> bool {
        self.size.exact() == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.size
    }
}

impl Drop for FromPhp {
    fn drop(&mut self) {
        let mut state = self.waiting.state();
        state.is_gone = true;
        let parts = std::mem::take(&mut state.parts);
        state.is_dropped = !parts.is_empty();
        let reading = state.reading.take();
        drop(state);
        drop(parts);
        if let Some(reading) = reading {
            reading.wake();
        }
    }
}

/// Takes an answer as fast as PHP writes it, so that a slow visitor holds no process.
struct Reading {
    exchange: Box<Exchange>,
    /// Its place among the processes. The connection closes first.
    turn: Option<Turn>,
    /// Counts what came with the head.
    first: Option<Held>,
    /// Counts the work after an answer without a body.
    working: Option<Working>,
    waiting: Arc<Waiting>,
    transfer: Arc<Transfer>,
    gateway: Arc<Gateway>,
    owner: Owner,
    /// How long PHP may work on for a visitor who left.
    response: Duration,
}

impl Reading {
    /// After the answer, PHP has `rest` to take some more of the request, and `idle` for the
    /// work of a script that has all of it.
    async fn run(mut self, rest: Duration, idle: Duration) {
        let is_whole = poll_fn(|cx| self.poll_answer(cx)).await;
        // Without this, a script that writes after its answer would be stopped.
        if is_whole && !self.exchange.is_over() {
            // The visitor can leave now, also when the server stops.
            let _working = self
                .working
                .take()
                .unwrap_or_else(|| self.gateway.later.begin());
            // It always has a place, because a script that answered must not be stopped.
            let _kept = self.turn.as_ref().map(|_| self.gateway.load.kept.hold(1));
            self.exchange.limit_parts(PART);
            let (mut has_place, mut is_given_up) = (true, false);
            let answered = Instant::now();
            let mut alarm = Alarm::default();
            poll_fn(|cx| {
                // Whoever drops the answer drops the rest of the form too. The last of it can
                // wait for the socket when all of it is here.
                let is_sending =
                    self.exchange.is_uploading() || self.exchange.stage() == Stage::Sending;
                if is_sending && self.waiting.is_dropped(cx) {
                    self.exchange.give_up();
                    is_given_up = true;
                    if let Some(turn) = &mut self.turn {
                        turn.drop_request();
                    }
                }
                let end = advance(&mut *self.exchange, &self.transfer, cx, Exchange::poll_end);
                self.report(false);
                if let Poll::Ready(end) = end {
                    if matches!(end, Err(Error::Upload(_))) {
                        // The visitor has the whole answer, and PHP a part of the body.
                        self.gateway.log.failed(&self.owner, Reason::LostUpload);
                    }
                    return Poll::Ready(());
                }
                if has_place && !self.exchange.is_uploading() {
                    // The visitor owes nothing more. The place is free when the answer is out.
                    self.transfer = Arc::new(self.transfer.without_place());
                    has_place = false;
                }
                let is_sent = self.exchange.stage() == Stage::Sent;
                // A script with a part of the form has no work that is worth the long time.
                let rest = if is_sent && !is_given_up { idle } else { rest };
                // While the visitor is slow, the alarm of the upload wakes this task.
                let Some(deadline) = self.transfer.rest_ends(answered, rest) else {
                    return Poll::Pending;
                };
                alarm.poll(cx, deadline)
            })
            .await;
        }
        let has_left = !is_whole && self.waiting.state().is_gone;
        if let Some(turn) = self.turn.as_mut().filter(|_| has_left) {
            turn.drop_request();
            self.exchange.give_up();
            self.exchange.limit_parts(PART);
            // Only the place among the processes stays, and none of the visitor.
            self.transfer = Arc::new(self.transfer.without_place());
            let (exchange, transfer) = (&mut self.exchange, &self.transfer);
            let end = until_php_writes(exchange, transfer, self.response, |exchange, cx| {
                exchange.poll_data(cx).map(drop)
            });
            let place = self.gateway.keep_for_php(end).await;
            self.report(true);
            // In this order, as above.
            drop(self.exchange);
            drop(place);
            return;
        }
        self.report(true);
    }

    /// Make room for one more part before it is read, and say how large that may be. Without
    /// room, it waits at PHP.
    fn room(&self, state: &State) -> Option<(Held, usize)> {
        let for_php = &self.gateway.load.for_php;
        if state.parts.is_empty() && state.visitor.is_some() {
            // Whoever asks for a part always gets it, or nothing would ever go on. It leaves at
            // once, so it does not count.
            return Some((for_php.hold(0), PART));
        }
        let most = AHEAD.saturating_sub(state.bytes).min(PART);
        if most == 0 {
            return None;
        }
        let others = self.gateway.load.passing.count();
        let held = for_php.try_hold(most, FOR_ANSWERS.saturating_sub(others))?;
        Some((held, most))
    }

    /// Read until the end of the answer. Returns whether the visitor can have all of it.
    fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<bool> {
        loop {
            // Before the look at the visitor, who leaves with the last byte.
            if self.exchange.is_end_stream() {
                return Poll::Ready(self.end(Ok(())));
            }
            let first = self.first.take();
            let mut state = self.waiting.state();
            if state.is_gone {
                return Poll::Ready(false);
            }
            // For when a part leaves, and for when the visitor does.
            state.reading = Some(cx.waker().clone());
            // What came with the head is here already.
            let first = first.map(|held| (held, PART));
            let room = first.or_else(|| self.room(&state));
            drop(state);
            let Some((mut held, most)) = room else {
                let sent = advance(&mut *self.exchange, &self.transfer, cx, |exchange, cx| {
                    exchange.poll_upload(cx)
                });
                return match sent {
                    Poll::Ready(Err(error)) => Poll::Ready(self.end(Err(error))),
                    _ => Poll::Pending,
                };
            };
            self.exchange.limit_parts(most);
            let part = advance(&mut *self.exchange, &self.transfer, cx, |exchange, cx| {
                exchange.poll_data(cx)
            });
            self.report(false);
            match ready!(part) {
                Some(Ok(part)) => {
                    held.shrink(part.len());
                    self.waiting.change(|state| {
                        state.bytes += part.len();
                        state.parts.push_back((part, held));
                    });
                }
                Some(Err(error)) => return Poll::Ready(self.end(Err(error))),
                None => return Poll::Ready(self.end(Ok(()))),
            }
        }
    }

    fn end(&self, end: Result<(), Error>) -> bool {
        let is_whole = end.is_ok();
        self.waiting.change(|state| {
            state.end = Some(end);
        });
        is_whole
    }

    /// Pass on what PHP wrote for the log, and with `is_last` also a line without an end.
    fn report(&mut self, is_last: bool) {
        let said = self.exchange.take_said(is_last);
        self.gateway.log.wrote(&self.owner, &said);
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::sleep;

    use super::super::upload::tests::{Trickle, upload};
    use super::*;
    use crate::config::Server;

    const SECOND: Duration = Duration::from_secs(1);

    #[tokio::test]
    async fn failure_reasons_after_the_php_head_keep_the_status() {
        use crate::failures::Writer;
        use crate::metrics::{End, SiteMetrics};
        use crate::server::observation::Guard;
        use crate::server::{Log, Reply, transfer::Reservation};
        use http_body_util::BodyExt;

        let (tx, rx) = std::sync::mpsc::channel();
        let writer = Writer::start(move |line| tx.send(line.to_owned()).unwrap()).unwrap();
        let (mut gateway, ..) = crate::server::gateway::tests::gateway_at("", 8001);
        gateway.log = Log::new(Some(writer.failures()));
        let gateway = Arc::new(gateway);
        let waiting = Arc::new(Waiting::default());
        waiting.change(|state| {
            state.end = Some(Err(Error::Upload("private".into())));
        });
        let response = Response::new(Answer::Php(Box::new(FromPhp {
            waiting,
            most: PART,
            size: SizeHint::with_exact(9),
            gateway: Arc::clone(&gateway),
            owner: Owner {
                site: "shop".into(),
                port: 0,
            },
        })));
        let row = Arc::new(SiteMetrics::default());
        let watch = gateway.watch();
        let guard = Box::new(Guard::new(Arc::clone(&row), Instant::now(), &watch));
        let guard = guard.handoff(&response, false);
        let mut reply = Reply::new(
            response.into_body(),
            watch,
            Reservation::Direct(None),
            crate::drops::Pending::default(),
            None,
            false,
            guard,
        );
        assert!(reply.frame().await.unwrap().is_err());
        drop(reply);
        assert_eq!(row.requests(), 1);
        assert_eq!(row.responses(Some(StatusCode::OK)), 1);
        assert_eq!(row.answers(End::Unknown), 1);
        writer.finish().await;
        let lines: Vec<_> = rx.try_iter().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("disk"));
        assert!(
            !lines[0].contains("503") && !lines[0].contains("private"),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn failure_reasons_for_a_short_buffered_answer() {
        let (near, mut far) = tokio::io::duplex(1024);
        let mut exchange = pitu_http::fastcgi::Exchange::new(
            near,
            Params::new(),
            false,
            Bytes::new(),
            None,
            0,
            Settings::default(),
        )
        .unwrap();
        let data = b"Content-Length: 9\r\n\r\nshort";
        let mut answer = vec![1, 6, 0, 1, 0, u8::try_from(data.len()).unwrap(), 0, 0];
        answer.extend_from_slice(data);
        answer.extend_from_slice(&[1, 3, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        far.write_all(&answer).await.unwrap();
        far.shutdown().await.unwrap();
        exchange.head().await.unwrap();
        assert!(exchange.is_over());
        let failure = whole(&mut exchange).await.unwrap_err();
        assert_eq!(failure.response().status(), StatusCode::BAD_GATEWAY);
        assert!(matches!(
            failure,
            Failure::Application(Reason::Refused(AnswerFault::Short))
        ));
    }

    #[test]
    fn failure_reasons_for_php_connections() {
        let dial = |kind: ErrorKind| why_not(&kind.into());
        assert_eq!(dial(ErrorKind::TimedOut), (Reason::NotAccepted, false));
        assert_ne!(
            dial(ErrorKind::NotFound),
            dial(ErrorKind::ConnectionRefused)
        );
        assert!(dial(ErrorKind::NotFound).1 && dial(ErrorKind::ConnectionRefused).1);
        assert_eq!(
            dial(ErrorKind::PermissionDenied),
            (Reason::SocketRefused, false)
        );
        assert_eq!(dial(ErrorKind::WouldBlock), (Reason::Busy, true));
    }

    /// A reload can come between the turn and the connection.
    #[tokio::test]
    async fn a_turn_is_good_only_at_its_own_queue() {
        let queues = [1, 1].map(|processes| Arc::new(Turns::new(processes)));
        let who = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let turn = queues[0].wait(who, false, SECOND).await;
        assert!(turn.is_some());
        for (turns, turn, expected) in [
            (Some(&queues[0]), &turn, true),
            (Some(&queues[1]), &turn, false),
            (None, &turn, false),
            (Some(&queues[0]), &None, false),
            (None, &None, true),
        ] {
            assert_eq!(is_right(turns, turn.as_ref()), expected, "{turns:?}");
        }
    }

    /// PHP can take all that is there at once, and then it is the turn of the disk. The visitor
    /// sent everything long ago.
    #[tokio::test(start_paused = true)]
    async fn a_disk_has_the_whole_time_after_php_was_slow_and_its_own_fault() {
        let limits = Limits {
            stream_idle_seconds: 5,
            ..Limits::default()
        };
        // When the rest of the form comes, and when the visitor has an answer.
        for (rest, expected) in [(6, 6), (8, 8), (10, 9)] {
            let (near, mut far) = tokio::io::duplex(300);
            let mut params = Params::new();
            params.add(b"SCRIPT_FILENAME", b"/index.php").unwrap();
            let (settings, start) = (Settings::default(), Instant::now());
            let form = upload(Trickle::new(1, SECOND * rest, 1), u64::MAX);
            let transfer = Arc::clone(&form.transfer);
            let ready = Bytes::from(vec![b'x'; 400]);
            let exchange = pitu_http::fastcgi::Exchange::new;
            let exchange = exchange(near, params, false, ready, Some(form), 401, settings);
            let watch = Watch::new(&Server::default());
            let visitor = async {
                let mut exchange = exchange.unwrap();
                let head = head(&mut exchange, &transfer, &limits, &watch).await;
                (head.map(Result::unwrap), start.elapsed().as_secs())
            };
            let php = async {
                sleep(SECOND * 4).await;
                far.read_to_end(&mut Vec::new()).await.unwrap();
                let _ = far.write_all(b"\x01\x06\0\x01\0\x02\0\0\r\n").await;
            };
            let ((head, elapsed), ()) = tokio::join!(visitor, php);
            assert_eq!(elapsed, expected);
            match head {
                Ok(head) => assert!(head.status() == StatusCode::OK && rest < 9),
                Err(failure) => {
                    let is_of_disk = matches!(failure, Failure::Application(Reason::NotSaved));
                    assert!(is_of_disk && rest > 9);
                }
            }
        }
    }

    /// PHP-FPM can take a while before it makes room for the last bytes.
    #[tokio::test(start_paused = true)]
    async fn the_time_to_answer_begins_with_the_last_byte() {
        let limits = Limits {
            response_seconds: 2,
            stream_idle_seconds: 60,
            ..Limits::default()
        };
        // How long it takes for the answer, and when the visitor has one.
        for (work, expected) in [(1, 11), (3, 12)] {
            let (near, mut far) = tokio::io::duplex(300);
            let mut params = Params::new();
            params.add(b"SCRIPT_FILENAME", &[b'x'; 500]).unwrap();
            let settings = Settings::default();
            let rest = None::<Upload<Full<Bytes>>>;
            let exchange = pitu_http::fastcgi::Exchange::new;
            let mut exchange =
                exchange(near, params, false, Bytes::new(), rest, 0, settings).unwrap();
            let start = Instant::now();
            let php = async {
                sleep(SECOND * 10).await;
                far.read_to_end(&mut Vec::new()).await.unwrap();
                sleep(SECOND * work).await;
                let _ = far.write_all(b"\x01\x06\0\x01\0\x02\0\0\r\n").await;
            };
            let transfer = Transfer::new(None);
            let watch = Watch::new(&Server::default());
            let visitor = async {
                let head = head(&mut exchange, &transfer, &limits, &watch).await;
                (head.map(Result::unwrap), start.elapsed().as_secs())
            };
            let ((head, elapsed), ()) = tokio::join!(visitor, php);
            assert_eq!(elapsed, expected);
            match head {
                Ok(head) => assert_eq!((head.status(), work), (StatusCode::OK, 1)),
                Err(failure) => {
                    let is_late = matches!(failure, Failure::Application(Reason::NoAnswer));
                    assert!(is_late && work == 3);
                }
            }
        }
    }
}
