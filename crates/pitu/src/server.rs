//! The HTTP server and streaming proxy, built on hyper and rustls.
//!
//! Only this module, the one below it and the client for certificates in
//! [`acme`](crate::acme) know the engine. They ask
//! [`proxy::decide`] what to do with a request, move the bytes and apply the
//! [`limits`]. One thread accepts all connections and applies the cap.
//! [`Cores`] serve them. `secured` adds TLS and HTTP/2, and `visitor` is the other
//! engine for HTTP/1.1.

mod collecting;
mod exchange;
mod files;
mod php;
mod reported;
mod secured;
mod tunnel;
mod visitor;

use std::convert::Infallible;
use std::error::Error;
use std::future::poll_fn;
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::net::{self, IpAddr, Shutdown, SocketAddr};
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use http::header::{self, HeaderMap, HeaderValue};
use http::request::Parts;
use http::{Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::http1 as client;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::Stage;
use pitu_http::answer::{ends_with_head, one_length};
use pitu_http::http2::Why;
use pitu_http::patience::Longest;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout};

use crate::client::Proxy;
use crate::config::{ApplicationClient, Limits, Site, VisitorEngine};
use crate::cores::{Cores, Later};
use crate::dates;
use crate::disk::Disk;
use crate::drops::{Drops, Pending};
use crate::early::Early;
use crate::failures::{Failures, Reason};
use crate::forwarding::{Peer, is_websocket, strip_hop_by_hop};
use crate::limits::{self, MAX_WAITING, Pace};
use crate::live::{Live, Revision, View};
use crate::load::{self, Asked, Connected, Load, Taken, Visitor};
use crate::parts::Waiting;
use crate::pool::Pool;
use crate::proxy::{self, Action, Https, upstream};
use crate::room::{self, Room};
use crate::streams::{self, Uploading};
use crate::tls::Certificate;
use crate::turns;
use crate::uploads::{self, Store};
use crate::watch::{Alarm, ClientSocket, Moment, Observe, Watch, Watched};
use exchange::{EarlyAnswer, Own};
use files::Sending;
use php::{Caller, Ends, FromPhp, Whole};
use reported::{Current, Reported};
use tunnel::Tunnel;
use visitor::Arriving;

/// How long an unused connection to an application stays open.
const IDLE_LIMIT: Duration = Duration::from_secs(30);
/// How often Pitu looks for unused connections to close.
const IDLE_CHECK: Duration = Duration::from_secs(5);
/// How often Pitu looks whether a slow client has sent more of a request that was
/// answered already.
const CLIENT_CHECK: Duration = Duration::from_secs(1);
/// So many threads wait for the disk at least. With more cores there is one for each.
const DISK_THREADS: usize = 4;
/// Pause while every accept fails, which usually means too many open files.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);
/// The most that Linux keeps for a client before it sends it. Without this it takes up to
/// 4 MiB after a fast start, and says only after a third of that has left that it takes
/// more. If the line becomes slow in between, that is longer than anybody waits.
#[cfg(target_os = "linux")]
const UNSENT: u32 = 128 * 1024;
/// The most that Pitu reads from an application at once for a request over
/// HTTP/2, and so also the most for the headers of that response. One client can
/// have many of them. HTTP/1.1 has one, and larger parts make downloads faster.
const ANSWER_BUFFER: usize = streams::BUFFER as usize;
/// The most that comes with the headers of an answer, where the engine tells the answer
/// later how much of it can leave. It is one record.
const FIRST_PART: usize = 16 * 1024;
/// The answer to a connection above the cap. Pitu does not read its request.
const FULL: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nconnection: close\r\n\
    content-type: text/plain; charset=utf-8\r\ncontent-length: 24\r\n\r\n\
    503 Service Unavailable\n";

type BoxError = Box<dyn Error + Send + Sync>;
/// A place for the socket to an application that agreed to a WebSocket.
type Agreed = Mutex<Option<Box<Tunnel>>>;

/// The sockets of a server.
#[derive(Debug, Default)]
pub struct Listeners {
    /// For plain HTTP/1.1.
    pub http: Vec<TcpListener>,
    /// For TLS, with HTTP/2 or HTTP/1.1.
    pub https: Vec<TcpListener>,
}

/// A server that is ready to accept connections.
pub struct Server {
    live: Arc<Live>,
    load: Arc<Load>,
    patience: Longest,
    log: Log,
    disk: Arc<Disk>,
    uploads: Arc<Store>,
}

impl Server {
    /// Prepare to serve the sites of `live` on this number of CPU cores. See
    /// [`count`](crate::cores::count).
    pub fn new(live: Arc<Live>, cores: usize) -> Self {
        let load = Arc::new(Load::new(cores.max(1)));
        Self {
            live,
            load,
            disk: Arc::new(Disk::new(cores.max(DISK_THREADS))),
            uploads: Arc::new(Store::new(uploads::FOLDER.into())),
            patience: Longest::default(),
            log: Log::new(None),
        }
    }

    /// Tell `failures` why requests fail. Whoever started its
    /// [`Writer`](crate::failures::Writer) also finishes it, after the server.
    #[must_use]
    pub fn reporting(self, failures: Arc<Failures>) -> Self {
        let log = Log::new(Some(failures));
        Self { log, ..self }
    }

    /// Let large bodies for PHP wait there, and not in the usual [`FOLDER`](uploads::FOLDER).
    #[must_use]
    pub fn saving(self, uploads: Arc<Store>) -> Self {
        Self { uploads, ..self }
    }

    /// Wait less long than usual for a visitor who allows too little, and for a socket that
    /// takes too little, so that a test does not have to. This is not a setting.
    #[doc(hidden)]
    #[must_use]
    pub fn with_patience(self, window: Duration, socket: Duration) -> Self {
        let patience = Longest { window, socket };
        Self { patience, ..self }
    }

    /// Counts of what the server holds. They stay valid while it runs.
    pub fn load(&self) -> Arc<Load> {
        Arc::clone(&self.load)
    }

    /// The threads that wait for the disk, so that a test can keep them busy.
    #[doc(hidden)]
    pub fn disk(&self) -> Arc<Disk> {
        Arc::clone(&self.disk)
    }

    /// Serve until `shutdown` completes, then finish open requests.
    ///
    /// Returns the number of connections that were still busy after `drain`
    /// and had to be cut off.
    ///
    /// # Errors
    ///
    /// Returns an error if a listener or a core cannot start, or if a core
    /// stops by itself. The caller should then end the process, because the
    /// other cores still finish their requests.
    pub async fn serve(
        self,
        listeners: Listeners,
        shutdown: impl Future<Output = ()>,
        drain: Duration,
    ) -> io::Result<usize> {
        let Self {
            live,
            load,
            patience,
            log,
            disk,
            uploads,
        } = self;
        let Listeners { http, https } = listeners;
        let plain = http.len();
        let listeners: Vec<_> = http.into_iter().chain(https).collect();
        let mut ports = Vec::with_capacity(listeners.len());
        for listener in &listeners {
            ports.push(listener.local_addr()?.port());
            // An old system without it still works.
            #[cfg(target_os = "linux")]
            let _ = keep_little_unsent(listener);
        }
        let https: Arc<[_]> = ports[plain..].into();
        let pools: Arc<[_]> = load.cores.iter().map(|_| Pool::default()).collect();
        let room = Arc::new(Room::new(load.cores.len()));
        let mut cores = Cores::start(&load.cores, drain, |core, later| {
            let gateway = Arc::new(Gateway {
                view: View::new(Arc::clone(&live)),
                load: Arc::clone(&load),
                pools: Arc::clone(&pools),
                room: Arc::clone(&room),
                disk: Arc::clone(&disk),
                uploads: Arc::clone(&uploads),
                https: Arc::clone(&https),
                patience,
                log: log.clone(),
                later: later.clone(),
                core,
            });
            move |client, stopping| Arc::clone(&gateway).connection(client, stopping)
        })?;
        let mut shutdown = pin!(shutdown);
        let mut idle_check = interval(IDLE_CHECK);
        idle_check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut next = 0;
        let mut failures = 0_u32;
        loop {
            let (index, accepted) = tokio::select! {
                () = &mut shutdown => break,
                error = cores.failed() => return Err(error),
                now = idle_check.tick() => {
                    if let Some(limit) = now.checked_sub(IDLE_LIMIT) {
                        pools.iter().for_each(|pool| pool.expire(limit));
                    }
                    continue;
                }
                accepted = accept(&listeners, &mut next) => accepted,
            };
            let (stream, client) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    failures = failures.saturating_add(1);
                    let stays = limits::accept_waits(failures);
                    if let Some(reason) = Reason::of_accept(&error, stays) {
                        log.note(None, reason, 0);
                    }
                    if stays {
                        sleep(ACCEPT_RETRY).await;
                    }
                    continue;
                }
            };
            failures = 0;
            // The core registers the socket with its own runtime.
            let Ok(stream) = stream.into_std() else {
                continue;
            };
            let secure = index >= plain;
            let place = match Entrance::new(&live.current(), &load, client.ip()) {
                Ok(place) => place,
                Err((reason, limit)) => {
                    log.note(None, reason, limit);
                    // Without a handshake there is no way to say why.
                    if !secure {
                        let _ = turn_away(stream);
                    }
                    continue;
                }
            };
            cores.assign(Client {
                stream,
                address: client.ip(),
                from_port: client.port(),
                port: ports[index],
                secure,
                place,
            });
        }
        drop(listeners);
        cores.stop().await
    }
}

/// Where to say why a request failed, if somebody wants to know.
#[derive(Clone)]
struct Log {
    failures: Option<Arc<Failures>>,
}

impl Log {
    fn new(failures: Option<Arc<Failures>>) -> Self {
        Self { failures }
    }

    /// What a trusted proxy could do better.
    fn arrived(&self, revision: &Revision, site: &Site, proxy: Proxy) {
        if !proxy.names_visitor {
            self.note(Some(&site.id()), Reason::NoVisitor, 0);
        }
        if proxy.is_exposed {
            let id = site.id();
            let failures = self.failures.as_ref();
            revision.tell_once(&id, || {
                failures.is_some_and(|failures| failures.keeps(&id, Reason::Exposed))
            });
        }
    }

    fn note(&self, site: Option<&str>, reason: Reason, number: u32) {
        if let Some(failures) = &self.failures {
            failures.note(site, reason, number);
        }
    }

    /// A request failed at the application of a site.
    fn failed(&self, owner: &Owner, reason: Reason) {
        self.note(Some(&owner.site), reason, owner.port.into());
    }

    /// PHP wrote this for the log of a site.
    fn wrote(&self, owner: &Owner, text: &[u8]) {
        if let Some(failures) = self.failures.as_ref().filter(|_| !text.is_empty()) {
            failures.quote(&owner.site, &String::from_utf8_lossy(text));
        }
    }
}

/// A connection that counts towards the cap.
struct Client {
    stream: net::TcpStream,
    address: IpAddr,
    from_port: u16,
    port: u16,
    secure: bool,
    place: Entrance,
}

/// The place of a connection in all counts.
struct Entrance {
    _all: Taken,
    own: Connected,
}

impl Entrance {
    /// Returns the reason and the limit if there is no room.
    fn new(revision: &Revision, load: &Load, address: IpAddr) -> Result<Self, (Reason, u32)> {
        let server = revision.server();
        let limit = server.max_connections_per_ip;
        let own = load
            .visitors
            .at(address)
            .connect(if revision.is_proxy(address) {
                // It has connections for many visitors.
                usize::MAX
            } else {
                amount(limit)
            });
        let own = own.ok_or((Reason::ManyConnections, limit))?;
        let limit = server.connections();
        let all = load.connections.take(amount(limit));
        Ok(Self {
            _all: all.ok_or((Reason::Full, limit))?,
            own,
        })
    }
}

/// The parts of a [`Peer`], for the lifetime of a connection.
#[derive(Clone)]
struct Origin {
    address: IpAddr,
    visitor: Arc<Visitor>,
    port: u16,
    ends: Ends,
    /// The certificate that Pitu showed to the client.
    certificate: Option<Arc<Certificate>>,
    /// The dropped requests, if a proxy has those of many visitors in this connection.
    drops: Option<Arc<Drops>>,
}

impl Origin {
    fn peer(&self) -> Peer<'_> {
        Peer {
            address: self.address,
            port: self.port,
            names: self.certificate.as_deref().map(Certificate::names),
        }
    }
}

/// What an engine knows about one request besides its bytes.
struct Facts<'a> {
    /// Whoever opened the connection.
    origin: &'a Origin,
    /// The connection can have other requests open at the same time.
    many: bool,
    /// The engine tells each answer how much of it can leave, so that it reads no more.
    tells_room: bool,
    /// For the socket to an application, if the connection can become a WebSocket.
    agreed: Option<&'a Agreed>,
    /// Keeps the connection in use for as long as the upload goes on.
    uploading: Option<Uploading>,
}

/// A request that passed every check of its connection and its headers.
struct Received<'a> {
    site: &'a Site,
    /// Only for a site with PHP. On the heap, or every request would keep room for it.
    caller: Option<Box<Caller>>,
    /// Counts the request if the visitor drops it.
    pending: Pending,
}

/// Set the limit for each connection that this listener accepts from now on.
#[cfg(target_os = "linux")]
fn keep_little_unsent(listener: &TcpListener) -> io::Result<()> {
    socket2::SockRef::from(listener).set_tcp_notsent_lowat(UNSENT)
}

/// Wait for a connection on any listener. `next` moves on with every
/// connection, so that a busy address cannot starve the others.
async fn accept(
    listeners: &[TcpListener],
    next: &mut usize,
) -> (usize, io::Result<(TcpStream, SocketAddr)>) {
    poll_fn(|cx| {
        for offset in 0..listeners.len() {
            let index = (*next + offset) % listeners.len();
            if let Poll::Ready(accepted) = listeners[index].poll_accept(cx) {
                *next = index + 1;
                return Poll::Ready((index, accepted));
            }
        }
        Poll::Pending
    })
    .await
}

/// Where plain requests are sent once their site has a certificate: to 443, which an
/// address does not have to name, or else to the first of the addresses in the file.
/// `open` has the ports on which Pitu really listens, which can come from an option.
fn redirect_port(file: &[SocketAddr], open: &[u16]) -> Option<u16> {
    if open.contains(&443) {
        return Some(443);
    }
    let mut listed = file.iter().map(SocketAddr::port);
    let first = listed.find(|port| open.contains(port));
    first.or(open.first().copied())
}

/// Answer a connection above the cap and close it, without ever waiting.
fn turn_away(mut stream: net::TcpStream) -> io::Result<()> {
    stream.write_all(FULL)?;
    stream.shutdown(Shutdown::Write)?;
    // Unread bytes would turn the close into a reset and destroy the answer.
    let _ = stream.read(&mut [0; 4096])?;
    Ok(())
}

fn amount(number: u32) -> usize {
    usize::try_from(number).unwrap_or(usize::MAX)
}

/// The application of a site. After a reload, the port can belong to another site, and
/// a connection from before still leads to the application of this one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Owner {
    /// 0 if PHP-FPM serves the site.
    port: u16,
    /// The `id` of the site.
    site: Box<str>,
}

impl Owner {
    fn new(site: &Site) -> Self {
        Self {
            port: site.port.unwrap_or_default(),
            site: site.id().into(),
        }
    }
}

/// Which connections to an application can serve a request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Route {
    owner: Owner,
    /// They read small parts, because the client can have many open requests.
    many: bool,
}

/// What the connections of one core share.
struct Gateway {
    view: View,
    load: Arc<Load>,
    /// The unused connections of every core. A core uses only its own, but can
    /// close any of them to stay below the cap.
    pools: Arc<[Pool<Route, Application>]>,
    /// For those that only their core can close.
    room: Arc<Room>,
    /// The threads that look for files.
    disk: Arc<Disk>,
    /// Where large bodies wait.
    uploads: Arc<Store>,
    /// The ports for HTTPS.
    https: Arc<[u16]>,
    /// How long bytes wait for a visitor who takes too few of them.
    patience: Longest,
    log: Log,
    /// For work that goes on without a visitor.
    later: Later,
    core: usize,
}

impl Gateway {
    /// Serve one client. An error here belongs to a client that is gone.
    fn connection(
        self: Arc<Self>,
        client: Client,
        stopping: watch::Receiver<bool>,
    ) -> impl Future<Output = ()> {
        // Before the future, or that would keep room for some of it twice.
        let Client {
            stream,
            address,
            from_port,
            port,
            secure,
            place,
        } = client;
        let server = stream.local_addr();
        let server = server.map_or(address, |server| server.ip());
        let stream = TcpStream::from_std(stream);
        let mut origin = Origin {
            address,
            visitor: Arc::clone(place.own.visitor()),
            port,
            ends: Ends {
                client: from_port,
                server,
            },
            certificate: None,
            drops: None,
        };
        async move {
            if let Ok(stream) = stream {
                let _ = stream.set_nodelay(true);
                if secure {
                    self.secured(stream, &mut origin, stopping).await;
                } else {
                    self.http1(stream, &origin, stopping).await;
                }
            }
            // It counts until now.
            drop(place);
        }
    }

    /// Serve HTTP/1.1, with or without TLS, with the engine that the configuration
    /// names now. The connection keeps it.
    async fn http1<S: ClientSocket>(
        self: Arc<Self>,
        stream: S,
        origin: &Origin,
        stopping: watch::Receiver<bool>,
    ) {
        let engine = self.view.current().server().visitor_engine;
        // Each on the heap, or every connection would keep room for the largest engine.
        match engine {
            VisitorEngine::Hyper => Box::pin(self.hyper(stream, origin, stopping)).await,
            VisitorEngine::PituHttp => Box::pin(self.visitor(stream, origin, stopping)).await,
        }
    }

    /// Watch a connection over HTTP/1.1.
    fn watch(&self) -> Arc<Watch> {
        let watch = Watch::new(self.view.current().server());
        watch.limit_patience(Some(self.patience.socket));
        Arc::new(watch)
    }

    async fn hyper<S: ClientSocket>(
        self: Arc<Self>,
        stream: S,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let watch = self.watch();
        let agreed = &Agreed::default();
        let service = service_fn(|request| {
            let gateway = Arc::clone(&self);
            let watch = Arc::clone(&watch);
            async move {
                let facts = Facts {
                    origin,
                    many: false,
                    tells_room: false,
                    agreed: Some(agreed),
                    uploading: None,
                };
                let request = Request::map(request, Arriving::Hyper);
                Ok::<_, Infallible>(gateway.answer(request, facts, watch).await)
            }
        });
        let mut stop = pin!(async {
            let _ = stopping.wait_for(|&stop| stop).await;
        });
        let mut stopped = false;
        let mut alarm = Alarm::default();
        let mut early = Early::new(stream, Vec::new());
        loop {
            // hyper has buffers from the start, so it has to wait for a client
            // that has something to say.
            let speaks = poll_fn(|cx| {
                if !stopped && stop.as_mut().poll(cx).is_ready() {
                    stopped = true;
                }
                if stopped || early.poll_arrival(cx).is_ready() {
                    return Poll::Ready(true);
                }
                match watch.deadline_with(|| self.view.live().head_time()) {
                    Some(deadline) => alarm.poll(cx, deadline).map(|()| false),
                    None => Poll::Pending,
                }
            });
            if !speaks.await {
                return;
            }
            let header_bytes = amount(self.view.current().server().header_kib) << 10;
            let socket = TokioIo::new(Watched::new(early, Arc::clone(&watch)));
            // hyper's own timer does not tell an unused connection from a slow
            // head, so the watch replaces it. hyper accepts at most 100 headers.
            let connection = http1::Builder::new()
                .header_read_timeout(None)
                .max_header_size(header_bytes)
                .max_buf_size(header_bytes)
                .serve_connection(socket, &service);
            // On the heap, so that a quiet connection does not keep room for it.
            let mut connection = Box::new(connection);
            if stopped {
                Pin::new(&mut *connection).graceful_shutdown();
            }
            let end = poll_fn(|cx| {
                if !stopped && stop.as_mut().poll(cx).is_ready() {
                    stopped = true;
                    Pin::new(&mut *connection).graceful_shutdown();
                }
                if let Poll::Ready(ended) = Pin::new(&mut *connection).poll(cx) {
                    return Poll::Ready(ended.map_or(End::Cut, |()| End::Served));
                }
                let Some(deadline) = watch.deadline_with(|| self.view.live().head_time()) else {
                    return Poll::Pending;
                };
                let rest = watch.rest().filter(|&rest| !stopped && rest < deadline);
                ready!(alarm.poll(cx, rest.unwrap_or(deadline)));
                Poll::Ready(rest.map_or(End::Cut, |_| End::Rests))
            });
            let end = end.await;
            let tunnel = agreed.lock().unwrap_or_else(PoisonError::into_inner).take();
            if end == End::Cut || (end == End::Served && tunnel.is_none()) {
                return;
            }
            let parts = connection.into_parts();
            let (socket, unread) = parts.io.into_inner().into_socket().into_parts();
            // A part of the next request can be there already, right after the
            // body of the last one.
            let next = [&parts.read_buf[..], &unread].concat();
            let has_begun = !next.is_empty();
            early = Early::new(socket, next);
            if let Some(tunnel) = tunnel {
                // On the heap, because few connections ever need that memory.
                return Box::pin(tunnel.run(early, watch)).await;
            }
            if has_begun {
                // The next request came with the last one, so its time runs already.
                watch.received(&[]);
            }
        }
    }

    /// Answer one request.
    ///
    /// It is taken apart before the future begins, which would keep it twice otherwise.
    fn answer(
        self: &Arc<Self>,
        request: Request<Arriving>,
        facts: Facts<'_>,
        watch: Arc<Watch>,
    ) -> impl Future<Output = Response<Reply>> {
        let Facts {
            origin,
            many,
            tells_room,
            agreed,
            uploading,
        } = facts;
        let (mut parts, body) = request.into_parts();
        // Before the headers are prepared, which takes away what says so.
        let for_websocket = is_websocket(&parts);
        let is_head = parts.method == Method::HEAD;
        async move {
            let revision = self.view.current();
            let server = revision.server();
            watch.asked(!body.is_end_stream(), server);
            let mut place = self
                .load
                .requests
                .take(amount(server.connections()))
                .map(Place::new);
            let mut transfer = None;
            let mut is_refusal = true;
            // Bounds an answer of Pitu itself that the client does not read.
            let mut stream_idle = seconds(server.idle_seconds);
            let mut lease = None;
            let mut pending = Pending::default();

            let own = server.application_client == ApplicationClient::PituHttp;
            // Without a body, because what follows belongs to the WebSocket.
            let agreed = agreed.filter(|_| own && body.is_end_stream() && for_websocket);
            let receiver = self.receiver(&revision, &mut parts, origin, &mut place);
            let mut response = match receiver {
                ControlFlow::Break(response) => response,
                ControlFlow::Continue(Received {
                    site,
                    caller,
                    pending: counted,
                }) => 'answered: {
                    pending = counted;
                    let more = for_websocket || !is_empty(&body);
                    let file = self.file(&revision, site, &parts, more, many).await;
                    if let Some(response) = file {
                        stream_idle = seconds(site.limits.stream_idle_seconds);
                        is_refusal = false;
                        break 'answered response;
                    }
                    let request = Request::from_parts(parts, body);
                    let shared = Arc::new(Transfer::new(place.take()));
                    transfer = Some(Arc::clone(&shared));
                    let request = upload(request, site, &watch, shared, uploading);
                    let forwarded = if let Some(caller) = caller {
                        let place = (&**revision, site);
                        // On the heap, for the same reason as the caller.
                        Box::pin(self.php(request, caller, place, many, &watch)).await
                    } else if own {
                        let settings = settings(many, tells_room);
                        self.exchange(request, site, many, settings, agreed, &watch)
                            .await
                    } else {
                        // On the heap, or every request would keep room for this client.
                        let forwarded = Box::pin(self.forward(request, site, many, &watch)).await;
                        forwarded.map(|(response, used)| {
                            lease = Some(Box::new(used));
                            response.map(Answer::Incoming)
                        })
                    };
                    match forwarded {
                        Ok(response) => {
                            stream_idle = seconds(site.limits.stream_idle_seconds);
                            is_refusal = false;
                            response
                        }
                        Err(failure) => {
                            // Whoever drops an upload can end it here first.
                            let pending = mem::take(&mut pending);
                            if !matches!(failure, Failure::Client(Cut::Unreadable)) {
                                pending.let_go();
                            }
                            self.failed(site, failure)
                        }
                    }
                }
            };
            fit(&mut response, is_head, many);
            watch.answering(stream_idle);
            // An answer of Pitu itself has its place in the same way.
            let own = place.map(|place| Arc::new(Transfer::new(Some(place))));
            dated(response.map(|body| Reply {
                body,
                reading: Reading::Open,
                under_way: false,
                error: None,
                lease,
                watch,
                is_refusal,
                transfer: transfer.or(own),
                pending,
            }))
        }
    }

    /// Say why a request failed, in the log and to the visitor.
    fn failed(&self, site: &Site, failure: Failure) -> Response<Answer> {
        match failure {
            Failure::Application(reason) => self.log.failed(&Owner::new(site), reason),
            Failure::AllBusy(processes) => {
                self.log.note(Some(&site.id()), Reason::AllBusy, processes);
            }
            Failure::Client(_) | Failure::Refused(_) => {}
        }
        failure.response()
    }

    /// Where to count dropped requests, if a proxy opened the connection.
    fn drops(&self, origin: &Origin) -> Option<Arc<Drops>> {
        let is_shared = self.view.current().is_proxy(origin.address);
        is_shared.then(|| Arc::new(Drops::new(Instant::now())))
    }

    /// Find the site whose application gets a request, or answer it here. A request above the
    /// limits loses its place.
    fn receiver<'a>(
        &self,
        revision: &'a Revision,
        parts: &mut Parts,
        origin: &Origin,
        place: &mut Option<Place>,
    ) -> ControlFlow<Response<Answer>, Received<'a>> {
        let server = revision.server();
        let Some(taken) = place else {
            self.log.note(None, Reason::Full, server.connections());
            return ControlFlow::Break(refuse(StatusCode::SERVICE_UNAVAILABLE));
        };
        let version = parts.version;
        let certificates = revision.certificates();
        let https = Https {
            port: redirect_port(&server.https, &self.https),
            covers: &|host| certificates.find(host).is_some(),
            challenges: self.view.live().challenges(),
        };
        let (client, action) = proxy::decide(revision, https, parts, &origin.peer());
        let limit = server.max_requests_per_ip;
        if !taken.count(&self.load, &origin.visitor, client.address, limit) {
            self.log.note(None, Reason::ManyRequests, limit);
            // Or whoever does not read these answers would fill all places.
            *place = None;
            return ControlFlow::Break(later(Duration::ZERO));
        }
        let site = match &action {
            Ok(Action::Proxy(site) | Action::Redirect(site, _)) => Some(site),
            _ => None,
        };
        if let (Some(site), Some(proxy)) = (site, client.proxy) {
            self.log.arrived(revision, site, proxy);
        }
        ControlFlow::Break(match action {
            Ok(Action::Proxy(site)) => {
                let drops = origin.drops.as_ref();
                let pending = drops.map(|drops| drops.begin(client.address, Instant::now()));
                match pending.transpose() {
                    Ok(pending) => {
                        let ends = origin.ends;
                        let caller = site.php.as_ref().map(|_| Caller {
                            version,
                            client,
                            ends,
                        });
                        return ControlFlow::Continue(Received {
                            site,
                            caller: caller.map(Box::new),
                            pending: pending.unwrap_or_default(),
                        });
                    }
                    Err((wait, reason)) => {
                        self.log.note(Some(&site.id()), reason, 0);
                        *place = None;
                        later(wait)
                    }
                }
            }
            Ok(Action::Redirect(_, location)) => {
                let mut response = status(StatusCode::PERMANENT_REDIRECT);
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            Ok(Action::Challenge(answer)) => {
                let answer = Bytes::copy_from_slice(answer.as_bytes());
                status(StatusCode::OK).map(|_| Answer::Text(Full::from(answer)))
            }
            Err(refusal) => refuse(refusal.status()),
        })
    }

    /// Send a request to the application of a site with hyper, and wait for the
    /// head of its response.
    async fn forward(
        self: &Arc<Self>,
        mut request: Request<Upload<Arriving>>,
        site: &Site,
        many: bool,
        watch: &Watch,
    ) -> Result<(Response<Incoming>, Lease), Failure> {
        let route = Route {
            owner: Owner::new(site),
            many,
        };
        let is_head = request.method() == Method::HEAD;
        let transfer = Arc::clone(&request.body().transfer);
        name_chunks(&mut request);
        loop {
            let (mut connection, reused) = match self.reuse(site, &route).await {
                Some(connection) => (connection, true),
                None => (self.connect(site, many).await?, false),
            };
            connection.current.set(&transfer);
            transfer.moved();
            let sent = connection.sender.try_send_request(request);
            let answer = tokio::select! {
                answer = sent => answer,
                failure = transfer.overdue(&site.limits, watch) => return Err(failure),
            };
            match answer {
                Ok(response) if response.status() == StatusCode::SWITCHING_PROTOCOLS => {
                    // The Upgrade header was removed, so nobody asked for this.
                    return Err(Failure::Application(Reason::InvalidAnswer));
                }
                Ok(mut response) => {
                    // hyper lets a list of equal lengths pass, and after HEAD anything.
                    if one_length(response.headers_mut()).is_err() {
                        return Err(Failure::Application(Reason::InvalidAnswer));
                    }
                    let ends = !has_late_body(is_head, &response);
                    strip_hop_by_hop(response.headers_mut());
                    if many {
                        own(response.headers_mut());
                    }
                    *response.version_mut() = Version::HTTP_11;
                    let lease = Lease {
                        connection,
                        route,
                        ends,
                        transfer,
                        gateway: Arc::clone(self),
                        rest: rest(&site.limits),
                    };
                    return Ok((response, lease));
                }
                Err(mut error) => match error.take_message() {
                    // The application closed an unused connection. hyper gives
                    // the request back only if it did not write any of it.
                    Some(unsent) if reused => request = unsent,
                    _ => return Err(transfer.broken(of_hyper(error.error()))),
                },
            }
        }
    }

    /// A connection that an earlier request left behind, if it still works.
    async fn reuse(&self, site: &Site, route: &Route) -> Option<Application> {
        while let Some(mut connection) = self.pools[self.core].take(route) {
            if connection.sender.is_ready() {
                return Some(connection);
            }
            // It becomes ready as soon as hyper has cleaned up.
            let ready = timeout(
                seconds(site.limits.connect_seconds),
                connection.sender.ready(),
            );
            if let Ok(Ok(())) = ready.await {
                return Some(connection);
            }
        }
        None
    }

    /// Open a connection to the application, and wait for a while if nothing
    /// listens on its port or the server has no free port left for this end. The
    /// request was not sent yet, so waiting is safe for every method.
    async fn open(&self, site: &Site) -> Result<(TcpStream, Taken), Failure> {
        let why = |error: &io::Error| (Reason::of_dial(error), limits::passes(error.kind()));
        // Another site can have the port since a reload.
        let gone = || self.is_given_away(site).then_some(Reason::PortMoved);
        let mut wait = Wait::default();
        self.reach(site, &mut wait, || dial(site), why, gone).await
    }

    /// Connect with `dial`, again and again for as long as `why` says that its error passes.
    /// `gone` says after each try why nothing may reach the site this way any more.
    async fn reach<T, D: Future<Output = io::Result<T>>>(
        &self,
        site: &Site,
        wait: &mut Wait,
        dial: impl Fn() -> D,
        why: impl Fn(&io::Error) -> (Reason, bool),
        gone: impl Fn() -> Option<Reason>,
    ) -> Result<(T, Taken), Failure> {
        let lacks_files = AtomicBool::new(false);
        let failed = |reason| Failure::Application(reason);
        loop {
            // It counts before it is open, or many at once would not see each other.
            let place = self.load.upstreams.take(usize::MAX);
            let place = place.ok_or(failed(Reason::Unreachable))?;
            // Unused connections must not push the open files over the limit.
            let is_full = self.is_full();
            let time = seconds(site.limits.connect_seconds);
            // Another attempt may not go on for longer than the request may wait.
            let time = wait.left(site).map_or(time, |left| left.min(time));
            // On the heap, so that other requests do not keep room for it.
            let make_room = || Box::pin(self.make_room());
            let open = || async {
                lacks_files.store(false, Ordering::Relaxed);
                let dialed = dial().await;
                let lacks = dialed.as_ref().is_err_and(limits::lacks_files);
                lacks_files.store(lacks, Ordering::Relaxed);
                dialed
            };
            let dialed = room::with_room(time, is_full, open, make_room).await;
            // Only now, or this could change between the look and the dial.
            if let Some(reason) = gone() {
                return Err(failed(reason));
            }
            let reason = match dialed {
                Ok(Ok(stream)) => {
                    wait.place = None;
                    return Ok((stream, place));
                }
                Ok(Err(error)) => match why(&error) {
                    (reason, true) => reason,
                    (reason, false) => return Err(failed(reason)),
                },
                // The time passed with one try after the other.
                Err(_) if lacks_files.load(Ordering::Relaxed) => {
                    return Err(failed(Reason::NoFile));
                }
                Err(_) => return Err(failed(Reason::NotAccepted)),
            };
            drop(place);
            if !wait.pause(site, &self.load.waiting).await {
                return Err(failed(reason));
            }
        }
    }

    /// Whether a reload gave the port of this site to another one in the meantime. A port
    /// that nobody else has is fine, because its application can still finish requests.
    fn is_given_away(&self, site: &Site) -> bool {
        let revision = self.view.current();
        let sites = revision.config().sites.iter();
        let mut owners = sites.filter(|other| other.port == site.port).peekable();
        owners.peek().is_some() && {
            let id = site.id();
            owners.all(|other| !other.has_id(&id))
        }
    }

    /// Close an unused connection, so that there is room for another one. Returns whether
    /// there was one.
    async fn make_room(&self) -> bool {
        // During the wait for the other cores, a request of this one can end.
        self.close_one().await || self.room.ask(self.core).await || self.close_one().await
    }

    /// Close an unused connection that this core can reach. Whoever takes a connection for a
    /// request takes it out of its pool first, so one in use is never closed.
    async fn close_one(&self) -> bool {
        if exchange::close_unused() {
            return true;
        }
        if let Some(unused) = Pool::evict(&self.pools) {
            unused.close().await;
            return true;
        }
        false
    }

    /// Open a connection for hyper.
    async fn connect(&self, site: &Site, many: bool) -> Result<Application, Failure> {
        let (stream, place) = self.open(site).await?;
        // A reload can have lowered the limit in the meantime.
        if self.is_full() {
            drop(Pool::evict(&self.pools));
        }
        let mut builder = client::Builder::new();
        if many {
            builder.max_buf_size(ANSWER_BUFFER);
        }
        let current = Current::default();
        let socket = Reported::new(stream, current.clone());
        let (sender, connection) = builder
            .handshake(TokioIo::new(socket))
            .await
            .map_err(|error| Failure::Application(of_hyper(&error)))?;
        let task = tokio::spawn(async move {
            let _ = connection.await;
            drop(place);
        });
        Ok(Application {
            sender,
            current,
            task: Some(task),
        })
    }
}

/// How our own client reads an answer for a visitor.
fn settings(many: bool, tells_room: bool) -> pitu_http::Settings {
    let mut settings = pitu_http::Settings {
        // hyper remembers header values for as long as a connection over HTTP/2 is open, and
        // each would keep a whole buffer.
        separate_values: many && !tells_room,
        ..Default::default()
    };
    if tells_room {
        settings.part_bytes = FIRST_PART;
    }
    settings
}

fn seconds(number: u32) -> Duration {
    Duration::from_secs(number.into())
}

/// How long an application that has answered may take nothing of the rest of a request.
fn rest(limits: &Limits) -> Duration {
    seconds(limits.response_seconds.min(limits.stream_idle_seconds))
}

/// How a connection of a client came to its end with the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// It is quiet, and does not need the engine for now.
    Rests,
    /// The last response went out.
    Served,
    /// The client left or was too slow.
    Cut,
}

/// Add the date, unless the application did. See RFC 9110, section 6.6.1.
fn dated(mut response: Response<Reply>) -> Response<Reply> {
    let date = response.headers_mut().entry(header::DATE);
    date.or_insert_with(dates::now);
    response
}

/// Prepare a request for the application of a site.
fn upload(
    mut request: Request<Arriving>,
    site: &Site,
    watch: &Arc<Watch>,
    transfer: Arc<Transfer>,
    uploading: Option<Uploading>,
) -> Request<Upload<Arriving>> {
    // The target of most requests is a path already.
    if request.uri().authority().is_some() || request.uri().scheme().is_some() {
        let path = request.uri().path_and_query().cloned();
        *request.uri_mut() = path.map_or_else(|| Uri::from_static("/"), Uri::from);
    }
    *request.version_mut() = Version::HTTP_11;
    // Some applications answer 411 without it. See RFC 9110, section 8.6.
    if matches!(
        *request.method(),
        Method::POST | Method::PUT | Method::PATCH
    ) && request.body().is_end_stream()
        && !request.headers().contains_key(header::CONTENT_LENGTH)
    {
        let nothing = HeaderValue::from_static("0");
        request
            .headers_mut()
            .insert(header::CONTENT_LENGTH, nothing);
    }
    let is_open = !request.body().is_end_stream();
    let open = is_open.then(|| watch.upload_began());
    if let Some(waiting) = watch.waiting() {
        waiting.passed_on_by(&transfer);
    }
    request.map(|body| Upload {
        body,
        left: site.limits.body_bytes(),
        pace: Pace::default(),
        alarm: Alarm::default(),
        transfer,
        watch: Arc::clone(watch),
        open,
        _uploading: uploading,
    })
}

/// Whether nothing can follow. Over HTTP/2, the end of a body can come later than its length,
/// and only one of the two engines looks at that by itself.
fn is_empty(body: &impl Body) -> bool {
    body.is_end_stream() || body.size_hint().exact() == Some(0)
}

/// Connect to the application once.
async fn dial(site: &Site) -> io::Result<TcpStream> {
    let address = upstream(site).ok_or(ErrorKind::AddrNotAvailable)?;
    let stream = TcpStream::connect(address).await?;
    // When nothing listens, the system can pick the same port for this end and
    // connect the socket to itself. That would also block the application.
    if stream.local_addr()? == stream.peer_addr()? {
        return Err(ErrorKind::ConnectionRefused.into());
    }
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// Why a request got no response from the application.
#[derive(Debug, Clone, Copy)]
enum Failure {
    /// The visitor did nothing wrong.
    Application(Reason),
    /// The queue for this many processes of PHP had no turn. It is not always the number of the
    /// site, as with two names for one socket or after a reload.
    AllBusy(u32),
    /// The body from the client was cut off.
    Client(Cut),
    /// PHP cannot take the request as it is.
    Refused(StatusCode),
}

impl Failure {
    fn response(self) -> Response<Answer> {
        match self {
            Self::Application(reason) => status(reason.status().unwrap_or(StatusCode::BAD_GATEWAY)),
            Self::AllBusy(_) => {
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
fn of_hyper(error: &hyper::Error) -> Reason {
    if error.is_parse() {
        Reason::InvalidAnswer
    } else if error.is_user() {
        Reason::NotSent
    } else {
        Reason::Closed
    }
}

/// How long a request waits for its application already. All its attempts share one time,
/// also when a connection opened in between.
#[derive(Debug, Default)]
struct Wait {
    since: Option<Instant>,
    place: Option<load::Place>,
}

impl Wait {
    /// Pause before the next attempt. Returns whether there may be one: not when the time is
    /// over, or when too many requests of the site wait.
    async fn pause(&mut self, site: &Site, waiting: &load::Waiting) -> bool {
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        if self.place.is_none() {
            self.place = waiting.enter(&site.id(), MAX_WAITING);
        }
        let Some(place) = &self.place else {
            return false;
        };
        let limit = seconds(site.limits.restart_wait_seconds);
        let Some(pause) = limits::retry_pause(now - since, limit, place.number()) else {
            return false;
        };
        sleep(pause).await;
        self.left(site).is_some_and(|left| !left.is_zero())
    }

    /// This much of the time was for something else.
    fn put_off(&mut self, time: Duration) {
        if let Some(since) = &mut self.since {
            *since += time;
        }
    }

    /// What is left of the time, once it has begun.
    fn left(&self, site: &Site) -> Option<Duration> {
        let limit = seconds(site.limits.restart_wait_seconds);
        self.since
            .map(|since| limit.saturating_sub(since.elapsed()))
    }
}

/// Why Pitu stopped to forward a request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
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
    done: Notify,
    cut: OnceLock<Cut>,
    /// Its place among the open requests. The upload and the answer share this
    /// transfer, so the place is free when both are over.
    place: Option<Place>,
}

/// The place of a request in all counts.
#[derive(Debug)]
struct Place {
    _all: Taken,
    /// `None` until Pitu knows who the visitor is.
    visitor: Option<Asked>,
}

impl Place {
    fn new(all: Taken) -> Self {
        Self {
            _all: all,
            visitor: None,
        }
    }

    /// Count the request for its visitor too. `peer` opened the connection, and is somebody
    /// else only behind a proxy. Returns whether there was room.
    fn count(&mut self, load: &Load, peer: &Arc<Visitor>, address: IpAddr, limit: u32) -> bool {
        let limit = amount(limit);
        self.visitor = if peer.is_at(address) {
            peer.ask(limit)
        } else {
            load.visitors.at(address).ask(limit)
        };
        self.visitor.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    since: Instant,
    stage: Stage,
    /// Since when Pitu waits for the client.
    waiting: Option<Moment>,
    /// hyper goes on to collect parts while the application takes nothing.
    collects: bool,
}

/// How long this side may take, and whose fault it is after that. An open body has
/// a limit on the time without a byte, and the answer has one after the last byte.
fn overdue(stage: Stage, limits: &Limits) -> (Duration, Failure) {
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
    fn new(place: Option<Place>) -> Self {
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

    /// Who sent the request.
    fn visitor(&self) -> Option<Arc<Visitor>> {
        let asked = self.place.as_ref()?.visitor.as_ref()?;
        Some(Arc::clone(asked.visitor()))
    }

    /// The same way without the place, for work that goes on when the visitor has everything.
    fn without_place(&self) -> Self {
        Self {
            progress: Mutex::new(*self.progress()),
            ..Self::new(None)
        }
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A part of the request is on its way. If the application takes nothing, that is no
    /// progress, or else a client could put off the end with one byte after the other.
    fn moved(&self) {
        let mut progress = self.progress();
        if !progress.collects {
            progress.since = Instant::now();
        }
        progress.stage = Stage::Sending;
        progress.waiting = None;
    }

    /// The application would take more, and the client has not sent it. Returns since
    /// when.
    fn starved(&self, now: impl FnOnce() -> Moment) -> Moment {
        let mut progress = self.progress();
        progress.stage = Stage::Receiving;
        *progress.waiting.get_or_insert_with(now)
    }

    /// The application does not take what is there, so nobody waits for the client.
    fn held(&self) {
        let mut progress = self.progress();
        // hyper can still hold the end of a request that is complete.
        if progress.stage != Stage::Sent {
            progress.stage = Stage::Sending;
            progress.waiting = None;
        }
    }

    /// The application did not take what was there, and now it took some of it.
    fn took(&self) {
        let mut progress = self.progress();
        progress.since = Instant::now();
        progress.collects = false;
        drop(progress);
        self.done.notify_one();
    }

    /// The request is complete, or was cut off.
    fn finish(&self) {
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

    fn cut(&self) -> Option<Cut> {
        self.cut.get().copied()
    }

    /// When the application has to take some more of a request that it answered at
    /// `answered`, if it is its turn. A slow client has a limit of its own, see [`Pace`].
    fn rest_ends(&self, answered: Instant, rest: Duration) -> Option<Instant> {
        let Progress { since, stage, .. } = *self.progress();
        (stage != Stage::Receiving).then(|| since.max(answered) + rest)
    }

    /// Wait until an application that has answered took nothing for `rest`.
    async fn stalled(&self, rest: Duration) {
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
    fn broken(&self, reason: Reason) -> Failure {
        self.cut()
            .map_or(Failure::Application(reason), Failure::Client)
    }

    /// Whether the client could have made the request go on until `now`: the application
    /// would take more of it, and the client was allowed to send that.
    pub(crate) fn waits_for_client(&self, now: Moment) -> bool {
        let Progress {
            waiting, collects, ..
        } = *self.progress();
        !collects && waiting.is_some_and(|since| !now.was_held_since(since))
    }

    /// Whose fault a `failure` is when no byte moved for too long. It is not the fault of
    /// a client that was not allowed to send.
    fn blame(&self, failure: Failure, watch: &Watch) -> Failure {
        let waiting = self.progress().waiting;
        if waiting.is_some_and(|since| watch.upload_time().was_held_since(since)) {
            return Failure::Application(Reason::NotRead);
        }
        failure
    }

    /// Wait until one side takes too long.
    async fn overdue(&self, limits: &Limits, watch: &Watch) -> Failure {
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

/// A request body that is measured on its way to the application.
struct Upload<B> {
    body: B,
    /// Bytes that may still follow.
    left: u64,
    pace: Pace,
    alarm: Alarm,
    transfer: Arc<Transfer>,
    watch: Arc<Watch>,
    /// The number of the request, until the end of the body arrives.
    open: Option<u32>,
    _uploading: Option<Uploading>,
}

impl<B> Upload<B> {
    /// The whole body arrived.
    fn end(&mut self) {
        if let Some(request) = self.open.take() {
            self.watch.upload_ended(request, true);
        }
    }

    fn cut(&self, reason: Cut) -> BoxError {
        let _ = self.transfer.cut.set(reason);
        format!("the request body was cut off: {reason:?}").into()
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Upload<B> {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        let Poll::Ready(frame) = poll_data(&mut this.body, cx) else {
            let since = this.transfer.starved(|| this.watch.upload_time());
            let end = since.upload + this.pace.credit();
            loop {
                ready!(this.alarm.poll(cx, this.watch.upload_ends(end)));
                // Nobody was slow while the clock stood still.
                if this.watch.upload_ends(end) <= Instant::now() {
                    return Poll::Ready(Some(Err(this.cut(Cut::TooSlow))));
                }
            }
        };
        if frame.is_none() {
            // The application has to take the last chunk too.
            this.transfer.moved();
        }
        let frame = match frame {
            Some(Ok(frame)) => frame,
            Some(Err(_)) => return Poll::Ready(Some(Err(this.cut(Cut::Unreadable)))),
            None => {
                // The end of a chunked body comes after its last part.
                this.end();
                return Poll::Ready(None);
            }
        };
        let bytes = frame.data_ref().map_or(0, Bytes::len);
        let waited = this.transfer.progress().waiting.take();
        let waited = waited.map(|since| this.watch.upload_time().upload - since.upload);
        this.pace.arrived(waited.unwrap_or_default(), bytes);
        let size = u64::try_from(bytes).unwrap_or(u64::MAX);
        let Some(left) = this.left.checked_sub(size) else {
            return Poll::Ready(Some(Err(this.cut(Cut::TooLarge))));
        };
        this.left = left;
        this.transfer.moved();
        this.watch.body_received();
        if this.body.is_end_stream() {
            this.end();
        }
        Poll::Ready(Some(Ok(frame)))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl<B> Drop for Upload<B> {
    fn drop(&mut self) {
        if let Some(request) = self.open {
            self.watch.upload_ended(request, false);
        }
        self.transfer.finish();
    }
}

/// An open connection to an application through hyper. It ends when this is dropped.
///
/// The engine alone does not see to that. While an application does not read, the
/// engine waits for the socket and never notices that nobody wants the answer.
struct Application {
    sender: client::SendRequest<Upload<Arriving>>,
    /// Tells the socket whose time it is.
    current: Current,
    task: Option<JoinHandle<()>>,
}

/// Wait until all of a request has left hyper, or the connection is closed.
async fn all_left<B>(sender: &mut client::SendRequest<B>, current: &Current, transfer: &Transfer) {
    while sender.ready().await.is_ok() && current.is_held() {
        transfer.done.notified().await;
    }
}

impl Application {
    /// Close it, and wait until the system has its file back. Its task can belong to
    /// another core.
    async fn close(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = timeout(room::LONGEST_WAIT, task).await;
        }
    }

    /// Let the application read the rest of a request that it answered already,
    /// for as long as it takes some of it every `rest`.
    fn finish(mut self, transfer: Arc<Transfer>, rest: Duration) {
        let Some(task) = self.task.take() else {
            return;
        };
        tokio::spawn(async move {
            tokio::select! {
                () = all_left(&mut self.sender, &self.current, &transfer) => {}
                () = transfer.stalled(rest) => {}
            }
            task.abort();
        });
    }
}

impl Drop for Application {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// A connection through hyper that is in use.
struct Lease {
    connection: Application,
    route: Route,
    /// Nothing can follow the answer.
    ends: bool,
    transfer: Arc<Transfer>,
    gateway: Arc<Gateway>,
    /// See [`rest`].
    rest: Duration,
}

/// Say that a body of unknown length comes in chunks. hyper sends a GET or HEAD without
/// its body otherwise.
fn name_chunks<B: Body>(request: &mut Request<B>) {
    let body = request.body();
    let is_known = body.is_end_stream() || body.size_hint().exact().is_some();
    if !is_known && !request.headers().contains_key(header::CONTENT_LENGTH) {
        let chunked = HeaderValue::from_static("chunked");
        request
            .headers_mut()
            .insert(header::TRANSFER_ENCODING, chunked);
    }
}

/// Whether a body can follow an answer that has none. See [`ends_with_head`].
fn has_late_body<B>(is_head: bool, response: &Response<B>) -> bool {
    let bodiless = [StatusCode::NO_CONTENT, StatusCode::NOT_MODIFIED];
    let bodiless = is_head || bodiless.contains(&response.status());
    bodiless && !ends_with_head(is_head, response.headers())
}

/// Whether all of a request left hyper, so that its connection can take another one.
fn is_sent(transfer: &Transfer, current: &Current) -> bool {
    transfer.progress().stage == Stage::Sent && !current.is_held()
}

impl Lease {
    /// Keep the connection for another request.
    fn give_back(self) {
        if self.transfer.cut().is_some() {
            return;
        }
        if is_sent(&self.transfer, &self.connection.current) {
            if !self.ends {
                return;
            }
            let now = Instant::now();
            let pool = &self.gateway.pools[self.gateway.core];
            pool.put(self.route, now, self.connection);
        } else {
            // An application can answer before it took the whole request.
            self.connection.finish(self.transfer, self.rest);
        }
    }
}

/// Where a response body comes from.
enum Answer {
    /// From Pitu itself.
    Text(Full<Bytes>),
    /// From an application, through hyper.
    Incoming(Incoming),
    /// From an application, through [`pitu_http`].
    Own(Own),
    /// The same, while the request is still on its way.
    Early(EarlyAnswer),
    /// A file that is too large for one part. On the heap, or every answer would have room
    /// for it.
    File(Box<Sending>),
    /// From PHP.
    Php(Box<FromPhp>),
    /// The same, when all of it came with the head.
    Whole(Whole),
}

impl Body for Answer {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match self.get_mut() {
            Self::Text(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Incoming(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Own(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Early(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::File(body) => Pin::new(body).poll_frame(cx),
            Self::Php(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Whole(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Text(body) => body.is_end_stream(),
            Self::Incoming(body) => body.is_end_stream(),
            Self::Own(body) => body.is_end_stream(),
            Self::Early(body) => body.is_end_stream(),
            Self::File(body) => body.is_end_stream(),
            Self::Php(body) => body.is_end_stream(),
            Self::Whole(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Text(body) => body.size_hint(),
            Self::Incoming(body) => body.size_hint(),
            Self::Own(body) => body.size_hint(),
            Self::Early(body) => body.size_hint(),
            Self::File(body) => body.size_hint(),
            Self::Php(body) => body.size_hint(),
            Self::Whole(body) => body.size_hint(),
        }
    }
}

/// How far an engine is with a response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// There can be more.
    Open,
    /// The application sent all of it.
    Complete,
    /// Nobody asks for more, and the application and the watch know it.
    Over,
}

/// Whether Pitu asked an HTTP/2 connection to end.
#[derive(Debug, Default)]
struct Farewell {
    is_said: bool,
    /// The version of the configuration at the last look.
    seen: u32,
}

impl Farewell {
    /// Whether to ask it now, once. That is when Pitu `stops`, or when a reload changed
    /// whether a proxy opened the connection. Its counts and its engine were made for the one
    /// or the other, and those of the next connection are right.
    ///
    /// Without a reload since the last look, this reads one number. No reload wakes a
    /// connection for it.
    fn is_due(&mut self, gateway: &Gateway, origin: &Origin, stops: impl FnOnce() -> bool) -> bool {
        if self.is_said {
            return false;
        }
        let version = gateway.view.version();
        let is_new = mem::replace(&mut self.seen, version) != version;
        let is_outdated =
            || gateway.view.current().is_proxy(origin.address) != origin.drops.is_some();
        self.is_said = stops() || (is_new && is_outdated());
        self.is_said
    }
}

/// A response body on its way to the client. It holds everything that the
/// request uses, and dropping it gives all of that back.
struct Reply {
    body: Answer,
    reading: Reading,
    /// A part is with the engine. It asks for the next one when that is gone.
    under_way: bool,
    /// Why the body ends too early. The engine hears it one turn later, because it
    /// throws away what it did not write until then.
    error: Option<BoxError>,
    /// Of the client that hyper is. On the heap, or every answer would have room for it.
    lease: Option<Box<Lease>>,
    watch: Arc<Watch>,
    /// Pitu answers the request itself, and no application.
    is_refusal: bool,
    /// Has the place of the request, unless there was none.
    transfer: Option<Arc<Transfer>>,
    /// Counts the request if it ends before the answer does.
    pending: Pending,
}

impl Body for Reply {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if this.under_way {
            this.under_way = false;
            this.watch.body_sent();
        }
        if let Some(error) = this.error.take() {
            return Poll::Ready(Some(Err(error)));
        }
        let frame = ready!(poll_data(&mut this.body, cx));
        if let Some(Err(error)) = frame {
            this.note_cut_off();
            this.error = Some(error);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        this.under_way = frame.is_some();
        this.reading = if this.under_way {
            Reading::Open
        } else {
            Reading::Complete
        };
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.end();
    }
}

impl Reply {
    fn is_refusal(&self) -> bool {
        self.is_refusal
    }

    /// Nobody asks for more. Everything goes back but the place of the request, which is free
    /// when this is dropped.
    fn end(&mut self) {
        if self.reading == Reading::Over {
            return;
        }
        let complete = self.reading == Reading::Complete || self.body.is_end_stream();
        self.watch.answered(complete);
        if complete {
            mem::take(&mut self.pending).answered();
            self.give_back();
        } else {
            if self.watch.waiting().is_some_and(Waiting::is_quiet) {
                mem::take(&mut self.pending).let_go();
            }
            // A connection with half a response on it is of no use.
            self.body = Answer::Text(Full::default());
            self.lease = None;
        }
        self.reading = Reading::Over;
    }

    /// An engine read all of it, and the visitor may still wait for the rest. Or it ends the
    /// request because the application or the disk was quiet. With hyper, the watch knows
    /// that.
    fn read(self: Pin<&mut Self>, why: Why) {
        let this = self.get_mut();
        match why {
            Why::Read => this.end(),
            Why::Quiet => mem::take(&mut this.pending).let_go(),
        }
    }

    /// The answer ends too early. If Pitu cut off the request, that is why.
    fn note_cut_off(&mut self) {
        let is_cut = |transfer: &Arc<Transfer>| transfer.cut().is_some();
        if self.transfer.as_ref().is_some_and(is_cut) {
            return;
        }
        mem::take(&mut self.pending).let_go();
        let from = match &self.body {
            Answer::Own(body) => Some(body.origin()),
            Answer::Early(body) => Some(body.origin()),
            Answer::Php(body) => return body.note_cut_off(),
            Answer::File(body) => return body.note_cut_off(),
            Answer::Text(_) | Answer::Incoming(_) | Answer::Whole(_) => {
                let lease = self.lease.as_ref();
                lease.map(|lease| (&*lease.gateway, &lease.route.owner))
            }
        };
        if let Some((gateway, owner)) = from {
            gateway.log.failed(owner, Reason::CutOff);
        }
    }

    /// The application sent all of the answer, so its connection can serve another
    /// request.
    fn give_back(&mut self) {
        self.reading = Reading::Complete;
        if let Some(lease) = self.lease.take() {
            lease.give_back();
        }
        let body = mem::replace(&mut self.body, Answer::Text(Full::default()));
        if let Answer::Own(body) = body {
            body.give_back();
        }
    }

    /// The engine can send this many bytes now, so there is no use in more.
    fn tell_room(self: Pin<&mut Self>, bytes: usize) {
        match &mut self.get_mut().body {
            Answer::Own(body) => body.limit_parts(bytes),
            Answer::File(body) => body.limit_parts(bytes),
            Answer::Php(body) => body.limit_parts(bytes),
            Answer::Whole(body) => body.limit_parts(bytes),
            Answer::Text(_) | Answer::Incoming(_) | Answer::Early(_) => {}
        }
    }
}

/// The next part of a body, or its end.
type Part<B> = Option<Result<Frame<<B as Body>::Data>, <B as Body>::Error>>;

/// The next part of a body, without its trailers.
///
/// Fields after the body arrive when the decisions are made already, so nothing
/// in them may count. HTTP/1.1 and HTTP/2 lose them alike.
fn poll_data<B: Body + Unpin>(body: &mut B, cx: &mut Context<'_>) -> Poll<Part<B>> {
    loop {
        let frame = ready!(Pin::new(&mut *body).poll_frame(cx));
        if !matches!(&frame, Some(Ok(frame)) if frame.is_trailers()) {
            return Poll::Ready(frame);
        }
    }
}

/// Give every value memory of its own.
///
/// hyper hands them out as parts of its read buffer. HTTP/2 keeps recent values
/// for as long as the connection is open, and each one would keep a whole buffer.
fn own(headers: &mut HeaderMap) {
    for value in headers.values_mut() {
        if let Ok(copy) = HeaderValue::from_bytes(value.as_bytes()) {
            *value = copy;
        }
    }
}

/// Refuse a request of a visitor who has to wait so long.
fn later(wait: Duration) -> Response<Answer> {
    let mut response = refuse(StatusCode::TOO_MANY_REQUESTS);
    let seconds = HeaderValue::from(wait.as_secs() + 1);
    response.headers_mut().insert(header::RETRY_AFTER, seconds);
    response
}

/// Refuse a request and close its connection. What follows on the connection
/// may be the rest of the refused request.
fn refuse(code: StatusCode) -> Response<Answer> {
    let mut response = status(code);
    let close = HeaderValue::from_static("close");
    response.headers_mut().insert(header::CONNECTION, close);
    response
}

fn status(code: StatusCode) -> Response<Answer> {
    let mut response = Response::new(Answer::Text(Full::from(format!("{code}\n"))));
    *response.status_mut() = code;
    let plain = HeaderValue::from_static("text/plain; charset=utf-8");
    response.headers_mut().insert(header::CONTENT_TYPE, plain);
    response
}

/// Make an answer fit its request: `HEAD` or not, and alone on its connection or one of `many`.
fn fit(response: &mut Response<Answer>, is_head: bool, many: bool) {
    if many {
        // Only this request was refused, and not the connection.
        response.headers_mut().remove(header::CONNECTION);
    }
    // hyper sends over HTTP/2 whatever it gets, also after HEAD.
    let Answer::Text(text) = response.body_mut() else {
        return;
    };
    if !is_head {
        return;
    }
    let length = text.size_hint().exact().filter(|&length| length > 0);
    *text = Full::default();
    if let Some(length) = length {
        let known = response.headers_mut().entry(header::CONTENT_LENGTH);
        known.or_insert_with(|| length.into());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use http_body_util::BodyExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::config::{Config, Server as Settings};
    use crate::failures::Writer;
    use crate::watch::Uploads;

    const SECOND: Duration = Duration::from_secs(1);

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_connection_has_the_limit_of_its_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        keep_little_unsent(&listener).unwrap();
        let _visitor = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let limit = socket2::SockRef::from(&accepted).tcp_notsent_lowat();
        assert_eq!(limit.unwrap(), UNSENT);
    }

    /// A test over sockets always comes from this machine, and that way needs no HTTPS.
    #[tokio::test]
    async fn the_log_says_once_for_a_site_that_its_visitors_cross_the_internet_unprotected() {
        let config = "[[sites]]\nhost = 'one'\nport = 1\n[[sites]]\nhost = 'two'\nport = 2\n";
        let revision = Live::new(Config::parse(config).unwrap()).unwrap().current();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::clone(&lines);
        let writer = Writer::start(move |line| written.lock().unwrap().push(line.to_owned()));
        let writer = writer.unwrap();
        let log = Log::new(Some(writer.failures()));
        // Each core has its own.
        let other = log.clone();
        let proxy = |is_exposed| Proxy {
            names_visitor: true,
            is_exposed,
        };
        for site in &revision.config().sites {
            log.arrived(&revision, site, proxy(false));
            for log in [&log, &other, &log, &other] {
                log.arrived(&revision, site, proxy(true));
            }
        }
        writer.finish().await;
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        for (line, site) in lines.iter().zip(["one", "two"]) {
            let start = format!("Site {site}: visitors use HTTPS, but a trusted proxy asks");
            assert!(line.contains(&start), "{line}");
        }
    }

    #[test]
    fn whoever_has_to_wait_hears_for_how_long() {
        for (wait, expected) in [
            (0, "1"),
            (100, "1"),
            (999, "1"),
            (1_000, "2"),
            (9_900, "10"),
        ] {
            let response = later(Duration::from_millis(wait));
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()[header::RETRY_AFTER], expected);
        }
    }

    /// The size of the future that a function returns. Nothing runs.
    fn size<F: Future>(_: impl FnOnce() -> F) -> usize {
        size_of::<F>()
    }

    /// Stands for an argument of such a function.
    fn some<T>() -> T {
        unreachable!("nobody calls the function")
    }

    /// Thousands of quiet connections keep these, so each limit is just above what it needs.
    #[test]
    fn connections_and_requests_keep_little_room() {
        type Secure = Box<crate::records::Records<TcpStream>>;
        for (name, size, most) in [
            // What all of them have, whatever serves them.
            (
                "connection",
                size(|| Gateway::connection(some(), some(), some())),
                384,
            ),
            // One of these comes on top.
            (
                "HTTP/2",
                size(|| Gateway::visitor_http2::<Secure>(some(), some(), some(), some())),
                1_280,
            ),
            (
                "HTTP/2 with hyper",
                size(|| Gateway::http2(some(), some(), some(), some())),
                2_048,
            ),
            (
                "HTTP/1.1",
                size(|| Gateway::visitor::<Secure>(some(), some(), some(), some())),
                1_280,
            ),
            (
                "HTTP/1.1 with hyper",
                size(|| Gateway::hyper::<Secure>(some(), some(), some(), some())),
                640,
            ),
            // And this for each request that waits for the application.
            (
                "request",
                size(|| Gateway::answer(some(), some(), some(), some())),
                1_024,
            ),
        ] {
            assert!(size <= most, "{name}: {size} bytes");
        }
    }

    /// A client that sends `size` bytes every `pause`, on schedule.
    pub(super) struct Trickle {
        size: usize,
        pause: Duration,
        next: Pin<Box<tokio::time::Sleep>>,
        left: usize,
        /// The end comes a pause after the last part.
        ends_late: bool,
    }

    impl Trickle {
        pub(super) fn new(size: usize, pause: Duration, parts: usize) -> Self {
            Self {
                size,
                pause,
                next: Box::pin(sleep(pause)),
                left: parts,
                ends_late: false,
            }
        }
    }

    impl Body for Trickle {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            if self.left == 0 {
                if self.ends_late {
                    ready!(self.next.as_mut().poll(cx));
                }
                return Poll::Ready(None);
            }
            ready!(self.next.as_mut().poll(cx));
            // From the schedule and not from now, so that rounding of the
            // timer does not add up.
            let next = self.next.deadline() + self.pause;
            self.next.as_mut().reset(next);
            self.left -= 1;
            let part = Bytes::from(vec![b'.'; self.size]);
            Poll::Ready(Some(Ok(Frame::data(part))))
        }

        fn is_end_stream(&self) -> bool {
            self.left == 0 && !self.ends_late
        }
    }

    pub(super) fn upload(body: Trickle, limit: u64) -> Upload<Trickle> {
        Upload {
            body,
            left: limit,
            pace: Pace::default(),
            alarm: Alarm::default(),
            transfer: Arc::new(Transfer::new(None)),
            watch: Arc::new(Watch::new(&Settings::default())),
            open: Some(0),
            _uploading: None,
        }
    }

    /// Forward a whole body. Returns the bytes that got through and why it
    /// was cut off.
    async fn forward(mut upload: Upload<Trickle>) -> (usize, Option<Cut>) {
        let mut bytes = 0;
        while let Some(frame) = upload.frame().await {
            let Ok(frame) = frame else { break };
            bytes += frame.data_ref().map_or(0, Bytes::len);
        }
        (bytes, upload.transfer.cut())
    }

    #[test]
    fn a_redirect_goes_to_443_or_else_to_the_first_address_of_the_file() {
        for (file, open, expected) in [
            (&["[::]:443"][..], &[443][..], Some(443)),
            (&["[::]:8443", "[::]:443"], &[8443, 443], Some(443)),
            (&["[::]:8443", "[::]:9443"], &[8443, 9443], Some(8443)),
            // The file has another order since a reload.
            (&["[::]:9443", "[::]:8443"], &[8443, 9443], Some(9443)),
            // An option replaced the addresses of the file.
            (&["[::]:443"], &[8443], Some(8443)),
            (&["[::]:443"], &[], None),
        ] {
            let file: Vec<_> = file
                .iter()
                .map(|address| address.parse().unwrap())
                .collect();
            assert_eq!(redirect_port(&file, open), expected, "{file:?} {open:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_byte_at_a_time_passes_just_above_the_lowest_rate_only() {
        const PARTS: usize = 300_000;
        let start = Instant::now();
        let above = Trickle::new(1, Duration::from_micros(1_900), PARTS);
        assert_eq!(forward(upload(above, u64::MAX)).await, (PARTS, None));
        assert!(start.elapsed() > SECOND * 500);

        let start = Instant::now();
        let below = Trickle::new(1, Duration::from_micros(2_100), PARTS);
        let (bytes, cut) = forward(upload(below, u64::MAX)).await;
        assert_eq!(cut, Some(Cut::TooSlow));
        assert!((190_000..210_000).contains(&bytes), "{bytes}");
        // It loses 0.1 ms per byte, so 20 seconds last for 420.
        assert!(start.elapsed() < SECOND * 430, "{:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_client_is_cut_off_after_the_grace() {
        for received in [0, 1 << 20] {
            let start = Instant::now();
            let mut body = upload(Trickle::new(1, SECOND * 3600, 1), u64::MAX);
            // However fast the start was.
            body.pace.arrived(Duration::ZERO, received);
            assert_eq!(forward(body).await, (0, Some(Cut::TooSlow)));
            assert_eq!(start.elapsed().as_secs(), 20);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_was_held_up_has_the_same_time_after_that() {
        // Nobody may send for 30 seconds. The grace is 20 seconds without them.
        for (first, second, expected, end) in [
            (49, 0, None, 49),
            (60, 0, Some(Cut::TooSlow), 50),
            (35, 14, None, 49),
            (35, 16, Some(Cut::TooSlow), 50),
        ] {
            let uploads = Arc::new(Uploads::default());
            let body = Trickle {
                next: Box::pin(sleep(SECOND * first)),
                ..Trickle::new(1, SECOND * second, 2)
            };
            let mut body = upload(body, u64::MAX);
            let watch = Watch::of_request(&Settings::default(), Arc::clone(&uploads));
            body.watch = Arc::new(watch);
            let start = Instant::now();
            uploads.set_held(true);
            let opening = async {
                sleep(SECOND * 30).await;
                uploads.set_held(false);
            };
            let ((_, cut), ()) = tokio::join!(forward(body), opening);
            assert_eq!(cut, expected, "{first} {second}");
            assert_eq!(start.elapsed().as_secs(), end, "{first} {second}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_that_nobody_passes_on_is_over() {
        let mut body = upload(Trickle::new(1, SECOND, 2), u64::MAX);
        let watch = Arc::clone(&body.watch);
        watch.asked(true, &Settings::default());
        body.open = Some(watch.upload_began());
        watch.answering(SECOND * 60);
        watch.answered(true);
        // As long as the upload goes on, the time without a request does not begin.
        let first = watch.deadline();
        sleep(SECOND).await;
        assert_ne!(watch.deadline(), first);
        drop(body);
        let end = watch.deadline();
        assert!(end.is_some());
        sleep(SECOND).await;
        assert_eq!(watch.deadline(), end);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_application_is_not_held_against_the_client() {
        let mut body = upload(Trickle::new(1, SECOND, 100), u64::MAX);
        for _ in 0..50 {
            // The client sent this part long before anyone asked for it.
            sleep(SECOND * 600).await;
            assert!(body.frame().await.unwrap().is_ok());
        }
        assert_eq!(body.transfer.cut(), None);
    }

    /// Send a request through `pitu-http` or hyper until it is complete or cut off.
    async fn send_through(
        client: ApplicationClient,
        near: tokio::io::DuplexStream,
        request: Request<Upload<Trickle>>,
    ) -> bool {
        let transfer = Arc::clone(&request.body().transfer);
        if client == ApplicationClient::PituHttp {
            let connection = pitu_http::Connection::new(near);
            let settings = pitu_http::Settings::default();
            let mut exchange = connection.send(request, settings).unwrap();
            let sending = poll_fn(|cx| {
                exchange::advance(&mut exchange, &transfer, cx, |exchange, cx| {
                    exchange.poll_upload(cx)
                })
            });
            return sending.await.is_ok();
        }
        let current = Current::default();
        current.set(&transfer);
        let socket = TokioIo::new(Reported::new(near, current));
        let (mut sender, connection) = client::handshake(socket).await.unwrap();
        let over = async {
            while transfer.progress().stage != Stage::Sent {
                transfer.done.notified().await;
            }
        };
        tokio::select! {
            _ = connection => {}
            _ = sender.send_request(request) => {}
            () = over => {}
        }
        transfer.cut().is_none()
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_that_wait_for_a_slow_application_are_not_held_against_the_client() {
        // The first part arrives after a second. Of its 20 seconds the client has 19.2
        // left then, and they start when the application has read that part.
        for (reads, second, expected, end) in [
            (0, 19, None, 19),
            (0, 30, Some(Cut::TooSlow), 20),
            (40, 45, None, 45),
            (40, 59, None, 59),
            (40, 65, Some(Cut::TooSlow), 59),
        ] {
            for client in [ApplicationClient::PituHttp, ApplicationClient::Hyper] {
                let body = Trickle {
                    next: Box::pin(sleep(SECOND)),
                    ..Trickle::new(100, SECOND * (second - 1), 2)
                };
                let body = upload(body, u64::MAX);
                let transfer = Arc::clone(&body.transfer);
                let (near, mut far) = tokio::io::duplex(64);
                let request = Request::post("/").header("host", "a");
                let request = request.header("content-length", 200).body(body).unwrap();
                let start = Instant::now();
                let reading = async {
                    sleep(SECOND * reads).await;
                    tokio::io::copy(&mut far, &mut tokio::io::sink()).await
                };
                tokio::select! {
                    sent = send_through(client, near, request) => {
                        assert_eq!(sent, expected.is_none(), "{client:?}");
                    }
                    _ = reading => unreachable!("the connection is open"),
                }
                assert_eq!(transfer.cut(), expected, "{client:?}");
                assert_eq!(start.elapsed().as_secs(), end, "{client:?}");
            }
        }
    }

    const ANSWER: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";

    /// Send a request whose answer is there at once, and then let the application read
    /// the rest. Returns whether the request was still on its way then.
    async fn finish_through(
        client: ApplicationClient,
        near: tokio::io::DuplexStream,
        request: Request<Upload<Trickle>>,
        rest: Duration,
    ) -> bool {
        let transfer = Arc::clone(&request.body().transfer);
        if client == ApplicationClient::PituHttp {
            let connection = pitu_http::Connection::new(near);
            let settings = pitu_http::Settings::default();
            let mut exchange = connection.send(request, settings).unwrap();
            let head = poll_fn(|cx| {
                exchange::advance(&mut exchange, &transfer, cx, |exchange, cx| {
                    exchange.poll_head(cx)
                })
            });
            head.await.unwrap();
            exchange::finish(&mut exchange, &transfer, rest).await;
            return true;
        }
        let current = Current::default();
        current.set(&transfer);
        let socket = TokioIo::new(Reported::new(near, current.clone()));
        let (mut sender, connection) = client::handshake(socket).await.unwrap();
        let task = tokio::spawn(connection);
        sender.send_request(request).await.unwrap();
        sleep(Duration::from_millis(1)).await;
        let is_sending = !is_sent(&transfer, &current);
        tokio::select! {
            () = all_left(&mut sender, &current, &transfer) => {
                assert!(is_sent(&transfer, &current));
            }
            () = transfer.stalled(rest) => {}
        }
        task.abort();
        is_sending
    }

    #[tokio::test(start_paused = true)]
    async fn an_application_that_has_answered_has_its_time_for_every_piece() {
        const LONG: usize = 400;
        // It reads 32 bytes every 800 ms and has a second for each. Without a break, it
        // gets everything. After five pieces, the second ends after five seconds.
        for (pieces, is_whole) in [(usize::MAX, true), (5, false)] {
            for (client, in_head) in [
                (ApplicationClient::PituHttp, false),
                (ApplicationClient::PituHttp, true),
                (ApplicationClient::Hyper, false),
                // hyper is ready for another request before a head has left.
                (ApplicationClient::Hyper, true),
            ] {
                let body = Trickle::new(LONG, Duration::ZERO, usize::from(!in_head));
                let body = upload(body, u64::MAX);
                let (near, mut far) = tokio::io::duplex(64);
                let request = Request::post("/").header("host", "a");
                let request = if in_head {
                    request.header("x-long", ".".repeat(LONG))
                } else {
                    request.header("content-length", LONG)
                };
                let request = request.body(body).unwrap();
                let start = Instant::now();
                let reading = async {
                    // hyper refuses one that comes before the request.
                    sleep(Duration::from_millis(1)).await;
                    far.write_all(ANSWER).await.unwrap();
                    let mut read = Vec::new();
                    for _ in 0..pieces {
                        sleep(SECOND * 4 / 5).await;
                        let mut piece = [0; 32];
                        match far.read(&mut piece).await.unwrap() {
                            0 => break,
                            taken => read.extend_from_slice(&piece[..taken]),
                        }
                    }
                    read
                };
                let sending = async {
                    let was_sending = finish_through(client, near, request, SECOND).await;
                    (was_sending, start.elapsed().as_secs())
                };
                let (read, (was_sending, end)) = tokio::join!(reading, sending);
                assert!(was_sending, "{client:?} {in_head}");
                let has_all = read.windows(LONG).any(|part| part == [b'.'; LONG]);
                assert_eq!(has_all, is_whole, "{client:?} {in_head}");
                if is_whole {
                    assert!(end > 5, "{client:?} {in_head} {end}");
                } else {
                    assert_eq!(end, 5, "{client:?} {in_head}");
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_cannot_put_off_the_end_for_an_application_that_takes_nothing() {
        for client in [ApplicationClient::PituHttp, ApplicationClient::Hyper] {
            // The first part fills the way, and the others come before each limit. The end
            // of a short body does too.
            for parts in [2, 30] {
                let body = upload(Trickle::new(100, SECOND * 9 / 10, parts), u64::MAX);
                let transfer = Arc::clone(&body.transfer);
                let (near, mut far) = tokio::io::duplex(64);
                let request = Request::post("/").header("host", "a");
                let request = request.header("content-length", 100 * parts);
                let request = request.body(body).unwrap();
                let start = Instant::now();
                let answering = async {
                    sleep(Duration::from_millis(1)).await;
                    far.write_all(ANSWER).await.unwrap();
                };
                tokio::join!(finish_through(client, near, request, SECOND), answering);
                assert_eq!(start.elapsed().as_millis() / 100, 19, "{client:?} {parts}");
                assert_eq!(transfer.cut(), None, "{client:?} {parts}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_a_late_upload_has_its_time_too() {
        const LAST: &[u8] = b"0\r\n\r\n";
        for client in [ApplicationClient::PituHttp, ApplicationClient::Hyper] {
            // The first round measures what comes before the last chunk. In the second one
            // that fills the way, and the application reads on just after the end came.
            let mut room = 1024;
            for round in ["wide", "narrow"] {
                let body = Trickle {
                    next: Box::pin(sleep(Duration::ZERO)),
                    ends_late: true,
                    ..Trickle::new(40, SECOND * 3, 1)
                };
                let (near, mut far) = tokio::io::duplex(room);
                let request = Request::post("/").header("host", "a");
                let request = request.body(upload(body, u64::MAX)).unwrap();
                let reading = async {
                    sleep(Duration::from_millis(1)).await;
                    far.write_all(ANSWER).await.unwrap();
                    sleep(SECOND * 31 / 10).await;
                    let mut read = Vec::new();
                    far.read_to_end(&mut read).await.unwrap();
                    read
                };
                let sending = finish_through(client, near, request, SECOND);
                let (read, _) = tokio::join!(reading, sending);
                assert!(read.ends_with(LAST), "{client:?} {round}");
                room = read.len() - LAST.len();
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_ends_when_the_application_closes_the_connection() {
        for client in [ApplicationClient::PituHttp, ApplicationClient::Hyper] {
            let body = upload(Trickle::new(0, Duration::ZERO, 0), u64::MAX);
            let (near, mut far) = tokio::io::duplex(64);
            let request = Request::post("/").header("host", "a");
            // More than fits on the way.
            let request = request
                .header("x-long", ".".repeat(400))
                .body(body)
                .unwrap();
            let start = Instant::now();
            let closing = async move {
                sleep(Duration::from_millis(1)).await;
                far.write_all(ANSWER).await.unwrap();
                sleep(SECOND / 2).await;
                drop(far);
            };
            let sending = finish_through(client, near, request, SECOND * 300);
            let (was_sending, ()) = tokio::join!(sending, closing);
            assert!(was_sending, "{client:?}");
            assert_eq!(start.elapsed().as_secs(), 0, "{client:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_passes_up_to_its_limit_and_not_a_byte_more() {
        for (size, parts, limit, expected) in [
            (10, 10, 100, (100, None)),
            (10, 11, 100, (100, Some(Cut::TooLarge))),
            (100, 1, 99, (0, Some(Cut::TooLarge))),
            (1, 1, 0, (0, Some(Cut::TooLarge))),
        ] {
            let body = Trickle::new(size, Duration::from_millis(1), parts);
            assert_eq!(forward(upload(body, limit)).await, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn all_attempts_of_one_request_share_the_time_to_wait() {
        let text = "[[sites]]\nhost = 'shop'\nport = 1\nlimits = { restart_wait_seconds = 10 }";
        let config = Config::parse(text).unwrap();
        let waiting = load::Waiting::default();
        let mut wait = Wait::default();
        let start = Instant::now();
        let mut attempts = 0;
        while attempts < 60 && wait.pause(&config.sites[0], &waiting).await {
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
    async fn another_attempt_has_only_the_time_that_is_left() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The first attempt has all of its own time, also for a site that never waits.
        for (wait, refusals, expected) in [(10, 0, 60), (0, 0, 60), (10, 3, 10), (100, 3, 60)] {
            let (gateway, mut site, _) = gateway("", &app);
            site.limits.restart_wait_seconds = wait;
            site.limits.connect_seconds = 60;
            let attempts = AtomicUsize::new(0);
            let dial = || async {
                if attempts.fetch_add(1, Ordering::Relaxed) < refusals {
                    return Err::<(), _>(ErrorKind::ConnectionRefused.into());
                }
                // It takes the connection, and nobody accepts it.
                std::future::pending().await
            };
            let why = |error: &io::Error| (Reason::of_dial(error), limits::passes(error.kind()));
            let start = Instant::now();
            let mut waits = Wait::default();
            let failure = gateway.reach(&site, &mut waits, dial, why, || None).await;
            assert!(matches!(
                failure.unwrap_err(),
                Failure::Application(Reason::NotAccepted)
            ));
            assert_eq!(attempts.load(Ordering::Relaxed), refusals + 1);
            assert_eq!(start.elapsed().as_secs(), expected, "{wait} {refusals}");
        }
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
                transfer.starved(|| watch.upload_time());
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
        transfer.starved(time);
        sleep(SECOND * 5).await;
        assert!(transfer.waits_for_client(time()));
        // The own client has parts that the application does not take.
        transfer.held();
        assert!(!transfer.waits_for_client(time()), "it takes nothing");
        // hyper asks for more all the same.
        transfer.progress().collects = true;
        transfer.starved(time);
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
        transfer.starved(time);
        sleep(SECOND).await;
        assert!(transfer.waits_for_client(time()));
        transfer.finish();
        assert!(!transfer.waits_for_client(time()), "all of it arrived");
    }

    #[test]
    fn the_answer_above_the_cap_has_the_length_it_announces() {
        let text = std::str::from_utf8(FULL).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.ends_with(&format!("content-length: {}", body.len())));
    }

    /// One core of two, with a site at the port of `app`.
    pub(super) fn gateway(server: &str, app: &TcpListener) -> (Gateway, Site, Route) {
        let port = app.local_addr().unwrap().port();
        let text = format!("[server]\n{server}\n[[sites]]\nhost = 'shop'\nport = {port}\n");
        let config = crate::config::Config::parse(&text).unwrap();
        let site = config.sites[0].clone();
        let gateway = Gateway {
            view: View::new(Arc::new(Live::new(config).unwrap())),
            load: Arc::new(Load::new(2)),
            pools: [Pool::default(), Pool::default()].into(),
            room: Arc::new(Room::new(2)),
            disk: Arc::new(Disk::new(1)),
            uploads: Arc::new(Store::new("/nowhere".into())),
            https: [].into(),
            patience: Longest::default(),
            log: Log::new(None),
            later: Later::default(),
            core: 0,
        };
        let owner = Owner::new(&site);
        (gateway, site, Route { owner, many: false })
    }

    #[tokio::test]
    async fn an_answer_of_pitu_itself_keeps_its_place_until_its_last_part_left() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (gateway, ..) = gateway("", &app);
        let gateway = Arc::new(gateway);
        let service = service_fn(|request| {
            let gateway = Arc::clone(&gateway);
            async move {
                let address = IpAddr::from([127, 0, 0, 1]);
                let origin = Origin {
                    address,
                    visitor: gateway.load.visitors.at(address),
                    port: 1,
                    ends: Ends {
                        client: 1,
                        server: address,
                    },
                    certificate: None,
                    drops: None,
                };
                let facts = Facts {
                    origin: &origin,
                    many: true,
                    tells_room: false,
                    agreed: None,
                    uploading: None,
                };
                let watch = Arc::new(Watch::new(&Settings::default()));
                let request = Request::map(request, Arriving::Hyper);
                let answer = gateway.answer(request, facts, watch).await;
                assert_eq!(answer.status(), StatusCode::MISDIRECTED_REQUEST);
                let count = || gateway.load.requests.count();
                // The engine is done with the answer and still has a part of it.
                let part = answer.body().transfer.clone();
                assert_eq!(count(), 1);
                drop(answer);
                assert_eq!(count(), 1);
                drop(part);
                assert_eq!(count(), 0);
                Ok::<_, Infallible>(Response::new(Full::<Bytes>::default()))
            }
        });
        let (mut client, socket) = tokio::io::duplex(1_000);
        client
            .write_all(b"GET / HTTP/1.0\r\nHost: other\r\n\r\n")
            .await
            .unwrap();
        let connection = http1::Builder::new().serve_connection(TokioIo::new(socket), service);
        connection.await.unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.0 200"), "{answer}");
    }

    fn is_pending(future: Pin<&mut impl Future>) -> bool {
        let mut context = Context::from_waker(std::task::Waker::noop());
        future.poll(&mut context).is_pending()
    }

    #[tokio::test]
    async fn a_connection_that_comes_back_during_the_wait_makes_room() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (gateway, site, route) = gateway("", &app);
        let used = gateway.connect(&site, false).await.unwrap();
        // The other core never answers.
        gateway.room.keeps(1);
        let mut room = pin!(gateway.make_room());
        assert!(is_pending(room.as_mut()));
        gateway.pools[0].put(route, Instant::now(), used);
        assert!(room.await);
        assert_eq!(gateway.load.upstreams.count(), 0);
        assert!(!gateway.make_room().await);
    }

    #[tokio::test]
    async fn a_lower_limit_counts_for_a_connection_that_is_on_its_way() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for most in [2, 1] {
            let (gateway, site, route) = gateway("max_connections = 2", &app);
            let unused = gateway.connect(&site, false).await.unwrap();
            gateway.pools[0].put(route.clone(), Instant::now(), unused);
            let mut connecting = pin!(gateway.connect(&site, false));
            assert!(is_pending(connecting.as_mut()));
            let file = std::env::temp_dir().join(format!("pitu-lower-{}", std::process::id()));
            let port = site.port.unwrap();
            let text = format!(
                "[server]\nmax_connections = {most}\n[[sites]]\nhost = 'shop'\nport = {port}\n"
            );
            std::fs::write(&file, text).unwrap();
            gateway.view.live().reload(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            assert!(connecting.await.is_ok());
            assert_eq!(gateway.pools[0].take(&route).is_some(), most == 2);
        }
    }
}
