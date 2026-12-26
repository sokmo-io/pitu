//! Requests to PHP-FPM. [RFC 0009] has the reasons.
//!
//! One process of PHP serves one connection at a time, and there are few of them. So Pitu
//! connects when it has something to send, and takes the answer as fast as PHP writes it.
//! After the first byte of a request has left, nobody sends that request again.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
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
use tokio::time::Instant;

use super::exchange::{Socket, advance, why};
use super::{
    Answer, Arriving, Failure, Gateway, Owner, Transfer, Upload, Wait, overdue, rest, seconds,
    settings,
};
use crate::client::Client;
use crate::config::{Limits, Site};
use crate::cores::Working;
use crate::failures::Reason;
use crate::files::folder::Folder;
use crate::forwarding::strip_hop_by_hop;
use crate::limits::lacks_files;
use crate::live::Revision;
use crate::load::Held;
use crate::watch::{Alarm, Watch};

/// PHP hears of a request when this much of its body is there, or all of it.
const COLLECTED: usize = 64 * 1024;
/// So much of an answer waits for one visitor.
const AHEAD: usize = 512 * 1024;
/// So much of all bodies and answers waits together.
const TOGETHER: usize = 32 * 1024 * 1024;
/// Nothing is read ahead above this. An answer can wait at PHP, and a form cannot.
const FOR_ANSWERS: usize = TOGETHER / 4 * 3;
/// The most that is read from PHP at once.
const PART: usize = 64 * 1024;
/// The only program that runs, from the public folder of the site.
const PROGRAM: &str = "/index.php";

type Exchange = pitu_http::fastcgi::Exchange<Socket<UnixStream>, Upload<Arriving>>;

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
}

/// The body of a request before PHP hears of it.
struct Collected {
    ready: Bytes,
    /// What has not arrived yet.
    rest: Option<Upload<Arriving>>,
    length: u64,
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

fn counted(bytes: Bytes, held: Held) -> Bytes {
    Bytes::from_owner(Counted { bytes, _held: held })
}

/// The program of a site and the socket of the PHP-FPM that runs it.
#[derive(Clone)]
struct Program {
    folder: Arc<Folder>,
    socket: PathBuf,
}

impl Program {
    fn of(revision: &Revision, site: &Site) -> Option<Self> {
        let (folder, socket) = revision.folders().of(site)?.program()?;
        Some(Self {
            folder: Arc::clone(folder),
            socket: socket.to_owned(),
        })
    }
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
        _ if lacks_files(error) => (Reason::NoFile, false),
        // Without a socket, PHP-FPM starts again just now.
        ErrorKind::ConnectionRefused | ErrorKind::NotFound => (Reason::NotListening, true),
        // Its queue is full.
        ErrorKind::WouldBlock => (Reason::Busy, true),
        ErrorKind::PermissionDenied => (Reason::SocketRefused, false),
        LOST => (Reason::PortMoved, true),
        _ => (Reason::Unreachable, false),
    }
}

impl Gateway {
    /// Let PHP-FPM answer a request, and wait for the head of its answer.
    pub(super) async fn php(
        self: &Arc<Self>,
        request: Request<Upload<Arriving>>,
        caller: Box<Caller>,
        (revision, site): (&Revision, &Site),
        many: bool,
        watch: &Watch,
    ) -> Result<Response<Answer>, Failure> {
        // PHP is read as fast as it writes, whatever the engine of the visitor can send.
        let settings = settings(many, false);
        let (parts, body) = request.into_parts();
        let transfer = Arc::clone(&body.transfer);
        let body = self.collect(body, site, watch).await?;
        let owner = Owner::new(site);
        let asking = Asking {
            parts,
            caller,
            length: body.length,
            settings,
        };
        let of_request = (&*transfer, &owner, watch);
        let asked = self.ask(&asking, body, (revision, site), of_request);
        let (mut exchange, mut response) = asked.await?;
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
            // Everything is here already, in one part.
            let mut body = Bytes::new();
            while let Some(part) = exchange.data().await {
                // Nothing but an answer that is shorter than it says can go wrong now.
                body = part.map_err(|_| Failure::Application(Reason::InvalidAnswer))?;
            }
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
            first,
            working,
            waiting,
            transfer,
            gateway: Arc::clone(self),
            owner,
        };
        let idle = seconds(site.limits.stream_idle_seconds);
        tokio::spawn(reading.run(rest(&site.limits), idle));
        Ok(response.map(|()| Answer::Php(Box::new(answer))))
    }

    /// Send a request, again and again for as long as nothing of it has left, and wait for the
    /// head of its answer.
    async fn ask(
        &self,
        asking: &Asking,
        mut body: Collected,
        (revision, site): (&Revision, &Site),
        (transfer, owner, watch): (&Transfer, &Owner, &Watch),
    ) -> Result<(Box<Exchange>, Response<()>), Failure> {
        let own = Program::of(revision, site);
        // Before Pitu connects, because no process has to see that this is too large.
        let first = own.as_ref().map(|own| asking.params(&own.folder));
        let mut first = first.transpose()?;
        let is_head = asking.parts.method == Method::HEAD;
        let has_failed = AtomicBool::new(false);
        let mut wait = Wait::default();
        loop {
            let program = || self.program(site, own.as_ref(), &has_failed);
            let opened = self.open_php(site, &mut wait, program, &has_failed);
            let (socket, folder) = opened.await?;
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
            let mut exchange = Box::new(exchange.map_err(|error| transfer.broken(why(&error)))?);
            let head = head(&mut *exchange, transfer, &site.limits, watch).await;
            let is_last = !matches!(head, Ok(Ok(_))) || exchange.is_over();
            self.log.wrote(owner, &exchange.take_said(is_last));
            let failure = match head? {
                Ok(head) => return Ok((exchange, head)),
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
            has_failed.store(true, Ordering::Relaxed);
            if !wait.pause(site, &self.load.waiting).await {
                return Err(failure);
            }
        }
    }

    /// Wait for all of a body, or for the first part of a long one. A form that arrives slowly
    /// would hold a process for all of that time.
    async fn collect(
        &self,
        mut body: Upload<Arriving>,
        site: &Site,
        watch: &Watch,
    ) -> Result<Collected, Failure> {
        let transfer = Arc::clone(&body.transfer);
        let announced = body.size_hint().exact();
        let waiting = &self.load.for_php;
        let (mut ready, mut held) = (Bytes::new(), None::<Held>);
        let ended = loop {
            if body.is_end_stream() {
                break true;
            }
            // One more look after the last byte tells the visitor's connection that this is it.
            let is_all = announced == Some(length(&ready));
            if ready.len() > COLLECTED && !is_all {
                break false;
            }
            let is_full = !ready.is_empty() && !is_all && waiting.count() >= TOGETHER;
            if is_full && announced.is_some_and(|length| length > COLLECTED as u64) {
                break false;
            }
            // A slow visitor has a limit in the body. This one is for a visitor who may not send.
            let frame = tokio::select! {
                biased;
                frame = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)) => frame,
                // PHP would run a small one that breaks off after this, without the rest of it.
                // hyper needs one turn to pass on what it has already.
                () = tokio::task::yield_now(), if is_full => {
                    return Err(Failure::Application(Reason::NoRoom));
                }
                failure = transfer.overdue(&site.limits, watch) => return Err(failure),
            };
            let part = match frame.transpose() {
                Ok(Some(frame)) => frame.into_data().unwrap_or_default(),
                Ok(None) => break true,
                Err(_) => return Err(transfer.broken(Reason::NotSent)),
            };
            if ready.is_empty() {
                ready = part;
            } else if !part.is_empty() {
                let mut both = ready
                    .try_into_mut()
                    .unwrap_or_else(|part| (&part[..]).into());
                both.extend_from_slice(&part);
                ready = both.freeze();
            }
            match &mut held {
                Some(held) => held.set(ready.len()),
                held => *held = Some(waiting.hold(ready.len())),
            }
            // Some engines know already that this was the last part, and others do not. The
            // answer is the same.
            if announced.is_none() && ready.len() > COLLECTED {
                break false;
            }
        };
        let length = match announced {
            _ if ended => length(&ready),
            Some(length) => length,
            // PHP reads as much as the length says, and would see an empty form.
            None => return Err(Failure::Refused(StatusCode::LENGTH_REQUIRED)),
        };
        let ready = match held {
            Some(held) => counted(ready, held),
            None => ready,
        };
        Ok(Collected {
            ready,
            rest: (!ended).then_some(body),
            length,
        })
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

    /// Connect to PHP-FPM. While it starts again or its queue is full, this waits.
    async fn open_php(
        &self,
        site: &Site,
        wait: &mut Wait,
        program: impl Fn() -> Result<Program, Reason>,
        has_failed: &AtomicBool,
    ) -> Result<(Socket<UnixStream>, Arc<Folder>), Failure> {
        let connect = || async {
            // `gone` has the reason.
            let program = program().map_err(|_| ErrorKind::NotFound)?;
            let stream = UnixStream::connect(&program.socket).await?;
            // Only now, or this could change between the look and the connection.
            if self.is_lost(site, &program.socket) {
                return Err(LOST.into());
            }
            Ok((stream, program.folder))
        };
        let dial = || async {
            let dialed = connect().await;
            if dialed.is_err() {
                has_failed.store(true, Ordering::Relaxed);
            }
            dialed
        };
        // Nothing of this comes back before the next reload.
        let gone = || program().err();
        let ((stream, folder), place) = self.reach(site, wait, dial, why_not, gone).await?;
        Ok((Socket::new(stream, place), folder))
    }
}

/// Send a request and wait for the head of its answer, as long as the limits allow.
async fn head<S, B>(
    exchange: &mut pitu_http::fastcgi::Exchange<S, Upload<B>>,
    transfer: &Transfer,
    limits: &Limits,
    watch: &Watch,
) -> Result<Result<Response<()>, Error>, Failure>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes> + Unpin,
{
    let mut alarm = Alarm::default();
    poll_fn(|cx| {
        let head = advance(exchange, transfer, cx, |exchange, cx| {
            exchange.poll_head(cx)
        });
        if let Poll::Ready(head) = head {
            return Poll::Ready(Ok(head));
        }
        let (limit, failure) = overdue(exchange.stage(), limits);
        ready!(alarm.poll(cx, transfer.progress().since + limit));
        Poll::Ready(Err(transfer.blame(failure, watch)))
    })
    .await
}

impl Asking {
    fn params(&self, folder: &Folder) -> Result<Params, Failure> {
        let params = params(self, folder.real());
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

fn length(bytes: &Bytes) -> u64 {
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
    visitor: Option<Waker>,
    reading: Option<Waker>,
}

impl Waiting {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// Whose answer this is.
    pub(super) fn origin(&self) -> (&Gateway, &Owner) {
        (&self.gateway, &self.owner)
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
    /// Counts what came with the head.
    first: Option<Held>,
    /// Counts the work after an answer without a body.
    working: Option<Working>,
    waiting: Arc<Waiting>,
    transfer: Arc<Transfer>,
    gateway: Arc<Gateway>,
    owner: Owner,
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
            self.exchange.limit_parts(PART);
            let mut has_place = true;
            let answered = Instant::now();
            let mut alarm = Alarm::default();
            poll_fn(|cx| {
                let end = advance(&mut *self.exchange, &self.transfer, cx, Exchange::poll_end);
                self.report(false);
                if end.is_ready() {
                    return Poll::Ready(());
                }
                if has_place && !self.exchange.is_uploading() {
                    // The visitor owes nothing more. The place is free when the answer is out.
                    self.transfer = Arc::new(self.transfer.without_place());
                    has_place = false;
                }
                let is_sent = self.exchange.stage() == Stage::Sent;
                let rest = if is_sent { idle } else { rest };
                // While the visitor is slow, the alarm of the upload wakes this task.
                let Some(deadline) = self.transfer.rest_ends(answered, rest) else {
                    return Poll::Pending;
                };
                alarm.poll(cx, deadline)
            })
            .await;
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
        self.waiting.change(|state| state.end = Some(end));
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

    use super::super::Cut;
    use super::super::tests::{Trickle, upload};
    use super::*;
    use crate::config::Server;

    const SECOND: Duration = Duration::from_secs(1);

    /// PHP can take all that is there at once, and then it is the turn of the visitor.
    #[tokio::test(start_paused = true)]
    async fn a_visitor_has_the_whole_time_after_php_was_slow() {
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
                    assert!(matches!(failure, Failure::Client(Cut::TooSlow)) && rest > 9);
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
