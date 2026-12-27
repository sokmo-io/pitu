//! The HTTP server and streaming proxy, built on hyper and rustls.
//!
//! Only this module, the one below it and the client for certificates in
//! [`acme`](crate::acme) know the engine. They ask
//! [`proxy::decide`] what to do with a request, move the bytes and apply the
//! [`limits`]. One thread accepts all connections and applies the cap.
//! [`Cores`] serve them. `secured` adds TLS and HTTP/2, and `visitor` is the other
//! engine for HTTP/1.1.

mod application;
mod collecting;
mod exchange;
mod files;
mod php;
mod reply;
mod reported;
mod secured;
mod transfer;
mod tunnel;
mod upload;
mod visitor;

use std::convert::Infallible;
use std::error::Error;
use std::future::poll_fn;
use std::io::{self, Read, Write};
use std::mem;
use std::net::{self, IpAddr, Shutdown, SocketAddr};
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, ready};
use std::time::Duration;

use http::header;
use http::request::Parts;
use http::{Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::{Body, Bytes};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::patience::Longest;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep};

use crate::client::Proxy;
use crate::config::{ApplicationClient, Limits, Site, VisitorEngine};
use crate::cores::{Cores, Later};
use crate::dates;
use crate::disk::Disk;
use crate::drops::{Drops, Pending};
use crate::early::Early;
use crate::failures::{Failures, Reason};
use crate::forwarding::{Peer, is_websocket};
use crate::limits;
use crate::live::{Live, Revision, View};
use crate::load::{Connected, Load, Taken, Visitor};
use crate::pool::Pool;
use crate::proxy::{self, Action, Https};
use crate::room::Room;
use crate::streams::{self, Uploading};
use crate::tls::Certificate;
use crate::uploads::{self, Store};
use crate::watch::{Alarm, ClientSocket, Observe, Watch, Watched};
use application::{Application, Lease};
use php::{Caller, Ends};
use reply::{Answer, Farewell, Reading, Reply, fit, later, refuse, status};
pub(crate) use transfer::Transfer;
use transfer::{Cut, Failure, Place, Wait, overdue};
use tunnel::Tunnel;
use upload::{Upload, upload};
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

/// Whether nothing can follow. Over HTTP/2, the end of a body can come later than its length,
/// and only one of the two engines looks at that by itself.
fn is_empty(body: &impl Body) -> bool {
    body.is_end_stream() || body.size_hint().exact() == Some(0)
}

#[cfg(test)]
mod tests {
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
    async fn all_attempts_of_one_request_share_the_time_to_wait() {
        let text = "[[sites]]\nhost = 'shop'\nport = 1\nlimits = { restart_wait_seconds = 10 }";
        let config = Config::parse(text).unwrap();
        let waiting = crate::load::Waiting::default();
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
}
