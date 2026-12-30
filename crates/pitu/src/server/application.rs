//! The connections to an application through hyper: open one, lend it to a request, keep it for the
//! next one.

use std::future::Future;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http::header::{self, HeaderValue};
use http::{Method, Request, Response, StatusCode, Version};
use hyper::body::{Body, Incoming};
use hyper::client::conn::http1 as client;
use hyper_util::rt::TokioIo;
use pitu_http::Stage;
use pitu_http::answer::{ends_with_head, one_length};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use super::reply::own;
use super::reported::{Current, Reported};
use super::transfer::{Failure, Transfer, Wait, of_hyper};
use super::upload::Upload;
use super::visitor::Arriving;
use super::{ANSWER_BUFFER, Gateway, Owner, Route, exchange, rest, seconds};
use crate::config::Site;
use crate::failures::{AnswerFault, Reason};
use crate::forwarding::strip_hop_by_hop;
use crate::limits;
use crate::load::Taken;
use crate::pool::Pool;
use crate::proxy::Destination;
use crate::room;
use crate::watch::Watch;

/// An open connection to an application through hyper. It ends when this is dropped.
///
/// The engine alone does not see to that. While an application does not read, the
/// engine waits for the socket and never notices that nobody wants the answer.
pub(super) struct Application {
    sender: client::SendRequest<Upload<Arriving>>,
    /// Tells the socket whose time it is.
    current: Current,
    task: Option<JoinHandle<()>>,
}

/// Wait until all of a request has left hyper, or the connection is closed.
pub(super) async fn all_left<B>(
    sender: &mut client::SendRequest<B>,
    current: &Current,
    transfer: &Transfer,
) {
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
pub(super) struct Lease {
    connection: Application,
    pub(super) route: Route,
    /// Nothing can follow the answer.
    ends: bool,
    transfer: Arc<Transfer>,
    pub(super) gateway: Arc<Gateway>,
    /// See [`rest`].
    rest: Duration,
}

/// Say that a body of unknown length comes in chunks. hyper sends a GET or HEAD without
/// its body otherwise.
pub(super) fn name_chunks<B: Body>(request: &mut Request<B>) {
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
pub(super) fn has_late_body<B>(is_head: bool, response: &Response<B>) -> bool {
    let bodiless = [StatusCode::NO_CONTENT, StatusCode::NOT_MODIFIED];
    let bodiless = is_head || bodiless.contains(&response.status());
    bodiless && !ends_with_head(is_head, response.headers())
}

/// Whether all of a request left hyper, so that its connection can take another one.
pub(super) fn is_sent(transfer: &Transfer, current: &Current) -> bool {
    transfer.progress().stage == Stage::Sent && !current.is_held()
}

/// hyper lets a list of equal lengths pass, and after HEAD anything.
pub(super) fn check_answer<B>(response: &mut Response<B>) -> Result<(), Reason> {
    if one_length(response.headers_mut()).is_err() {
        return Err(Reason::Refused(AnswerFault::Length));
    }
    // The Upgrade header was removed, so nobody asked for this.
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return Err(Reason::Refused(AnswerFault::Upgrade));
    }
    Ok(())
}

impl Lease {
    /// Keep the connection for another request.
    pub(super) fn give_back(self) {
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

impl Gateway {
    /// Send a request to the application of a site with hyper, and wait for the
    /// head of its response.
    pub(super) async fn forward(
        self: &Arc<Self>,
        mut request: Request<Upload<Arriving>>,
        destination: &Destination<'_>,
        many: bool,
        watch: &Watch,
    ) -> Result<(Response<Incoming>, Lease), Failure> {
        let route = Route {
            owner: Owner::of(destination),
            many,
        };
        let is_head = request.method() == Method::HEAD;
        let transfer = Arc::clone(&request.body().transfer);
        name_chunks(&mut request);
        loop {
            let (mut connection, reused) = match self.reuse(destination, &route).await {
                Some(connection) => (connection, true),
                None => (self.connect(destination, many).await?, false),
            };
            connection.current.set(&transfer);
            transfer.moved();
            let sent = connection.sender.try_send_request(request);
            let answer = tokio::select! {
                answer = sent => answer,
                failure = transfer.overdue(destination.limits(), watch) => return Err(failure),
            };
            match answer {
                Ok(mut response) => {
                    check_answer(&mut response).map_err(Failure::Application)?;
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
                        rest: rest(destination.limits()),
                    };
                    return Ok((response, lease));
                }
                Err(mut error) => match error.take_message() {
                    // The application closed an unused connection. hyper gives
                    // the request back only if it did not write any of it.
                    Some(unsent) if reused => request = unsent,
                    Some(_) => return Err(transfer.broken(Reason::Unsent)),
                    None => {
                        let reason = of_hyper(error.error(), connection.current.began());
                        return Err(transfer.broken(reason));
                    }
                },
            }
        }
    }

    /// A connection that an earlier request left behind, if it still works.
    pub(super) async fn reuse(
        &self,
        destination: &Destination<'_>,
        route: &Route,
    ) -> Option<Application> {
        while let Some(mut connection) = self.pools[self.core].take(route) {
            if connection.sender.is_ready() {
                return Some(connection);
            }
            // It becomes ready as soon as hyper has cleaned up.
            let ready = timeout(
                seconds(destination.limits().connect_seconds),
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
    pub(super) async fn open(
        &self,
        destination: &Destination<'_>,
    ) -> Result<(TcpStream, Taken), Failure> {
        let why = |error: &io::Error| (Reason::of_dial(error), limits::passes(error.kind()));
        // Another site can have the port since a reload.
        let gone = || self.is_given_away(destination).then_some(Reason::PortMoved);
        let mut wait = Wait::default();
        self.reach(destination, &mut wait, || dial(destination), why, gone)
            .await
    }

    /// Connect with `dial`, again and again for as long as `why` says that its error passes.
    /// `gone` says after each try why nothing may reach the site this way any more.
    pub(super) async fn reach<T, D: Future<Output = io::Result<T>>>(
        &self,
        destination: &Destination<'_>,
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
            let time = seconds(destination.limits().connect_seconds);
            // Another attempt may not go on for longer than the request may wait.
            let time = wait.left(destination).map_or(time, |left| left.min(time));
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
            if !wait.pause(destination, &self.load.waiting).await {
                return Err(failed(reason));
            }
        }
    }

    /// Whether a reload gave the port of this site to another one in the meantime. A port
    /// that nobody else has is fine, because its application can still finish requests.
    pub(super) fn is_given_away(&self, destination: &Destination<'_>) -> bool {
        let revision = self.view.current();
        let sites = revision.config().sites.iter();
        let port = destination.port();
        let has_port = |other: &&Site| revision.folders().has_port(other, port);
        let mut owners = sites.filter(has_port).peekable();
        owners.peek().is_some() && {
            let id = destination.site.id();
            owners.all(|other| !other.has_id(&id))
        }
    }

    /// Close an unused connection, so that there is room for another one. Returns whether
    /// there was one.
    pub(super) async fn make_room(&self) -> bool {
        // During the wait for the other cores, a request of this one can end.
        self.close_one().await || self.room.ask(self.core).await || self.close_one().await
    }

    /// Close an unused connection that this core can reach. Whoever takes a connection for a
    /// request takes it out of its pool first, so one in use is never closed.
    pub(super) async fn close_one(&self) -> bool {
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
    pub(super) async fn connect(
        &self,
        destination: &Destination<'_>,
        many: bool,
    ) -> Result<Application, Failure> {
        let (stream, place) = self.open(destination).await?;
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
            .map_err(|error| Failure::Application(of_hyper(&error, false)))?;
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

/// Connect to the application once.
pub(super) async fn dial(destination: &Destination<'_>) -> io::Result<TcpStream> {
    let address = destination.upstream().ok_or(ErrorKind::AddrNotAvailable)?;
    let stream = connect(address.into()).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// Connect to an address of this machine, but never to this end of the connection itself.
///
/// # Errors
///
/// Fails when nothing there takes the connection.
pub async fn connect(address: std::net::SocketAddr) -> io::Result<TcpStream> {
    let stream = TcpStream::connect(address).await?;
    // When nothing listens, the system can pick the same port for this end and
    // connect the socket to itself. That would also block the application.
    if stream.local_addr()? == stream.peer_addr()? {
        return Err(ErrorKind::ConnectionRefused.into());
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::{Pin, pin};
    use std::sync::atomic::AtomicUsize;
    use std::task::Context;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::sleep;

    use super::super::gateway::tests::gateway;
    use super::super::transfer::Cut;
    use super::super::upload::tests::{Trickle, upload};
    use super::*;
    use crate::config::ApplicationClient;

    const SECOND: Duration = Duration::from_secs(1);

    async fn kept_application(
        gateway: &Arc<Gateway>,
        owner: Owner,
        own: bool,
    ) -> tokio::io::DuplexStream {
        let (near, app) = tokio::io::duplex(4096);
        if own {
            gateway.keep_test(owner, near);
            return app;
        }
        let current = Current::default();
        let socket = Reported::new(near, current.clone());
        let (sender, connection) = client::handshake(TokioIo::new(socket)).await.unwrap();
        let task = tokio::spawn(async move { connection.await.unwrap() });
        let connection = Application {
            sender,
            current,
            task: Some(task),
        };
        gateway.pools[0].put(Route { owner, many: false }, Instant::now(), connection);
        app
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_releases_other_sites_folders() {
        for client in ["hyper", "pitu-http"] {
            releases(client).await;
        }
    }

    async fn releases(client: &str) {
        use crate::config::Config;
        use crate::files::path::find;
        use crate::live::Live;
        use std::fs;
        use tokio::io::{AsyncBufReadExt, BufReader, duplex};

        let root = crate::maintenance::test_folder();
        let next = root.path().join("next.toml");
        let config = |release: u8| {
            let public = root.path().join(release.to_string());
            fs::create_dir(&public).unwrap();
            format!(
                "[server]\napplication_client='{client}'\n\
                 [networks]\nfront=['192.0.2.1']\n\
                 [[sites]]\nhost='example.com'\nport=8001\n\
                 trusted_proxies={{from=['front'],header='x-forwarded-for'}}\n\
                 response={{immutable=['/build'],hsts_seconds=1234}}\n\
                 [[sites.paths]]\nprefix='/build'\nport=8003\n\
                 [[sites]]\nhost='other.example.com'\nport=8002\npublic={public:?}\n"
            )
        };
        let live = Arc::new(
            Live::new(Config::parse(&config(0)).unwrap())
                .unwrap()
                .with_metrics(1),
        );
        let (gateway, origin) = crate::server::gateway::metrics::gateway(&live, 0);
        let owner = Owner {
            site: "example.com".into(),
            port: 8003,
        };
        let mut app = kept_application(&gateway, owner, client == "pitu-http").await;
        let (mut client, socket) = duplex(4096);
        let (_tx, stopping) = tokio::sync::watch::channel(false);
        let server = gateway.http1(socket, &origin, stopping);
        let visit = async {
            let request = b"GET /build/app-BkX3f9aZ.js HTTP/1.1\r\nHost: example.com\r\n\
                X-Forwarded-For: 192.0.2.2\r\nX-Forwarded-Proto: https\r\nConnection: close\r\n\r\n";
            client.write_all(request).await.unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).await.unwrap();
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            assert!(reply.contains(crate::response::FOREVER), "{reply}");
            assert!(
                reply.contains("strict-transport-security: max-age=1234"),
                "{reply}"
            );
        };
        let wait = async {
            let mut request = BufReader::new(&mut app).lines();
            let first = request.next_line().await.unwrap().unwrap();
            assert!(first.starts_with("GET "), "{first}");
            while !request.next_line().await.unwrap().unwrap().is_empty() {}
            let folder = || {
                let now = live.current();
                assert!(now.folders().problems().is_empty());
                let site = now.folders().of(&now.config().sites[1]).unwrap();
                Arc::downgrade(site.holding(&find("/a.js", false).unwrap()).unwrap())
            };
            let old = Arc::downgrade(&live.current());
            let mut folders = vec![folder()];
            let mut counts = vec![];
            for release in 1..=4 {
                fs::write(&next, config(release)).unwrap();
                live.reload(&next).unwrap();
                folders.push(folder());
                counts.push(folders.iter().filter(|f| f.strong_count() > 0).count());
            }
            let held = old.strong_count();
            // A file lookup that still uses a folder must survive the next reload.
            let lookup = folder().upgrade().unwrap();
            // Change the waiting site's own policy only after the four measurements.
            fs::write(&next, "[[sites]]\nhost='example.com'\nport=8001\n").unwrap();
            live.reload(&next).unwrap();
            assert_eq!(folders[4].strong_count(), 1);
            drop(lookup);
            assert_eq!(folders[4].strong_count(), 0);
            app.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
            (counts, held, folders)
        };
        let exchange = async { tokio::join!(server, visit, wait) };
        let ((), (), (counts, held, folders)) = timeout(SECOND, exchange).await.unwrap();
        assert_eq!(live.metrics("example.com").unwrap().requests(), 1);
        assert!(folders.iter().all(|f| f.strong_count() == 0));
        assert_eq!(counts, [1; 4], "owners of the old revision: {held}");
        assert_eq!(held, 0);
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
            let failure = gateway
                .reach(&Destination::from(&site), &mut waits, dial, why, || None)
                .await;
            assert!(matches!(
                failure.unwrap_err(),
                Failure::Application(Reason::NotAccepted)
            ));
            assert_eq!(attempts.load(Ordering::Relaxed), refusals + 1);
            assert_eq!(start.elapsed().as_secs(), expected, "{wait} {refusals}");
        }
    }

    fn is_pending(future: Pin<&mut impl Future>) -> bool {
        let mut context = Context::from_waker(std::task::Waker::noop());
        future.poll(&mut context).is_pending()
    }

    #[tokio::test]
    async fn a_connection_that_comes_back_during_the_wait_makes_room() {
        let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (gateway, site, route) = gateway("", &app);
        let used = gateway
            .connect(&Destination::from(&site), false)
            .await
            .unwrap();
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
            let unused = gateway
                .connect(&Destination::from(&site), false)
                .await
                .unwrap();
            gateway.pools[0].put(route.clone(), Instant::now(), unused);
            let destination = Destination::from(&site);
            let mut connecting = pin!(gateway.connect(&destination, false));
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

#[cfg(test)]
mod empty;
