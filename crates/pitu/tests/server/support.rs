//! A small HTTP/1.1 client, application and proxy for the tests.
//!
//! [`secure`](crate::secure) adds TLS to the client.

use std::cell::Cell;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pitu::certificates::Folder;
use pitu::config::{Config, VisitorEngine};
use pitu::disk::Disk;
use pitu::failures::{Failures, Reason, Writer};
use pitu::live::Live;
use pitu::load::Load;
use pitu::server::{Listeners, Server};
use pitu::uploads::Store;
use tokio::sync::oneshot;

use crate::counted::counted;

/// Whether requests reach the applications through `pitu-http` and not hyper. Each
/// test runs in four programs, one for each pair of engines, and asks for this only
/// where the two differ on purpose.
pub fn is_own() -> bool {
    !env!("CARGO_CRATE_NAME").ends_with("_hyper")
}

/// The same for the engine that reads visitors.
pub fn is_own_visitor() -> bool {
    visitor_engine() == VisitorEngine::PituHttp
}

pub fn visitor_engine() -> VisitorEngine {
    if env!("CARGO_CRATE_NAME").starts_with("server_visitor") {
        VisitorEngine::PituHttp
    } else {
        VisitorEngine::Hyper
    }
}

/// A configuration with the engines that this program tests.
pub fn with_engines(config: &str) -> String {
    let table = "[server]\n";
    let mut other = table.to_owned();
    if !is_own() {
        other += "application_client = 'hyper'\n";
    }
    other += match visitor_engine() {
        VisitorEngine::Hyper => "visitor_engine = 'hyper'\n",
        VisitorEngine::PituHttp => "visitor_engine = 'pitu-http'\n",
    };
    if config.contains(table) {
        return config.replacen(table, &other, 1);
    }
    // At the end, so that positions in errors stay the same.
    format!("{config}\n{other}")
}

/// A place for a file that neither another program nor another test uses.
pub fn file(name: &str) -> PathBuf {
    // A thread has the name of its test. With one thread for all tests, they take turns.
    let test = thread::current()
        .name()
        .unwrap_or("other")
        .replace("::", "-");
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let folder = folder.join(env!("CARGO_CRATE_NAME")).join(test);
    fs::create_dir_all(&folder).unwrap();
    folder.join(name)
}

#[test]
fn two_tests_never_share_a_file() {
    let file_of = |test: &str| {
        let thread = thread::Builder::new().name(test.to_owned());
        thread.spawn(|| file("a.toml")).unwrap().join().unwrap()
    };
    assert_ne!(file_of("one::test"), file_of("other::test"));
}

/// Write a configuration for a reload.
pub fn write_config(path: &Path, config: &str) {
    fs::write(path, with_engines(config)).unwrap();
}

/// The server under test uses more than one core, whatever this machine has.
pub const CORES: usize = 2;

/// Long enough for a busy machine. Only a failing test waits for it.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// Something that ends in a socket.
pub trait Socket: Read + Write {
    fn tcp(&self) -> &TcpStream;
}

impl Socket for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

/// One end of a connection.
pub struct Wire<S = TcpStream>(BufReader<S>);

/// macOS refuses an option when the other end has left. Reading tells that as well, so
/// only the connection ends, and not the thread that accepts the others.
fn set(option: io::Result<()>) {
    match option {
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
        result => result.unwrap(),
    }
}

impl From<TcpStream> for Wire {
    fn from(stream: TcpStream) -> Self {
        Self::new(stream)
    }
}

impl Wire {
    pub fn open(address: SocketAddr) -> Self {
        Self::new(TcpStream::connect(address).unwrap())
    }

    pub fn accept(listener: &TcpListener) -> Self {
        Self::new(listener.accept().unwrap().0)
    }
}

impl<S: Socket> Wire<S> {
    pub fn new(stream: S) -> Self {
        set(stream.tcp().set_nodelay(true));
        set(stream.tcp().set_read_timeout(Some(PATIENCE)));
        Self(BufReader::new(stream))
    }

    pub fn socket(&self) -> &S {
        self.0.get_ref()
    }

    pub fn socket_mut(&mut self) -> &mut S {
        self.0.get_mut()
    }

    pub fn stream(&self) -> &TcpStream {
        self.socket().tcp()
    }

    pub fn send(&mut self, bytes: impl AsRef<[u8]>) {
        self.try_send(bytes).unwrap();
    }

    pub fn try_send(&mut self, bytes: impl AsRef<[u8]>) -> io::Result<()> {
        self.0.get_mut().write_all(bytes.as_ref())?;
        self.0.get_mut().flush()
    }

    /// The next request or response head, or `None` when the other end closed.
    pub fn head(&mut self) -> Option<String> {
        let mut head = String::new();
        loop {
            let start = head.len();
            match self.0.read_line(&mut head) {
                Ok(0) if start == 0 => return None,
                Ok(0) => panic!("closed inside a head: {head:?}"),
                Ok(_) if &head[start..] == "\r\n" => return Some(head),
                Ok(_) => {}
                Err(error) if is_closed(&error) => return None,
                Err(error) => panic!("no head: {error}"),
            }
        }
    }

    /// Wait longer than usual, for a test of a long limit.
    pub fn patient(self, time: Duration) -> Self {
        self.stream().set_read_timeout(Some(time)).unwrap();
        self
    }

    pub fn exactly(&mut self, length: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; length];
        self.0.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// One chunk of a chunked body. The last one is empty.
    pub fn chunk(&mut self) -> io::Result<Vec<u8>> {
        let mut size = String::new();
        self.0.read_line(&mut size)?;
        let size = usize::from_str_radix(size.trim_end(), 16)
            .map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let bytes = self.exactly(size)?;
        self.exactly(2)?;
        Ok(bytes)
    }

    /// The complete body that a head announces.
    pub fn body(&mut self, head: &str) -> io::Result<Vec<u8>> {
        if header(head, "transfer-encoding").is_some() {
            let mut body = Vec::new();
            loop {
                let chunk = self.chunk()?;
                if chunk.is_empty() {
                    return Ok(body);
                }
                body.extend(chunk);
            }
        }
        let length = header(head, "content-length").map_or(0, |text| text.parse().unwrap());
        self.exactly(length)
    }

    /// Send a request and read the status and body of its response.
    pub fn ask(&mut self, request: impl AsRef<[u8]>) -> (u16, String) {
        self.send(request);
        self.response().expect("the connection closed")
    }

    pub fn response(&mut self) -> Option<(u16, String)> {
        let head = self.head()?;
        let body = self.body(&head).unwrap();
        Some((status(&head), String::from_utf8(body).unwrap()))
    }

    /// Wait until the other end closes, and fail if it sends anything first.
    pub fn assert_closed(&mut self) {
        match self.0.read(&mut [0]) {
            Ok(0) => {}
            Err(error) if is_closed(&error) => {}
            other => panic!("expected the connection to close, got {other:?}"),
        }
    }
}

/// Whether the other end is gone. TLS tells a cut connection from a closed one.
pub fn is_closed(error: &io::Error) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    [
        BrokenPipe,
        ConnectionAborted,
        ConnectionReset,
        UnexpectedEof,
    ]
    .contains(&error.kind())
}

pub fn status(head: &str) -> u16 {
    head.split(' ').nth(1).unwrap().parse().unwrap()
}

/// The value of a header that must not be repeated.
pub fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let mut values = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .filter(|(found, _)| found.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim());
    let value = values.next();
    assert_eq!(values.next(), None, "{name} is repeated in {head:?}");
    value
}

pub fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: example.com\r\n\r\n")
}

/// Whether a request comes from a [`Bystander`].
pub fn is_bystander(head: &str) -> bool {
    head.starts_with("GET /bystander ")
}

/// An application on a loopback port.
pub struct App {
    pub port: u16,
    connections: Arc<AtomicUsize>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl App {
    /// Call `handler` for each request head. It returns whether to keep the
    /// connection.
    pub fn start(handler: impl Fn(&mut Wire, &str) -> bool + Send + Sync + 'static) -> Self {
        Self::start_on(0, handler)
    }

    /// Answer a bystander at once, and call `handler` for everyone else.
    pub fn beside_bystanders(
        handler: impl Fn(&mut Wire, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self::start(move |wire, head| {
            if is_bystander(head) {
                wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                return true;
            }
            handler(wire, head)
        })
    }

    pub fn start_on(
        port: u16,
        handler: impl Fn(&mut Wire, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&heads);
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut wire = Wire::new(stream.unwrap());
                accepted.fetch_add(1, Ordering::Relaxed);
                let (seen, handler) = (Arc::clone(&seen), Arc::clone(&handler));
                // Pitu keeps unused connections for longer than PATIENCE.
                set(wire.stream().set_read_timeout(None));
                thread::spawn(move || {
                    while let Some(head) = wire.head() {
                        seen.lock().unwrap().push(head.clone());
                        if !handler(&mut wire, &head) {
                            return;
                        }
                    }
                });
            }
        });
        Self {
            port,
            connections,
            heads,
        }
    }

    /// How many connections Pitu has opened.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }

    /// Answer every complete request with its body, after `prefix`.
    pub fn echo(prefix: &'static str) -> Self {
        Self::echo_on(0, prefix)
    }

    pub fn echo_on(port: u16, prefix: &'static str) -> Self {
        Self::start_on(port, move |wire, head| {
            let Ok(body) = wire.body(head) else {
                return false;
            };
            let length = prefix.len() + body.len();
            wire.send(format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{prefix}"
            ));
            wire.send(body);
            true
        })
    }

    /// Wait until a first request arrived.
    pub fn wait_for_request(&self) {
        let start = Instant::now();
        while self.heads().is_empty() {
            assert!(start.elapsed() < PATIENCE, "no request arrived");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Every request head so far, without those of a [`Bystander`].
    pub fn heads(&self) -> Vec<String> {
        let mut heads = self.heads.lock().unwrap().clone();
        heads.retain(|head| !is_bystander(head));
        heads
    }

    /// The method and target of every request so far.
    pub fn requests(&self) -> Vec<String> {
        self.heads()
            .iter()
            .map(|head| head.split(" HTTP/").next().unwrap().to_owned())
            .collect()
    }
}

/// The server under test, in this process.
pub struct Proxy {
    pub address: SocketAddr,
    /// The address for TLS, if the test gave a folder with certificates.
    pub https: Option<SocketAddr>,
    pub live: Arc<Live>,
    pub load: Arc<Load>,
    pub disk: Arc<Disk>,
    pub uploads: Arc<Store>,
    pub failures: Arc<Failures>,
    log: Arc<Mutex<Vec<String>>>,
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<usize>,
}

thread_local! {
    static MEASURE: Cell<bool> = const { Cell::new(false) };
    static SHORT_PATIENCE: Cell<Option<(Duration, Duration)>> = const { Cell::new(None) };
}

/// Let the next proxy of this test wait less than a minute for a visitor who takes too
/// little.
pub fn shorten_patience(patience: Duration) {
    shorten_patience_apart(patience, patience);
}

/// The same with another time for a socket that takes no more. macOS says that it takes more
/// only after megabytes left, which a slow machine needs seconds for.
pub fn shorten_patience_apart(window: Duration, socket: Duration) {
    SHORT_PATIENCE.set(Some((window, socket)));
}

/// Enable counters on the next proxy of this test.
pub fn measure() {
    MEASURE.set(true);
}

impl Proxy {
    /// Serve `example.com` from an application on `port`.
    pub fn start(port: u16) -> Self {
        Self::with_drain(port, PATIENCE)
    }

    pub fn with_drain(port: u16, drain: Duration) -> Self {
        Self::serve(&site(port, ""), drain)
    }

    /// Serve `example.com` with some keys of its `limits`.
    pub fn with_limits(port: u16, limits: &str) -> Self {
        Self::serve(&site(port, limits), PATIENCE)
    }

    /// Serve a complete configuration, except for its addresses.
    pub fn serve(config: &str, drain: Duration) -> Self {
        Self::on_cores(CORES, config, drain)
    }

    pub fn on_cores(cores: usize, config: &str, drain: Duration) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        Self::listening(vec![listener], cores, config, drain)
    }

    /// Serve on every one of `listeners`. The address is that of the first.
    pub fn listening(
        listeners: Vec<TcpListener>,
        cores: usize,
        config: &str,
        drain: Duration,
    ) -> Self {
        let live = Live::new(Config::parse(&with_engines(config)).unwrap()).unwrap();
        Self::run(live, listeners, Vec::new(), cores, drain)
    }

    /// Serve with and without TLS, with the certificates in `folder`.
    pub fn secured(config: &str, folder: &Path, drain: Duration) -> Self {
        Self::secured_on_cores(CORES, config, folder, drain)
    }

    pub fn secured_on_cores(cores: usize, config: &str, folder: &Path, drain: Duration) -> Self {
        let config = Config::parse(&with_engines(config)).unwrap();
        Self::secured_config(cores, config, folder, drain)
    }

    pub fn secured_config(cores: usize, config: Config, folder: &Path, drain: Duration) -> Self {
        let folder = Folder::new(folder.to_owned()).unwrap();
        let (live, _) = Live::with_certificates(config, folder).unwrap();
        let [http, https] = [(); 2].map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
        Self::run(live, vec![http], vec![https], cores, drain)
    }

    fn run(
        live: Live,
        listeners: Vec<TcpListener>,
        secured: Vec<TcpListener>,
        cores: usize,
        drain: Duration,
    ) -> Self {
        let live = if MEASURE.take() {
            live.with_metrics(cores)
        } else {
            live
        };
        // The sockets of PHP-FPM are there, and everybody may write in it.
        let live = Arc::new(live.trusting(Path::new("/tmp").canonicalize().unwrap()));
        let mut server = Server::new(Arc::clone(&live), cores);
        if let Some((window, socket)) = SHORT_PATIENCE.take() {
            server = server.with_patience(window, socket);
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&log);
        let writer = Writer::start(move |line| lines.lock().unwrap().push(line.to_owned()));
        let writer = writer.unwrap();
        let failures = writer.failures();
        server = server.reporting(Arc::clone(&failures));
        let load = server.load();
        let disk = server.disk();
        let uploads = Arc::new(Store::new(file("uploads")));
        server = server.saving(Arc::clone(&uploads));
        let address = listeners[0].local_addr().unwrap();
        let https = secured.first().map(|first| first.local_addr().unwrap());
        let (stop, stopped) = oneshot::channel::<()>();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let [http, https] = [listeners, secured].map(|listeners| {
                    let listeners = listeners.into_iter().map(|listener| {
                        listener.set_nonblocking(true).unwrap();
                        tokio::net::TcpListener::from_std(listener).unwrap()
                    });
                    listeners.collect()
                });
                let listeners = Listeners { http, https };
                let shutdown = async { drop(stopped.await) };
                let cut_off = server.serve(listeners, shutdown, drain).await;
                writer.finish().await;
                cut_off.unwrap()
            })
        });
        Self {
            address,
            https,
            live,
            load,
            disk,
            uploads,
            failures,
            log,
            stop,
            thread,
        }
    }

    /// Every line of the log so far, without its time.
    pub fn log(&self) -> Vec<String> {
        let lines = self.log.lock().unwrap();
        lines.iter().map(|line| without_time(line)).collect()
    }

    /// Every line of the log after the server stopped.
    pub fn log_after_the_end(self) -> Vec<String> {
        let log = Arc::clone(&self.log);
        let failures = Arc::clone(&self.failures);
        self.stop().join().unwrap();
        let lines = log.lock().unwrap();
        let lines: Vec<_> = lines.iter().map(|line| without_time(line)).collect();
        for (reason, count, said) in numbers(&failures, &lines) {
            assert_eq!(count, said, "{reason:?} in {lines:?}");
        }
        lines
    }

    /// Wait until the log has these lines and no others. The counters have the same failures.
    pub fn assert_log(&self, expected: &[impl AsRef<str>]) {
        let expected: Vec<_> = expected.iter().map(AsRef::as_ref).collect();
        let start = Instant::now();
        while self.log().len() < expected.len() && start.elapsed() < PATIENCE {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(self.log(), expected);
        for (reason, count, said) in numbers(&self.failures, &expected) {
            // The rest of a burst has its line only after a minute.
            let is_burst = said >= if has_one_line(reason) { 1 } else { 3 };
            let is_same = count == said || (is_burst && count > said);
            assert!(is_same, "{reason:?} happened {count} times: {expected:?}");
        }
    }

    pub fn connect(&self) -> Wire {
        Wire::open(self.address)
    }

    /// Ask the server to stop. The result is the number of connections cut off.
    pub fn stop(self) -> thread::JoinHandle<usize> {
        self.stop.send(()).unwrap();
        self.thread
    }

    /// Wait until every connection, request and place in a queue is given
    /// back. At most `unused` connections to applications may stay on each core.
    pub fn assert_settles(&self, unused: usize) {
        let load = &self.load;
        let unused = unused * load.cores.len();
        let start = Instant::now();
        loop {
            let on_cores: usize = load.cores.iter().map(|core| core.count()).sum();
            let revision = self.live.current();
            let sites = revision.config().sites.iter();
            let turns = sites.filter_map(|site| revision.folders().of(site)?.turns());
            let at_php = turns
                .map(|turns| turns.count())
                .map(|(run, wait)| run + wait)
                .sum();
            // What is counted, how many there are, and how many may stay.
            let counters = [
                ("connections", load.connections.count(), 0),
                ("requests", load.requests.count(), 0),
                ("connections on cores", on_cores, 0),
                ("waiting", load.waiting.count(), 0),
                ("at PHP or in its queue", at_php, 0),
                ("files", load.files.count(), 0),
                ("visitors", load.visitors.count(), 0),
                ("bytes on the disk", self.uploads.used(), 0),
                (
                    "connections to applications",
                    load.upstreams.count(),
                    unused,
                ),
            ];
            let left: Vec<_> = counters
                .iter()
                .filter(|(_, count, may_stay)| count > may_stay)
                .map(|(what, count, may_stay)| format!("{count} {what}, {may_stay} may stay"))
                .collect();
            if left.is_empty() {
                return;
            }
            let left = left.join("; ");
            assert!(start.elapsed() < PATIENCE, "never given back: {left}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Each reason, how often it was counted, and how often these lines name it.
fn numbers(failures: &Failures, lines: &[impl AsRef<str>]) -> Vec<(Reason, u64, u64)> {
    let lines: Vec<_> = lines.iter().filter_map(|l| counted(l.as_ref())).collect();
    let said = |reason: Reason| {
        let of_reason = lines.iter().filter(|(label, _)| *label == reason.label());
        of_reason.map(|(_, count)| count).sum()
    };
    let totals = failures.totals();
    totals
        .iter()
        .map(|(reason, count)| (reason, count, said(reason)))
        .collect()
}

/// Whether a burst of it has one line before the count, and not three.
fn has_one_line(reason: Reason) -> bool {
    use Reason::{AllBusy, Exposed, NoVisitor, Others, QueueFull};
    matches!(reason, AllBusy | Exposed | NoVisitor | Others | QueueFull)
}

fn without_time(line: &str) -> String {
    line.split_once("Z ").unwrap().1.to_owned()
}

/// The configuration of `example.com`.
pub fn site(port: u16, limits: &str) -> String {
    format!(
        "[[sites]]\nhost = 'example.com'\nredirect_from = ['www.example.com']\n\
         port = {port}\nlimits = {{ {limits} }}\n"
    )
}

/// Wait for something that another thread does.
pub fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "never: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// A port on which nothing listens, and another one for each call. Linux and macOS choose
/// ports above these, so they never give one of them to somebody else.
pub fn free_port() -> u16 {
    static GIVEN: AtomicU32 = AtomicU32::new(0);
    // Two runs at the same time start at different places.
    let start = std::process::id().wrapping_mul(127);
    loop {
        let next = start.wrapping_add(GIVEN.fetch_add(1, Ordering::Relaxed));
        let port = u16::try_from(10_000 + next % 20_000).unwrap();
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

/// Another client that must be served all the time, whatever a test does.
pub struct Bystander {
    done: Arc<AtomicBool>,
    served: Arc<AtomicUsize>,
    thread: thread::JoinHandle<()>,
}

impl Bystander {
    pub fn start(proxy: &Proxy) -> Self {
        Self::asking(proxy, "example.com")
    }

    /// Ask for `/bystander` of a host, on a new connection each time.
    pub fn asking(proxy: &Proxy, host: &str) -> Self {
        let address = proxy.address;
        let request = format!("GET /bystander HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let done = Arc::new(AtomicBool::new(false));
        let served = Arc::new(AtomicUsize::new(0));
        let (stop, count) = (Arc::clone(&done), Arc::clone(&served));
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                assert_eq!(Wire::open(address).ask(&request).0, 200);
                count.fetch_add(1, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(20));
            }
        });
        // Before the test does its harm, and once more after it.
        eventually("the bystander is served", || {
            served.load(Ordering::Relaxed) > 0
        });
        Self {
            done,
            served,
            thread,
        }
    }

    pub fn assert_served(self) {
        let before = self.served.load(Ordering::Relaxed);
        eventually("the bystander is still served", || {
            self.served.load(Ordering::Relaxed) > before || self.thread.is_finished()
        });
        self.done.store(true, Ordering::Relaxed);
        self.thread.join().expect("a bystander was not served");
    }
}

/// Sets a flag when a test ends or fails, so that its threads can stop.
pub struct Stop<'a>(pub &'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
