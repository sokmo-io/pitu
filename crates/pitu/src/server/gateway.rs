//! Chooses the site of a request and the way to answer it.
//!
//! [`Gateway`] has what the connections of one core share. Its neighbours add the ways to
//! answer: `files`, `php`, `exchange` and `application`.

use std::convert::Infallible;
use std::future::poll_fn;
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::sync::{Arc, PoisonError};
use std::task::{Poll, ready};
use std::time::Duration;

use http::header;
use http::request::Parts;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{Either, Empty, Full};
use hyper::body::{Body, Bytes};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::patience::Longest;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::Instant;

use super::application::Application;
use super::php::{Caller, Ends, Program};
use super::reply::{Answer, Reply, fit, later, refuse, status};
use super::transfer::{Cut, Failure, Place, Reservation};
use super::upload::{prepare, upload};
use super::visitor::Arriving;
use super::{Agreed, Client, FIRST_PART, Log, amount, seconds};
use crate::config::{ApplicationClient, Limits, Site, VisitorEngine};
use crate::cores::Later;
use crate::dates;
use crate::disk::Disk;
use crate::drops::{Drops, Pending};
use crate::early::Early;
use crate::failures::Reason;
use crate::forwarding::{Peer, is_websocket};
use crate::live::{Held, Revision, View};
use crate::load::{Load, Requests, Visitor};
use crate::pool::Pool;
use crate::proxy::{self, Action, Destination, Https};
use crate::request::Refusal;
use crate::room::Room;
use crate::routing::Router;
use crate::streams::Uploading;
use crate::tls::Certificate;
use crate::uploads::Store;
use crate::watch::{Alarm, ClientSocket, Observe, Watch, Watched};

/// The parts of a [`Peer`], for the lifetime of a connection.
#[derive(Clone)]
pub(super) struct Origin {
    pub(super) address: IpAddr,
    pub(super) visitor: Arc<Visitor>,
    pub(super) port: u16,
    pub(super) ends: Ends,
    /// The certificate that Pitu showed to the client.
    pub(super) certificate: Option<Arc<Certificate>>,
    /// The dropped requests, if a proxy has those of many visitors in this connection.
    pub(super) drops: Option<Arc<Drops>>,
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
pub(super) struct Facts<'a> {
    /// Whoever opened the connection.
    pub(super) origin: &'a Origin,
    /// The connection can have other requests open at the same time.
    pub(super) many: bool,
    /// The engine tells each answer how much of it can leave, so that it reads no more.
    pub(super) tells_room: bool,
    /// For the socket to an application, if the connection can become a WebSocket.
    pub(super) agreed: Option<&'a Agreed>,
    /// Keeps the connection in use for as long as the upload goes on.
    pub(super) uploading: Option<Uploading>,
}

/// A request that passed every check of its connection and its headers.
struct Received<'a> {
    destination: Destination<'a>,
    /// Only for a site with PHP. On the heap, or every request would keep room for it.
    caller: Option<Box<Caller>>,
    /// Counts the request if the visitor drops it.
    pending: Pending,
}

/// Drop the revision before the wait for an application. A slow one would keep the folders of all
/// sites open after a reload. PHP keeps the release that runs this request.
fn let_go(revision: Held, caller: &mut Option<Box<Caller>>, site: &Site) {
    if let Some(caller) = caller {
        caller.program = Program::of(&revision, site);
    }
    drop(revision);
}

/// The application of a site. After a reload, the port can belong to another site, and
/// a connection from before still leads to the application of this one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Owner {
    /// 0 if PHP-FPM serves the site.
    pub(super) port: u16,
    /// The `id` of the site.
    pub(super) site: Box<str>,
}

impl Owner {
    pub(super) fn of(destination: &Destination<'_>) -> Self {
        Self {
            port: destination.port().unwrap_or_default(),
            site: destination.site.id().into(),
        }
    }

    pub(super) fn new(site: &Site) -> Self {
        Self::of(&Destination::from(site))
    }
}

/// Which connections to an application can serve a request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Route {
    pub(super) owner: Owner,
    /// They read small parts, because the client can have many open requests.
    pub(super) many: bool,
}

/// What the connections of one core share.
pub(super) struct Gateway {
    #[cfg(test)]
    pub(super) fresh: std::sync::Mutex<Option<tokio::io::DuplexStream>>,
    pub(super) view: View,
    pub(super) load: Arc<Load>,
    pub(super) requests: Arc<Requests>,
    pub(super) copies: Arc<super::gzip::Copies>,
    pub(super) builds: Arc<super::files::Builds>,
    pub(super) compressors: Arc<super::gzip::Pool>,
    /// The unused connections of every core. A core uses only its own, but can
    /// close any of them to stay below the cap.
    pub(super) pools: Arc<[Pool<Route, Application>]>,
    /// For those that only their core can close.
    pub(super) room: Arc<Room>,
    /// The threads that look for files.
    pub(super) disk: Arc<Disk>,
    /// Where large bodies wait.
    pub(super) uploads: Arc<Store>,
    /// The ports for HTTPS.
    pub(super) https: Arc<[u16]>,
    /// How long bytes wait for a visitor who takes too few of them.
    pub(super) patience: Longest,
    pub(super) log: Log,
    /// For work that goes on without a visitor.
    pub(super) later: Later,
    pub(super) core: usize,
}

impl Gateway {
    /// Serve one client. An error here belongs to a client that is gone.
    pub(super) fn connection(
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
    pub(super) async fn http1<S: ClientSocket>(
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
    pub(super) fn watch(&self) -> Arc<Watch> {
        let watch = Watch::new(self.view.current().server());
        watch.limit_patience(Some(self.patience.socket));
        Arc::new(watch)
    }

    pub(super) async fn hyper<S: ClientSocket>(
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
                Poll::Ready(End::alarm(&watch, rest.is_some()))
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
    pub(super) fn answer(
        self: &Arc<Self>,
        request: Request<Arriving>,
        mut facts: Facts<'_>,
        watch: Arc<Watch>,
    ) -> impl Future<Output = Response<Reply>> {
        let (origin, many) = (facts.origin, facts.many);
        let (mut parts, body) = request.into_parts();
        // Before the headers are prepared, which takes away what says so.
        let for_websocket = is_websocket(&parts);
        let is_head = parts.method == Method::HEAD;
        async move {
            let (revision, routes, index) = self.view.for_request();
            let mut guard = None;
            let found = super::observation::begin(index, self.core, &watch, &mut guard);
            let server = routes.server();
            let empty = body.is_end_stream();
            watch.asked(!empty, server);
            let mut place = self.place(server.connections());
            let refusal = |response| (response, None, None);
            let idle = |site: &Destination<'_>| Some(site.limits().stream_idle_seconds);
            let mut pending = Pending::default();

            let own = server.application_client == ApplicationClient::PituHttp;
            let repeat = own && empty && crate::forwarding::can_repeat(&parts);
            // Without a body, because what follows belongs to the WebSocket.
            facts.agreed = facts.agreed.filter(|_| empty && for_websocket);
            let mut headers = None;
            let policy = &mut headers;
            let (mut reserved, mut offer) = (None, None);
            let from = (&**revision, &**routes);
            let receiver = self.receiver(from, &mut parts, origin, &mut place, policy, found);
            let (mut response, stream_idle, lease) = match receiver {
                ControlFlow::Break(response) => refusal(response),
                ControlFlow::Continue(mut accepted) => 'answered: {
                    pending = accepted.pending;
                    let destination = accepted.destination;
                    let more = for_websocket || !is_empty(&body);
                    let file = self.file(&revision, destination.site, &parts, more, many);
                    if let Some(response) = file.await {
                        if let Some(policy) = &mut headers {
                            policy.source = crate::response::Source::File;
                        }
                        break 'answered (response, idle(&destination), None);
                    }
                    let reservation = reserved.insert(Reservation::Direct(place.take()));
                    let compress = destination.site.response.compress && !for_websocket;
                    offer = crate::compression::Offer::application(&parts, compress);
                    let_go(revision, &mut accepted.caller, destination.site);
                    let body = match &mut guard {
                        Some(guard) => guard.upload(body),
                        None => body,
                    };
                    let request = prepare(Request::from_parts(parts, body));
                    let to = &destination;
                    let limits = to.limits();
                    let uploading = facts.uploading.take();
                    let mut measured = |r, u| upload(r, limits, &watch, reservation.share(), u);
                    let forwarded = if let Some(caller) = accepted.caller {
                        let request = measured(request, uploading);
                        // On the heap, for the same reason as the caller.
                        Box::pin(self.php(request, caller, to, many, &watch))
                            .await
                            .map(|response| (response, None))
                    } else if own {
                        let request = if empty && !for_websocket {
                            request.map(|_| Either::Left(Empty::new()))
                        } else {
                            measured(request, uploading).map(Either::Right)
                        };
                        let sent = self.exchange(request, to, &facts, &watch, reservation, repeat);
                        sent.await.map(|response| (response, None))
                    } else {
                        let request = measured(request, uploading);
                        // On the heap, or every request would keep room for this client.
                        let sent = self.forward(request, to, many, &watch);
                        Box::pin(sent).await.map(|(response, used)| {
                            (response.map(Answer::Incoming), Some(Box::new(used)))
                        })
                    };
                    match forwarded {
                        Ok((response, lease)) => (response, idle(&destination), lease),
                        Err(failure) => {
                            refusal(self.failed(&destination, failure, mem::take(&mut pending)))
                        }
                    }
                }
            };
            fit(&mut response, headers, is_head, many);
            self.compress(&mut response, offer.as_ref());
            // Bounds an answer of Pitu itself that the client does not read.
            let idle = stream_idle.unwrap_or_else(|| routes.server().idle_seconds);
            watch.answering(seconds(idle));
            let guard = guard.and_then(|g| g.handoff(&response, is_head));
            let reservation = reserved.unwrap_or_else(|| Reservation::local(place));
            let refused = stream_idle.is_none();
            let reply = |body| Reply::new(body, watch, reservation, pending, lease, refused, guard);
            dated(response.map(reply))
        }
    }

    /// The place of a request in the count of all, if one of the `limit` is free.
    fn place(&self, limit: u32) -> Option<Place> {
        self.requests.take(amount(limit)).map(Place::new)
    }

    /// Say why a request failed, in the log and to the visitor.
    fn failed(
        &self,
        destination: &Destination<'_>,
        failure: Failure,
        pending: Pending,
    ) -> Response<Answer> {
        // Whoever drops an upload can end it here first.
        if !matches!(failure, Failure::Client(Cut::Unreadable)) {
            pending.let_go();
        }
        match failure {
            Failure::Application(reason) => {
                self.application_failed(&Owner::of(destination), reason);
            }
            Failure::AllBusy(processes, why) => {
                let reason = match why {
                    crate::turns::NoTurn::Full => Reason::QueueFull,
                    crate::turns::NoTurn::Expired => Reason::AllBusy,
                };
                self.log
                    .note(Some(&destination.site.id()), reason, processes);
            }
            Failure::Client(_) | Failure::Refused(_) => {}
        }
        failure.response()
    }

    pub(super) fn application_failed(&self, owner: &Owner, reason: Reason) {
        if owner.port == 0 {
            self.log.failed(owner, reason);
        } else if let Some(log) = &self.log.failures {
            log.failed(self.view.live(), &owner.site, owner.port, reason);
        }
    }

    pub(super) fn answered(&self, owner: &Owner) {
        if self.view.awaits_answer(&owner.site, owner.port) {
            if let Some(log) = &self.log.failures {
                log.answered(self.view.live(), &owner.site, owner.port);
            }
        }
    }

    /// Where to count dropped requests, if a proxy opened the connection.
    pub(super) fn drops(&self, origin: &Origin) -> Option<Arc<Drops>> {
        let is_shared = self.view.current().is_proxy(origin.address);
        is_shared.then(|| Arc::new(Drops::new(Instant::now())))
    }

    /// Find the site whose application gets a request, or answer it here. A request above the
    /// limits loses its place.
    fn receiver<'a>(
        &self,
        (revision, routes): (&Revision, &'a Router<'static>),
        parts: &mut Parts,
        origin: &Origin,
        place: &mut Option<Place>,
        headers: &mut Option<crate::response::Headers<'a>>,
        found: impl FnOnce(&Site),
    ) -> ControlFlow<Response<Answer>, Received<'a>> {
        let server = revision.server();
        let Some(taken) = place else {
            self.view.live().refused_without_site();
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
        let (client, site, action) = proxy::decide_with_headers(
            routes,
            https,
            parts,
            &origin.peer(),
            headers,
            |site, rates, rules, address| {
                let table = &self.load.rates;
                table.take(
                    rules,
                    address,
                    || table.now(),
                    |full| self.log.rates_full(site, rates, &full),
                )
            },
        );
        match site {
            Some(site) => found(site),
            None => self.view.live().refused_without_site(),
        }
        let arrived = || {
            if let (Some(site), Some(proxy)) = (site, client.proxy) {
                self.log.arrived(revision, site, proxy);
            }
        };
        if let Err(Refusal::Rate(seconds)) = action {
            // Without the visitor, a rule can refuse everybody behind a proxy.
            arrived();
            // Or whoever does not read these answers would fill all places.
            *place = None;
            return ControlFlow::Break(super::reply::retry_after(seconds));
        }
        let limit = server.max_requests_per_ip;
        if !taken.count(&self.load, &origin.visitor, client.address, limit) {
            self.log.note(None, Reason::ManyRequests, limit);
            *place = None;
            return ControlFlow::Break(later(Duration::ZERO));
        }
        arrived();
        ControlFlow::Break(match action {
            Ok(Action::Proxy(destination)) => {
                let drops = origin.drops.as_ref();
                let pending = drops.map(|drops| drops.begin(client.address, Instant::now()));
                match pending.transpose() {
                    Ok(pending) => {
                        let caller = destination.port().is_none().then(|| {
                            Box::new(Caller {
                                version,
                                client,
                                ends: origin.ends,
                                program: None,
                            })
                        });
                        return ControlFlow::Continue(Received {
                            destination,
                            caller,
                            pending: pending.unwrap_or_default(),
                        });
                    }
                    Err((wait, reason)) => {
                        self.log.note(Some(&destination.site.id()), reason, 0);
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
            Err(refusal) => refused(revision, site, refusal),
        })
    }
}

fn refused(revision: &Revision, site: Option<&Site>, refusal: Refusal) -> Response<Answer> {
    let Refusal::Maintenance(seconds) = refusal else {
        return refuse(refusal.status());
    };
    let page = site
        .and_then(|site| site.maintenance.as_ref())
        .and_then(|mode| mode.page.as_deref())
        .and_then(|path| revision.pages.get(path));
    super::reply::maintenance(seconds, page)
}

/// How our own client reads an answer for a visitor.
pub(super) fn settings(many: bool, tells_room: bool) -> pitu_http::Settings {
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

/// Where plain requests are sent once their site has a certificate: to 443, which an
/// address does not have to name, or else to the first of the addresses in the file.
/// `open` has the ports on which Pitu really listens, which can come from an option.
pub fn redirect_port(file: &[SocketAddr], open: &[u16]) -> Option<u16> {
    if open.contains(&443) {
        return Some(443);
    }
    let mut listed = file.iter().map(SocketAddr::port);
    let first = listed.find(|port| open.contains(port));
    first.or(open.first().copied())
}

/// How long an application that has answered may take nothing of the rest of a request.
pub(super) fn rest(limits: &Limits) -> Duration {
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

impl End {
    fn alarm(watch: &Watch, rests: bool) -> Self {
        if rests {
            Self::Rests
        } else {
            watch.expire();
            Self::Cut
        }
    }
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
pub(super) mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::Server as Settings;
    use crate::live::Live;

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
                size(|| Gateway::http2::<Secure>(some(), some(), some(), some())),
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
                1_056,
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

    /// One core of two, with a site at the port of `app`.
    pub(in crate::server) fn gateway(server: &str, app: &TcpListener) -> (Gateway, Site, Route) {
        gateway_at(server, app.local_addr().unwrap().port())
    }

    pub(in crate::server) fn gateway_at(server: &str, port: u16) -> (Gateway, Site, Route) {
        let text = format!("[server]\n{server}\n[[sites]]\nhost = 'shop'\nport = {port}\n");
        let config = crate::config::Config::parse(&text).unwrap();
        let site = config.sites[0].clone();
        let clock = || std::time::SystemTime::now() + Duration::from_secs(10);
        let load = Arc::new(Load::new(2));
        let gateway = Gateway {
            fresh: std::sync::Mutex::default(),
            view: View::new(Arc::new(Live::new(config).unwrap())),
            requests: Requests::new(&load.requests),
            load,
            // Newly written fixtures can be copied without waiting for the disk clock.
            builds: Arc::new(super::super::files::Builds::new(clock)),
            copies: super::super::gzip::Copies::new(clock),
            compressors: Arc::default(),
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

#[cfg(test)]
mod rate_tests;

#[cfg(test)]
mod maintenance;

#[cfg(test)]
pub(super) mod metrics;
