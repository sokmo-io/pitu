//! Requests to an application through [`pitu_http`], unless `application_client`
//! asks for hyper.
//!
//! The task that serves the client does all the work. Only an application that
//! answers before it has the whole request gets a task of its own, because then
//! both directions have to go on, whatever the client takes.

use std::cell::RefCell;
use std::future::poll_fn;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use http::{Request, Response, StatusCode, Version};
use http_body_util::{Either, Empty, Full};
use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper::ext::ReasonPhrase;
use pitu_http::answer::Reason;
use pitu_http::{Connection, Error, Idle, Refusal, Stage};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::transfer::Reservation;
use super::tunnel::Tunnel;
use super::{Answer, Arriving, Failure, Gateway, IDLE_CHECK, IDLE_LIMIT, Owner, Transfer};
use super::{BoxError, Upload, amount, overdue, rest, seconds};
use crate::config::ApplicationClient;
use crate::failures::{AnswerFault, Reason as Why};
use crate::forwarding::{name_websocket, strip_hop_by_hop};
use crate::live::Revision;
use crate::load::{Load, Taken};
use crate::proxy::Destination;
use crate::room::Room;
use crate::watch::{Alarm, Watch};

type Outgoing = Either<Empty<Bytes>, Upload<Arriving>>;
type Exchange = pitu_http::Exchange<Socket, Outgoing>;

#[cfg(not(test))]
type Transport = tokio::net::TcpStream;
/// The same pool can lend an in-memory connection to a gateway test.
#[cfg(test)]
type Transport = Box<dyn crate::watch::ClientSocket + Send + Sync>;

thread_local! {
    /// The unused connections of this core, by the application. A task looks after
    /// them for as long as there are any.
    static UNUSED: RefCell<Option<Idle<Owner, Socket>>> = const { RefCell::new(None) };
}

/// Up to this many client connections for each core, the requests over HTTP/1.1 let
/// each other go first. With more, the application does not sleep, and a request that
/// waits for hundreds of others has left the cache of the processor before its turn.
const FEW_CLIENTS: usize = 128;

/// Every core may keep this many unused connections, also where `max_connections` is
/// lower than that for each core.
const FEW: usize = 4;

/// A socket to an application that is counted for as long as it is open.
#[derive(Debug)]
pub(super) struct Socket<S = Transport> {
    stream: S,
    _place: Taken,
    // Keep the request size test at least as strict as with a real socket.
    #[cfg(test)]
    _padding: [u8; size_of::<tokio::net::TcpStream>() - size_of::<Transport>()],
}

impl<S> Socket<S> {
    pub(super) fn new(stream: S, place: Taken) -> Self {
        Self {
            stream,
            _place: place,
            #[cfg(test)]
            _padding: Default::default(),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Socket<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Socket<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, parts)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Gateway {
    /// Send a request to the application of a site and wait for the head of its
    /// response. `agreed` is there if the client asks for a WebSocket.
    ///
    /// An `async fn` would keep the request twice: as it came, and as it is now.
    pub(super) fn exchange(
        self: &Arc<Self>,
        mut request: Request<Outgoing>,
        destination: &Destination<'_>,
        facts: &super::Facts<'_>,
        watch: &Watch,
        reservation: &mut Reservation,
    ) -> impl Future<Output = Result<Response<Answer>, Failure>> {
        let agreed = facts.agreed;
        if agreed.is_some() {
            name_websocket(request.headers_mut());
        }
        // Over HTTP/2 the requests of a connection are together already.
        let few = FEW_CLIENTS * self.load.cores.len();
        let settings = super::settings(facts.many, facts.tells_room);
        let takes_turns = !facts.many && self.load.connections.count() <= few;
        let owner = Owner::of(destination);
        async move {
            let (mut exchange, head) = loop {
                let (connection, reused) = match with_unused(|pool| pool.take(&owner)).flatten() {
                    Some(connection) => (connection, true),
                    // On the heap, because few requests need a new one.
                    None => (Box::pin(self.dial(destination)).await?, false),
                };
                let since = Instant::now();
                let transfer = reservation.transfer();
                if let Some(transfer) = transfer {
                    transfer.moved();
                }
                let exchange = connection.send(request, settings);
                // On the heap, because every future on the way would keep room for it.
                let mut exchange =
                    Box::new(exchange.map_err(|error| reservation.broken(http_failure(&error)))?);
                if takes_turns {
                    others_first().await;
                }
                let head = wait_for_head(&mut exchange, transfer, since, destination, watch);
                match head.await? {
                    Ok(head) => break (exchange, head),
                    // The application closed an unused connection. Nothing of the
                    // request left, or this would not give it back.
                    Err(error) => match exchange.into_request().filter(|_| reused) {
                        Some(unsent) => request = unsent,
                        None => return Err(reservation.broken(http_failure(&error))),
                    },
                }
            };

            if takes_turns {
                others_first().await;
            }
            let mut response = head;
            strip_hop_by_hop(response.headers_mut());
            *response.version_mut() = Version::HTTP_11;
            reason_phrase(&mut response);
            if response.status() == StatusCode::SWITCHING_PROTOCOLS {
                // `exchange` refuses this answer if nobody asked for it.
                let (Some(agreed), Some((socket, unread))) = (agreed, exchange.into_tunnel())
                else {
                    return Err(Failure::Application(Why::Refused(AnswerFault::Upgrade)));
                };
                name_websocket(response.headers_mut());
                let idle = seconds(destination.limits().stream_idle_seconds);
                let tunnel = Box::new(Tunnel::new(socket, unread, idle, reservation.share()));
                *agreed.lock().unwrap_or_else(PoisonError::into_inner) = Some(tunnel);
                return Ok(response.map(|()| self.empty_answer(&owner)));
            }
            if exchange.stage() == Stage::Sent {
                let gateway = Arc::clone(self);
                return Ok(response.map(|()| {
                    Answer::Own(Own {
                        exchange,
                        gateway,
                        owner,
                    })
                }));
            }
            let transfer = reservation.share();
            let announced = exchange.size_hint();
            let rest = rest(destination.limits());
            if exchange.is_end_stream() {
                tokio::spawn(async move { finish(&mut exchange, &transfer, rest).await });
                return Ok(response.map(|()| self.empty_answer(&owner)));
            }
            let origin = Box::new((Arc::clone(self), owner));
            let (parts, next) = mpsc::channel(1);
            tokio::spawn(both_ways(exchange, transfer, rest, parts));
            Ok(response.map(|()| {
                Answer::Early(EarlyAnswer {
                    next,
                    size: announced,
                    origin,
                })
            }))
        }
    }

    /// A WebSocket handshake or an empty early answer has no body left to remember
    /// the application.
    fn empty_answer(&self, owner: &Owner) -> Answer {
        self.answered(owner);
        Answer::Text(Full::default())
    }

    #[cfg(test)]
    pub(super) fn keep_test(self: &Arc<Self>, owner: Owner, stream: tokio::io::DuplexStream) {
        let place = self.load.upstreams.take(10).unwrap();
        self.keep(owner, Connection::new(Socket::new(Box::new(stream), place)));
    }

    /// Open a connection to the application.
    async fn dial(&self, destination: &Destination<'_>) -> Result<Connection<Socket>, Failure> {
        let (stream, place) = self.open(destination).await?;
        #[cfg(test)]
        let stream: Transport = Box::new(stream);
        Ok(Connection::new(Socket::new(stream, place)))
    }

    /// Keep a connection for the next request on this core.
    fn keep(self: &Arc<Self>, owner: Owner, connection: Connection<Socket>) {
        let most = amount(self.view.current().server().connections());
        // Other cores have so many that all together are too many. They close some
        // at their next check.
        if self.load.applications() > most {
            return;
        }
        let share = (most / self.load.cores.len()).max(FEW);
        let first = UNUSED.try_with(|unused| {
            let mut unused = unused.borrow_mut();
            let first = unused.is_none();
            let unused = unused.get_or_insert_with(|| Idle::new(share));
            unused.limit(share);
            unused.put(owner, Instant::now(), connection);
            first
        });
        if first == Ok(true) {
            self.room.keeps(self.core);
            let tidying = Tidying {
                room: Arc::clone(&self.room),
                core: self.core,
            };
            tokio::spawn(Arc::clone(self).tidy(tidying));
        }
    }

    /// Close unused connections that nobody needs, until there are none.
    async fn tidy(self: Arc<Self>, _tidying: Tidying) {
        let mut next = Instant::now() + IDLE_CHECK;
        loop {
            tokio::select! {
                () = sleep_until(next) => next = Instant::now() + IDLE_CHECK,
                () = self.room.called(self.core) => {
                    let has_one = || with_unused(|unused| !unused.is_empty()) == Some(true);
                    let close = || {
                        close_unused();
                    };
                    if self.room.answer(self.core, has_one, close).await {
                        continue;
                    }
                    // Nothing on this core ran since then, so nothing was kept. The next one
                    // starts another task.
                    return;
                }
            }
            let revision = self.view.current();
            let left = with_unused(|unused| {
                tidy_unused(unused, &revision, &self.load);
                unused.len()
            });
            if left.unwrap_or(0) == 0 {
                return;
            }
        }
    }
}

fn reason_phrase(response: &mut Response<()>) {
    if let Some(reason) = response.extensions_mut().remove::<Reason>() {
        // Both allow the same characters.
        if let Ok(reason) = ReasonPhrase::try_from(reason.as_bytes()) {
            response.extensions_mut().insert(reason);
        }
    }
}

fn wait_for_head(
    exchange: &mut Exchange,
    transfer: Option<&Transfer>,
    mut since: Instant,
    destination: &Destination<'_>,
    watch: &Watch,
) -> impl Future<Output = Result<Result<Response<()>, Error>, Failure>> {
    let mut alarm = Alarm::default();
    poll_fn(move |cx| {
        let head = if let Some(transfer) = transfer {
            advance(exchange, transfer, cx, Exchange::poll_head)
        } else {
            let sent = exchange.sent_bytes();
            let head = exchange.poll_head(cx);
            if exchange.sent_bytes() != sent {
                since = Instant::now();
            }
            head
        };
        if let Poll::Ready(head) = head {
            return Poll::Ready(Ok(head));
        }
        let (limit, failure) = overdue(exchange.stage(), destination.limits());
        let last = transfer.map_or(since, |t| t.progress().since);
        ready!(alarm.poll(cx, last + limit));
        Poll::Ready(Err(transfer.map_or(failure, |t| t.blame(failure, watch))))
    })
}

fn tidy_unused<S: AsyncRead + Unpin>(
    unused: &mut Idle<Owner, S>,
    revision: &Revision,
    load: &Load,
) {
    let server = revision.server();
    let own = server.application_client == ApplicationClient::PituHttp;
    let now = Instant::now();
    unused.tidy(now.checked_sub(IDLE_LIMIT).unwrap_or(now), |owner| {
        own && revision.has_port(&owner.site, owner.port)
    });
    let most = amount(server.connections());
    // Another core can make room too, so check the shared count after each close.
    unused.evict_while(|_| load.applications() > most);
}

/// FastCGI uses the same errors for a different protocol.
pub(super) fn http_failure(error: &Error) -> Why {
    match why(error) {
        Why::InvalidAnswer => Why::Refused(AnswerFault::NotHttp),
        reason => reason,
    }
}

/// Why an exchange got no answer from an application.
pub(super) fn why(error: &Error) -> Why {
    match error {
        Error::Refused(Refusal::HeadTooLarge | Refusal::TooManyHeaders) => {
            Why::Refused(AnswerFault::Head)
        }
        Error::Refused(Refusal::Length | Refusal::TwoFramings) => Why::Refused(AnswerFault::Length),
        Error::Cut | Error::Refused(Refusal::HeadEnd) => Why::Refused(AnswerFault::Incomplete),
        Error::Refused(Refusal::Upgrade) => Why::Refused(AnswerFault::Upgrade),
        Error::Refused(_) => Why::InvalidAnswer,
        Error::Unsent => Why::Unsent,
        Error::Closed | Error::Io(_) => Why::Closed,
        _ => Why::NotSent,
    }
}

fn with_unused<T>(act: impl FnOnce(&mut Idle<Owner, Socket>) -> T) -> Option<T> {
    let act = |unused: &RefCell<Option<_>>| unused.borrow_mut().as_mut().map(act);
    UNUSED.try_with(act).ok().flatten()
}

/// Close the connection of this core that was not used for the longest time. Returns
/// whether there was one.
pub(super) fn close_unused() -> bool {
    with_unused(Idle::evict).unwrap_or(false)
}

/// Belongs to the task that looks after the unused connections. When that ends, also
/// because its core stops, there are none any more.
struct Tidying {
    room: Arc<Room>,
    core: usize,
}

impl Drop for Tidying {
    fn drop(&mut self) {
        let _ = UNUSED.try_with(RefCell::take);
        self.room.leaves(self.core);
    }
}

/// The body of an answer that came after the whole request was sent.
pub(super) struct Own {
    exchange: Box<Exchange>,
    gateway: Arc<Gateway>,
    owner: Owner,
}

impl Own {
    /// Whose answer this is.
    pub(super) fn origin(&self) -> (&Gateway, &Owner) {
        (&self.gateway, &self.owner)
    }

    /// Read at most this many bytes at once.
    pub(super) fn limit_parts(&mut self, bytes: usize) {
        self.exchange.limit_parts(bytes);
    }

    /// Keep the connection for another request, if it is still good.
    pub(super) fn give_back(self) {
        if let Some(connection) = self.exchange.into_connection() {
            self.gateway.keep(self.owner, connection);
        }
    }
}

impl Body for Own {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        Pin::new(&mut *self.exchange).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.exchange.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.exchange.size_hint()
    }
}

/// The body of an answer that came while the request was still on its way.
pub(super) struct EarlyAnswer {
    next: mpsc::Receiver<Result<Bytes, Error>>,
    /// What is left, as far as the application announced it.
    size: SizeHint,
    /// On the heap, or every other answer would have room for it.
    origin: Box<(Arc<Gateway>, Owner)>,
}

impl EarlyAnswer {
    /// Whose answer this is.
    pub(super) fn origin(&self) -> (&Gateway, &Owner) {
        let (gateway, owner) = &*self.origin;
        (gateway, owner)
    }
}

impl Body for EarlyAnswer {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let part = ready!(self.next.poll_recv(cx));
        if let (Some(Ok(part)), Some(left)) = (&part, self.size.exact()) {
            let part = u64::try_from(part.len()).unwrap_or(u64::MAX);
            self.size.set_exact(left.saturating_sub(part));
        }
        Poll::Ready(part.map(|part| part.map(Frame::data)))
    }

    fn is_end_stream(&self) -> bool {
        self.size.exact() == Some(0)
    }

    fn size_hint(&self) -> SizeHint {
        self.size
    }
}

/// Let the other tasks go first that are ready now.
///
/// Each write can wake the application or a client on another processor, which costs
/// more than a turn. When the requests that arrived together are prepared first,
/// their writes follow each other closely, and one wake-up serves several of them.
/// `tokio::task::yield_now` also asks the kernel for news first, which takes longer.
async fn others_first() {
    let mut is_next = false;
    poll_fn(|cx| {
        if is_next {
            return Poll::Ready(());
        }
        is_next = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// Send the rest of a request, and hand over the answer as fast as the client takes
/// it. An application may wait for the one before it goes on with the other.
///
/// An error drops the exchange, which closes the connection. So does a client that
/// left before the end of the answer.
async fn both_ways(
    mut exchange: Box<Exchange>,
    transfer: Arc<Transfer>,
    rest: Duration,
    parts: mpsc::Sender<Result<Bytes, Error>>,
) {
    while !exchange.is_end_stream() {
        let uploading = exchange.stage() != Stage::Sent;
        let upload = poll_fn(|cx| {
            advance(&mut *exchange, &transfer, cx, |exchange, cx| {
                exchange.poll_upload(cx)
            })
        });
        let place = tokio::select! {
            place = parts.reserve() => place,
            sent = upload, if uploading => {
                let Err(error) = sent else { continue };
                drop(exchange);
                let _ = parts.send(Err(error)).await;
                return;
            }
        };
        let Ok(place) = place else { return };
        let data = poll_fn(|cx| {
            advance(&mut *exchange, &transfer, cx, |exchange, cx| {
                exchange.poll_data(cx)
            })
        });
        let part = tokio::select! {
            part = data => part,
            () = parts.closed() => return,
        };
        match part {
            Some(Ok(part)) => place.send(Ok(part)),
            Some(Err(error)) => return place.send(Err(error)),
            None => break,
        }
    }
    drop(parts);
    finish(&mut exchange, &transfer, rest).await;
}

/// A request on its way, over HTTP or FastCGI.
pub(super) trait Way {
    fn stage(&self) -> Stage;
    fn sent_bytes(&self) -> u64;
}

impl<S, B> Way for pitu_http::Exchange<S, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error = BoxError> + Unpin,
{
    fn stage(&self) -> Stage {
        self.stage()
    }

    fn sent_bytes(&self) -> u64 {
        self.sent_bytes()
    }
}

impl<S, B> Way for pitu_http::fastcgi::Exchange<S, B>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error = BoxError> + Unpin,
{
    fn stage(&self) -> Stage {
        self.stage()
    }

    fn sent_bytes(&self) -> u64 {
        self.sent_bytes()
    }
}

/// Poll an exchange. It can ask the body for more while it still has bytes, and then
/// the application may not take them. That time is not the client's.
pub(super) fn advance<E: Way, T>(
    exchange: &mut E,
    transfer: &Transfer,
    cx: &mut Context<'_>,
    poll: impl FnOnce(&mut E, &mut Context<'_>) -> Poll<T>,
) -> Poll<T> {
    let sent = exchange.sent_bytes();
    let polled = poll(exchange, cx);
    if exchange.stage() == Stage::Sending {
        transfer.held();
    }
    // One part can take many writes, and each one is progress, whoever has to act next. The time
    // of the visitor or of the answer begins with the last one.
    if exchange.sent_bytes() != sent {
        transfer.took();
    }
    polled
}

/// Let the application read the rest of a request that it answered already, for as
/// long as it takes some of it every `rest`.
pub(super) async fn finish<S, B>(
    exchange: &mut pitu_http::Exchange<S, B>,
    transfer: &Transfer,
    rest: Duration,
) where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body<Data = Bytes, Error = BoxError> + Unpin,
{
    let answered = Instant::now();
    let mut alarm = Alarm::default();
    poll_fn(|cx| {
        let sent = advance(exchange, transfer, cx, |exchange, cx| {
            exchange.poll_upload(cx)
        });
        if sent.is_ready() {
            return Poll::Ready(());
        }
        // While the client is slow, the alarm of its upload wakes this task.
        let Some(deadline) = transfer.rest_ends(answered, rest) else {
            return Poll::Pending;
        };
        alarm.poll(cx, deadline)
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, channel};
    use std::task::Waker;

    use tokio::net::TcpListener;

    use super::super::gateway::tests::{gateway, gateway_at};
    use super::*;
    use crate::config::Config;
    use crate::drops::Pending;
    use crate::failures::Writer;
    use crate::live::Live;
    use crate::server::Log;
    use crate::server::reply::{Reading, Reply};

    #[tokio::test(start_paused = true)]
    async fn tidy_unused_checks_the_site_and_port_before_lowering_the_count() {
        let text = "[server]\nmax_connections = 3\n\
                    [[sites]]\nhost = 'Shop.example.com'\nport = 8001\n\
                    [[sites]]\nid = 'blog'\nhost = 'blog.example.com'\nport = 8002";
        let shop = "shop.example.com";
        for client in [ApplicationClient::PituHttp, ApplicationClient::Hyper] {
            let mut config = Config::parse(text).unwrap();
            config.server.application_client = client;
            let revision = Live::new(config).unwrap().current();
            let load = Load::new(2);
            // One connection on the other core still counts.
            let _busy = load.upstreams.take(10).unwrap();
            let mut idle = Idle::new(10);
            let owner = |site: &str, port| Owner {
                site: site.into(),
                port,
            };
            let mut peers = Vec::new();
            for (site, port) in [
                (shop, 8001),
                ("blog", 8002),
                (shop, 8001),
                (shop, 8001),
                ("gone", 8002),
                ("blog", 8001),
                (shop, 8003),
            ] {
                let (near, far) = tokio::io::duplex(1);
                peers.push(far);
                let socket = Socket::new(near, load.upstreams.take(10).unwrap());
                idle.put(owner(site, port), Instant::now(), Connection::new(socket));
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            tidy_unused(&mut idle, &revision, &load);
            if client == ApplicationClient::PituHttp {
                assert_eq!(load.applications(), 3);
                for _ in 0..2 {
                    assert!(idle.take(&owner(shop, 8001)).is_some());
                }
            }
            assert!(idle.is_empty());
            assert_eq!(load.applications(), 1);
        }
    }

    #[test]
    #[ignore = "prints local timings for issue 141"]
    fn time_to_tidy_unused_connections() {
        use std::fmt::Write;

        for sites in [20, 400, 2_000] {
            let mut text = String::new();
            for n in 0..sites {
                writeln!(
                    text,
                    "[[sites]]\nhost = 's{n}.example.com'\nport = {}",
                    8000 + n
                )
                .unwrap();
            }
            let cases = [(20, 20), (sites, sites), (sites, sites / 2)];
            for &(connections, keep) in &cases[usize::from(sites == 20)..] {
                let mut config = Config::parse(&text).unwrap();
                config.server.max_connections = Some(u32::try_from(keep).unwrap());
                let revision = Live::new(config).unwrap().current();
                let mut samples = [Duration::ZERO; 31];
                for sample in &mut samples {
                    let load = Load::new(1);
                    let mut idle = Idle::new(connections);
                    let mut peers = Vec::new();
                    for site in revision.config().sites.iter().take(connections) {
                        let (near, far) = tokio::io::duplex(1);
                        peers.push(far);
                        let place = load.upstreams.take(connections).unwrap();
                        let socket = Socket::new(near, place);
                        idle.put(Owner::new(site), Instant::now(), Connection::new(socket));
                    }
                    let start = std::time::Instant::now();
                    tidy_unused(&mut idle, &revision, &load);
                    *sample = start.elapsed();
                    assert_eq!((idle.len(), load.applications()), (keep, keep));
                }
                samples.sort_unstable();
                println!(
                    "{sites} sites, {connections} to {keep} connections: {:?}",
                    samples[15]
                );
            }
        }
    }

    /// The application sent its whole answer before the upload ended.
    fn answer(gateway: &Arc<Gateway>, owner: &Owner) {
        let (_, next) = mpsc::channel(1);
        let body = Answer::Early(EarlyAnswer {
            next,
            size: SizeHint::with_exact(0),
            origin: Box::new((Arc::clone(gateway), owner.clone())),
        });
        drop(Reply {
            guard: None,
            body,
            reading: Reading::Open,
            under_way: false,
            error: None,
            lease: None,
            watch: Arc::new(Watch::new(gateway.view.current().server())),
            is_refusal: false,
            transfer: None,
            _place: None,
            pending: Pending::default(),
        });
    }

    pub(super) fn reporting() -> (Arc<Gateway>, Owner, Writer, Receiver<String>) {
        let (send, receive) = channel();
        let writer = Writer::start(move |line| send.send(line.to_owned()).unwrap()).unwrap();
        let (mut gateway, _, route) = gateway_at("", 8001);
        gateway.log = Log::new(Some(writer.failures()));
        (Arc::new(gateway), route.owner, writer, receive)
    }

    #[tokio::test]
    async fn the_first_complete_answer_after_a_failure_has_one_line() {
        let (gateway, owner, writer, receive) = reporting();
        answer(&gateway, &owner);
        gateway.application_failed(&owner, Why::NotListening);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        answer(&gateway, &owner);
                    }
                });
            }
        });
        writer.finish().await;
        let lines: Vec<_> = receive.try_iter().collect();
        let text: Vec<_> = lines
            .iter()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(
            text,
            [
                "Site shop: the application does not listen on port 8001 (502)",
                "Site shop: the application on port 8001 answers again",
            ]
        );
    }

    #[tokio::test]
    async fn only_a_site_that_kept_its_port_reports_a_recovery() {
        let path = std::env::temp_dir().join(format!("pitu-recovery-{}.toml", std::process::id()));
        for (id, port, expected) in [("shop", 8001, 1), ("shop", 8002, 0), ("blog", 8001, 0)] {
            let (gateway, ref owner, writer, receive) = reporting();
            gateway.application_failed(owner, Why::NoAnswer);
            let reload = |id: &str, port: u16| {
                let config =
                    format!("[[sites]]\nid = '{id}'\nhost = 'example.com'\nport = {port}\n");
                std::fs::write(&path, config).unwrap();
                gateway.view.live().reload(&path).unwrap();
            };
            reload(id, port);
            answer(&gateway, owner);
            reload("shop", 8001);
            answer(&gateway, owner);
            writer.finish().await;
            let lines: Vec<_> = receive.try_iter().collect();
            assert_eq!(
                lines
                    .iter()
                    .filter(|line| line.ends_with("answers again"))
                    .count(),
                expected,
                "{id} {port}: {lines:?}"
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn tasks_that_are_ready_go_first() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&order);
        tokio::spawn(async move { seen.lock().unwrap().push("other") });
        others_first().await;
        assert_eq!(*order.lock().unwrap(), ["other"]);
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_waits_for_a_core_that_closed_all() {
        let (room, start) = (Arc::new(Room::new(2)), Instant::now());
        room.keeps(1);
        let tidying = Tidying {
            room: Arc::clone(&room),
            core: 1,
        };
        drop(tidying);
        assert!(!room.ask(0).await);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_core_without_unused_connections_is_asked_once() {
        // The last one is closed for the other core, or a request takes it.
        for is_taken in [false, true] {
            let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (gateway, site, _) = gateway("", &app);
            let gateway = Arc::new(gateway);
            let mut connections = Vec::new();
            for _ in 0..2 {
                connections.push(gateway.dial(&Destination::from(&site)).await.ok().unwrap());
            }
            tokio::time::pause();
            // It is asked again when it has another one.
            for connection in connections {
                let start = Instant::now();
                gateway.keep(Owner::new(&site), connection);
                let used = is_taken.then(|| {
                    let taken = with_unused(|unused| unused.take(&Owner::new(&site)));
                    taken.flatten().unwrap()
                });
                assert_eq!(gateway.room.ask(1).await, !is_taken);
                // It is busy now, so nothing else runs before the next request is told.
                let mut next = pin!(gateway.room.ask(1));
                let told = next.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                assert_eq!(told, Poll::Ready(false), "{is_taken}");
                assert_eq!(start.elapsed(), Duration::ZERO);
                drop(used);
            }
            tokio::time::resume();
        }
    }
}

#[cfg(test)]
mod metrics {
    use super::*;
    use crate::drops::Pending;
    use crate::metrics::{End, SiteMetrics};
    use crate::server::Reply;
    use crate::server::gateway::tests::gateway_at;
    use crate::server::observation::Guard;
    use crate::server::transfer::Cut;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn failure_reasons_exclude_upload_errors() {
        let (gateway, owner, writer, receive) = super::tests::reporting();
        for error in [Error::Upload("private".into()), Error::UploadLength] {
            let (parts, next) = mpsc::channel(1);
            parts.try_send(Err(error)).unwrap();
            let body = Answer::Early(EarlyAnswer {
                next,
                size: SizeHint::default(),
                origin: Box::new((Arc::clone(&gateway), owner.clone())),
            });
            let mut reply = Reply::new(
                body,
                gateway.watch(),
                Reservation::Direct(None),
                Pending::default(),
                None,
                false,
                None,
            );
            assert!(reply.frame().await.unwrap().is_err());
        }
        writer.finish().await;
        assert_eq!(receive.try_iter().collect::<Vec<_>>(), Vec::<String>::new());
    }

    #[tokio::test(start_paused = true)]
    async fn an_early_answer_can_break_on_either_side() {
        let (gateway, _, route) = gateway_at("", 8001);
        let gateway = Arc::new(gateway);
        let upload = || Error::Upload("upload".into());
        for (error, cut, end) in [
            (Error::Cut, None, End::Application),
            (
                Error::Io(io::ErrorKind::ConnectionReset.into()),
                None,
                End::Application,
            ),
            (upload(), None, End::Unknown),
            (Error::UploadLength, None, End::Unknown),
            (upload(), Some(Cut::Unreadable), End::Unknown),
            (upload(), Some(Cut::TooLarge), End::Limit),
            (upload(), Some(Cut::TooSlow), End::Limit),
            (Error::Cut, Some(Cut::TooSlow), End::Unknown),
        ] {
            let (parts, next) = mpsc::channel(1);
            parts.try_send(Err(error)).unwrap();
            let body = Answer::Early(EarlyAnswer {
                next,
                size: SizeHint::default(),
                origin: Box::new((Arc::clone(&gateway), route.owner.clone())),
            });
            let response = Response::new(body);
            let row = Arc::new(SiteMetrics::default());
            let watch = gateway.watch();
            let transfer = Arc::new(Transfer::new(None));
            if let Some(cut) = cut {
                transfer.cut.set(cut).unwrap();
            }
            let guard = Guard::new(Arc::clone(&row), Instant::now(), &watch);
            let guard = Box::new(guard).handoff(&response, false);
            let mut reply = Reply::new(
                response.into_body(),
                watch,
                Reservation::Shared(transfer),
                Pending::default(),
                None,
                false,
                guard,
            );
            assert!(reply.frame().await.unwrap().is_err());
            drop(reply);
            assert_eq!(row.answers(end), 1);
            assert_eq!(row.requests(), 1);
        }
    }
}
