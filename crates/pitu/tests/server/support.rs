//! A small HTTP/1.1 client, application and proxy for the tests.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pitu::config::Config;
use pitu::live::Live;
use pitu::server;
use tokio::sync::oneshot;

/// Long enough for a busy machine. Only a failing test waits for it.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// One end of a connection.
pub struct Wire(BufReader<TcpStream>);

impl Wire {
    pub fn open(address: SocketAddr) -> Self {
        Self::new(TcpStream::connect(address).unwrap())
    }

    pub fn accept(listener: &TcpListener) -> Self {
        Self::new(listener.accept().unwrap().0)
    }

    fn new(stream: TcpStream) -> Self {
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        Self(BufReader::new(stream))
    }

    pub fn stream(&self) -> &TcpStream {
        self.0.get_ref()
    }

    pub fn send(&mut self, bytes: impl AsRef<[u8]>) {
        self.stream().write_all(bytes.as_ref()).unwrap();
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
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return None,
                Err(error) => panic!("no head: {error}"),
            }
        }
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
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("expected the connection to close, got {other:?}"),
        }
    }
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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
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
                wire.stream().set_read_timeout(None).unwrap();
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
        Self::start(move |wire, head| {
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

    /// Every request head so far.
    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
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
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<usize>,
}

impl Proxy {
    /// Serve `example.com` from an application on `port`.
    pub fn start(port: u16) -> Self {
        Self::with_drain(port, PATIENCE)
    }

    pub fn with_drain(port: u16, drain: Duration) -> Self {
        let config = format!("[[sites]]\nhost = 'example.com'\nredirect_www = true\nport = {port}");
        let live = Arc::new(Live::new(Config::parse(&config).unwrap()).unwrap());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let shutdown = async { drop(stopped.await) };
                server::serve(listener, live, shutdown, drain)
                    .await
                    .unwrap()
            })
        });
        Self {
            address,
            stop,
            thread,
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
}
