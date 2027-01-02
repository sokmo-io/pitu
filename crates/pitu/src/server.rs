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
mod gateway;
mod gzip;
mod observation;
mod php;
mod reply;
mod reported;
mod secured;
mod transfer;
mod tunnel;
mod upload;
mod visitor;

use std::error::Error;
use std::future::poll_fn;
use std::io::{self, Read, Write};
use std::net::{self, IpAddr, Shutdown, SocketAddr};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use pitu_http::patience::Longest;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{MissedTickBehavior, interval, sleep};

pub use self::application::connect;

use crate::client::Proxy;
use crate::config::Site;
use crate::cores::{Cores, Reporting, Watchdog};
use crate::disk::Disk;
use crate::failures::{Failures, Reason};
use crate::limits;
use crate::live::{Live, Revision, View};
use crate::load::{Connected, Load, Taken};
use crate::pool::Pool;
use crate::room::Room;
use crate::streams;
use crate::uploads::{self, Store};
use application::Lease;
pub use gateway::redirect_port;
use gateway::{Facts, Gateway, Origin, Owner, Route, rest, settings};
use reply::{Answer, Farewell, Reply, refuse, status};
use transfer::{Failure, Wait, overdue};
pub(crate) use transfer::{Place, Transfer};
use tunnel::Tunnel;
use upload::Upload;
use visitor::Arriving;
pub use visitor::head_limits;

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
    builds: Arc<files::Builds>,
    uploads: Arc<Store>,
    watchdog: Option<Watchdog>,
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
            builds: Arc::new(files::Builds::new(std::time::SystemTime::now)),
            uploads: Arc::new(Store::new(uploads::FOLDER.into())),
            patience: Longest::default(),
            log: Log::new(None),
            watchdog: None,
        }
    }

    /// Tell `failures` why requests fail and when a core stops making progress.
    /// Whoever started its
    /// [`Writer`](crate::failures::Writer) also finishes it, after the server.
    #[must_use]
    pub fn reporting(self, failures: Arc<Failures>) -> Self {
        let log = Log::new(Some(failures));
        Self { log, ..self }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn watchdog(self, watchdog: Option<Watchdog>) -> Self {
        Self { watchdog, ..self }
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
        let (live, load, log) = (self.live, self.load, self.log);
        let plain = listeners.http.len();
        let listeners: Vec<_> = listeners.http.into_iter().chain(listeners.https).collect();
        let ports = prepare(&listeners)?;
        let https: Arc<[_]> = ports[plain..].into();
        let pools: Arc<[_]> = load.cores.iter().map(|_| Pool::default()).collect();
        let room = Arc::new(Room::new(load.cores.len()));
        let compressors = Arc::new(gzip::Pool::default());
        let copies = gzip::Copies::new(std::time::SystemTime::now);
        let worker = copies.start(Arc::clone(&compressors));
        let reporting = log.progress(&live, self.watchdog);
        let mut cores = Cores::start_with(&load.cores, drain, reporting, |core, later| {
            let gateway = Arc::new(Gateway {
                #[cfg(test)]
                fresh: std::sync::Mutex::default(),
                view: View::new(Arc::clone(&live)),
                load: Arc::clone(&load),
                requests: crate::load::Requests::new(&load.requests),
                pools: Arc::clone(&pools),
                copies: Arc::clone(&copies),
                builds: Arc::clone(&self.builds),
                compressors: Arc::clone(&compressors),
                room: Arc::clone(&room),
                disk: Arc::clone(&self.disk),
                uploads: Arc::clone(&self.uploads),
                https: Arc::clone(&https),
                patience: self.patience,
                log: log.clone(),
                later: later.clone(),
                core,
            });
            let requests = Arc::clone(&gateway.requests);
            let serve = move |client, stopping| Arc::clone(&gateway).connection(client, stopping);
            (requests, serve)
        })?;
        let _background = background(&live, &load, &log);
        let mut shutdown = pin!(shutdown);
        let mut idle_check = interval(IDLE_CHECK);
        idle_check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (mut next, mut failures) = (0, 0_u32);
        loop {
            let (index, accepted) = tokio::select! {
                () = &mut shutdown => break,
                error = cores.failed() => return Err(error),
                now = idle_check.tick() => {
                    self.builds.sweep();
                    idle_tick(now, &live, &copies, &pools);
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
        drop((worker, listeners));
        cores.stop().await
    }
}

fn background(live: &Arc<Live>, load: &Load, log: &Log) -> tokio::task::JoinSet<()> {
    let mut background = tokio::task::JoinSet::new();
    if let Some(log) = &log.failures {
        background.spawn(Arc::clone(live).watch_config(Arc::clone(log)));
    }
    background.spawn(Arc::clone(&load.rates).reclaim(IDLE_CHECK));
    background
}

fn idle_tick(
    now: tokio::time::Instant,
    live: &Live,
    copies: &gzip::Copies,
    pools: &[Pool<Route, application::Application>],
) {
    copies.sweep(live.current().folders());
    if let Some(limit) = now.checked_sub(IDLE_LIMIT) {
        for pool in pools {
            pool.expire(limit);
        }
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

    fn progress(&self, live: &Live, watchdog: Option<Watchdog>) -> Option<Reporting> {
        if self.failures.is_none() && live.counts.is_none() && watchdog.is_none() {
            return None;
        }
        Some(Reporting {
            period: Duration::from_secs(1),
            log: self.failures.clone(),
            stalls: live
                .counts
                .as_ref()
                .map(|counts| Arc::clone(&counts.core_stalls)),
            watchdog,
        })
    }

    fn rates_full(&self, site: &Site, rates: &crate::rate::Rules, full: &crate::rate::Full<'_>) {
        if let Some(log) = &self.failures {
            let id = site.id();
            let selector = match rates.selector(site, full.rule) {
                Some((kind, path)) => format!("{kind} {path:?}"),
                None => "whole site".to_owned(),
            };
            log.say(crate::failures::timed(format_args!(
                "The rate table has no room for new clients of site {id} ({selector}). {} of {} places are in use. They share allowances by network.",
                full.used, full.capacity
            )));
        }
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

/// Make the listeners ready for their connections. Returns the port of each.
fn prepare(listeners: &[TcpListener]) -> io::Result<Vec<u16>> {
    let mut ports = Vec::with_capacity(listeners.len());
    for listener in listeners {
        ports.push(listener.local_addr()?.port());
        // An old system without it still works.
        #[cfg(target_os = "linux")]
        let _ = keep_little_unsent(listener);
    }
    Ok(ports)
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

fn seconds(number: u32) -> Duration {
    Duration::from_secs(number.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::failures::Writer;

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
        let totals = writer.failures().totals();
        assert!(totals.iter().any(|total| total == (Reason::Exposed, 2)));
        writer.finish().await;
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        for (line, site) in lines.iter().zip(["one", "two"]) {
            let start = format!("Site {site}: visitors use HTTPS, but a trusted proxy asks");
            assert!(line.contains(&start), "{line}");
        }
    }

    #[test]
    fn the_answer_above_the_cap_has_the_length_it_announces() {
        let text = std::str::from_utf8(FULL).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.ends_with(&format!("content-length: {}", body.len())));
    }
}

#[cfg(test)]
mod refusals;

#[cfg(test)]
mod response_tests;
