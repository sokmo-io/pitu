//! A real application that breaks the rules on purpose, over TCP.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::Request;
use http_body_util::{BodyExt, Full};
use pitu_http::{Connection, Error, Idle, Refusal, Settings};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{Instant, sleep, timeout};

const PATIENCE: Duration = Duration::from_secs(20);
/// Long enough for bytes to arrive on this machine.
const MOMENT: Duration = Duration::from_millis(30);

/// The application, and what it saw.
#[derive(Clone, Default)]
struct App {
    port: Rc<Cell<u16>>,
    connections: Rc<Cell<usize>>,
    requests: Rc<RefCell<Vec<String>>>,
}

impl App {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = Self::default();
        app.port.set(listener.local_addr().unwrap().port());
        let serving = app.clone();
        spawn_local(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                stream.set_nodelay(true).unwrap();
                serving.connections.set(serving.connections.get() + 1);
                let app = serving.clone();
                spawn_local(async move {
                    // An error means that the client left.
                    let _ = app.serve(stream).await;
                });
            }
        });
        app
    }

    /// Answer each request with its own path, and do what the first part of the
    /// path says.
    async fn serve(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut unread = BytesMut::new();
        loop {
            let end = loop {
                if let Some(end) = unread.windows(4).position(|four| four == b"\r\n\r\n") {
                    break end + 4;
                }
                if stream.read_buf(&mut unread).await? == 0 {
                    return Ok(());
                }
            };
            let head = String::from_utf8(unread.split_to(end).to_vec()).unwrap();
            let path = head.split(' ').nth(1).unwrap().to_owned();
            self.requests.borrow_mut().push(path.clone());
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "));
            let length: usize = length.map_or(0, |length| length.parse().unwrap());
            let does = path.split('/').nth(1).unwrap();
            let whole = answer(&path);
            if does == "early" {
                // It never reads the body.
                stream.write_all(&whole).await?;
                stream.shutdown().await?;
                sleep(MOMENT * 100).await;
                return Ok(());
            }
            if does == "continue" {
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
            }
            while unread.len() < length {
                if stream.read_buf(&mut unread).await? == 0 {
                    return Ok(());
                }
            }
            let body = unread.split_to(length);
            assert!(body.iter().all(|&byte| byte == b'u'));
            match does {
                "extra" => {
                    let stolen = answer("/stolen");
                    stream.write_all(&[&whole[..], &stolen].concat()).await?;
                }
                "later" => {
                    stream.write_all(&whole).await?;
                    sleep(MOMENT / 3).await;
                    stream.write_all(&answer("/stolen")).await?;
                }
                "cut" => {
                    stream.write_all(&whole[..whole.len() - 1]).await?;
                    return Ok(());
                }
                "mute" => return Ok(()),
                "leave" => {
                    stream.write_all(&whole).await?;
                    return Ok(());
                }
                "lengths" => {
                    let head = "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n";
                    stream.write_all(head.as_bytes()).await?;
                    stream.write_all(b"ab").await?;
                }
                "slow" => {
                    for byte in whole {
                        stream.write_all(&[byte]).await?;
                        tokio::task::yield_now().await;
                    }
                }
                "chunks" => {
                    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
                    stream.write_all(head.as_bytes()).await?;
                    for part in path.as_bytes().chunks(3) {
                        let size = format!("{:x}\r\n", part.len());
                        stream
                            .write_all(&[size.as_bytes(), part, b"\r\n"].concat())
                            .await?;
                    }
                    stream.write_all(b"0\r\n\r\n").await?;
                }
                _ => stream.write_all(&whole).await?,
            }
        }
    }
}

fn answer(text: &str) -> Vec<u8> {
    let length = text.len();
    format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{text}").into_bytes()
}

/// What Pitu will do with one application: use a connection that waits, or open
/// one, and send again only what did not leave.
#[derive(Clone)]
struct Client {
    app: App,
    idle: Rc<RefCell<Idle<u16, TcpStream>>>,
}

impl Client {
    async fn start() -> Self {
        Self {
            app: App::start().await,
            idle: Rc::new(RefCell::new(Idle::new(100))),
        }
    }

    async fn ask(&self, path: &str, body: &'static [u8]) -> Result<String, Error> {
        let request = Request::post(path).header("host", "example.com");
        let mut request = request.body(Full::new(Bytes::from_static(body))).unwrap();
        let port = self.app.port.get();
        loop {
            let unused = self.idle.borrow_mut().take(&port);
            let reused = unused.is_some();
            let connection = match unused {
                Some(connection) => connection,
                None => Connection::new(TcpStream::connect(("127.0.0.1", port)).await.unwrap()),
            };
            let mut exchange = connection.send(request, Settings::default())?;
            let head = timeout(PATIENCE, exchange.head()).await.unwrap();
            if let Err(error) = head {
                match exchange.into_request() {
                    Some(unsent) if reused => request = unsent,
                    _ => return Err(error),
                }
                continue;
            }
            let body = (&mut exchange).collect().await?.to_bytes();
            if let Some(connection) = exchange.into_connection() {
                let now = Instant::now();
                self.idle.borrow_mut().put(port, now, connection);
            }
            return Ok(String::from_utf8(body.to_vec()).unwrap());
        }
    }

    fn waiting(&self) -> usize {
        self.idle.borrow().len()
    }
}

async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn good_answers_share_one_connection() {
    local(async {
        let client = Client::start().await;
        for path in ["/a", "/slow/b", "/chunks/some/more", "/continue/c", "/a"] {
            assert_eq!(client.ask(path, b"uuuu").await.unwrap(), path);
            assert_eq!(client.waiting(), 1, "{path}");
        }
        assert_eq!(client.app.connections.get(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_connection_with_more_than_the_answer_is_never_used_again() {
    local(async {
        let client = Client::start().await;
        // With the answer.
        assert_eq!(client.ask("/extra/1", b"").await.unwrap(), "/extra/1");
        assert_eq!(client.waiting(), 0);
        assert_eq!(client.ask("/a", b"").await.unwrap(), "/a");
        assert_eq!(client.app.connections.get(), 2);
        // While it waits for the next request.
        assert_eq!(client.ask("/later/2", b"").await.unwrap(), "/later/2");
        assert_eq!(client.waiting(), 1);
        sleep(MOMENT).await;
        assert_eq!(client.ask("/b", b"").await.unwrap(), "/b");
        assert_eq!(client.app.connections.get(), 3);
        // Between the look at the list and the first byte of the request.
        client.ask("/later/3", b"").await.unwrap();
        let connection = client
            .idle
            .borrow_mut()
            .take(&client.app.port.get())
            .unwrap();
        sleep(MOMENT).await;
        let request = Request::get("/c").header("host", "example.com");
        let request = request.body(Full::new(Bytes::new())).unwrap();
        let mut exchange = connection.send(request, Settings::default()).unwrap();
        assert!(matches!(exchange.head().await, Err(Error::Unsent)));
        assert!(exchange.into_request().is_some());
        let requests = client.app.requests.borrow();
        assert!(!requests.contains(&"/c".to_owned()));
    })
    .await;
}

#[tokio::test]
async fn an_unused_connection_that_closed_costs_no_request() {
    local(async {
        let client = Client::start().await;
        for round in 1..=5 {
            assert_eq!(client.ask("/leave/a", b"uuu").await.unwrap(), "/leave/a");
            assert_eq!(client.app.requests.borrow().len(), round);
            sleep(MOMENT).await;
        }
        assert_eq!(client.app.connections.get(), 5);
    })
    .await;
}

#[tokio::test]
async fn a_restart_with_a_full_pool_loses_no_request() {
    local(async {
        let client = Client::start().await;
        let port = client.app.port.get();
        let most = 8;
        client.idle.borrow_mut().limit(most);
        for _ in 0..most {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = b"GET /leave HTTP/1.1\r\nhost: example.com\r\n\r\n";
            stream.write_all(request).await.unwrap();
            // Wait for EOF so the test does not depend on when the close arrives.
            let mut heard = Vec::new();
            timeout(PATIENCE, stream.read_to_end(&mut heard))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(heard, answer("/leave"));
            client
                .idle
                .borrow_mut()
                .put(port, Instant::now(), Connection::new(stream));
        }
        assert_eq!(client.waiting(), most);
        assert_eq!(client.ask("/first", b"uuu").await.unwrap(), "/first");
        assert!(client.waiting() > 1);
        assert_eq!(client.ask("/next", b"uuu").await.unwrap(), "/next");
        assert_eq!(client.app.connections.get(), most + 1);
        assert_eq!(client.app.requests.borrow().len(), most + 2);
    })
    .await;
}

#[tokio::test]
async fn a_broken_answer_is_an_error_and_the_request_is_not_repeated() {
    local(async {
        let client = Client::start().await;
        for (number, path) in ["/cut/a", "/mute/b", "/lengths/c"].iter().enumerate() {
            // On a connection that worked before.
            client.ask("/a", b"").await.unwrap();
            let error = client.ask(path, b"uuu").await.unwrap_err();
            let expected = match number {
                0 => matches!(error, Error::Cut),
                1 => matches!(error, Error::Closed),
                _ => matches!(error, Error::Refused(Refusal::Length)),
            };
            assert!(expected, "{path}: {error:?}");
            assert_eq!(client.waiting(), 0);
            let requests = client.app.requests.borrow();
            let times = requests.iter().filter(|request| request == path);
            assert_eq!(times.count(), 1, "{path}");
        }
    })
    .await;
}

#[tokio::test]
async fn an_early_answer_arrives_during_a_large_upload() {
    static LARGE: [u8; 8 << 20] = [b'u'; 8 << 20];
    local(async {
        let client = Client::start().await;
        let body = client.ask("/early/a", &LARGE).await.unwrap();
        assert_eq!(body, "/early/a");
        assert_eq!(client.waiting(), 0);
        // And without one, all of it arrives.
        assert_eq!(client.ask("/b", &LARGE).await.unwrap(), "/b");
        assert_eq!(client.waiting(), 1);
    })
    .await;
}

#[tokio::test]
async fn the_caller_can_stop_waiting_and_ask_again() {
    local(async {
        let client = Client::start().await;
        let stream = TcpStream::connect(("127.0.0.1", client.app.port.get()))
            .await
            .unwrap();
        let request = Request::get("/slow/a").header("host", "example.com");
        let request = request.body(Full::new(Bytes::new())).unwrap();
        let mut exchange = Connection::new(stream)
            .send(request, Settings::default())
            .unwrap();
        let mut stops = 0;
        // Each round drops the future in the middle of its work.
        let head = loop {
            tokio::select! {
                biased;
                head = exchange.head() => break head.unwrap(),
                () = tokio::task::yield_now() => stops += 1,
            }
        };
        assert_eq!(head.status(), 200);
        assert!(stops > 5, "{stops}");
        let body = (&mut exchange).collect().await.unwrap().to_bytes();
        assert_eq!(body, "/slow/a");
        assert!(exchange.into_connection().is_some());
    })
    .await;
}

#[tokio::test]
async fn a_tunnel_passes_bytes_both_ways() {
    local(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        spawn_local(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = BytesMut::new();
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_buf(&mut head).await.unwrap();
            }
            let answer =
                b"HTTP/1.1 101 X\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\nfirst";
            stream.write_all(answer).await.unwrap();
            let (mut read, mut write) = stream.split();
            tokio::io::copy(&mut read, &mut write).await.unwrap();
        });
        let request = Request::get("/").header("host", "example.com");
        let request = request
            .header("connection", "upgrade")
            .header("upgrade", "websocket");
        let request = request.body(Full::new(Bytes::new())).unwrap();
        let connection = Connection::new(TcpStream::connect(address).await.unwrap());
        let mut exchange = connection.send(request, Settings::default()).unwrap();
        assert_eq!(exchange.head().await.unwrap().status(), 101);
        let (mut stream, first) = exchange.into_tunnel().unwrap();
        let mut bytes = first.to_vec();
        stream.write_all(b" and back").await.unwrap();
        while bytes.len() < 14 {
            assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0);
        }
        assert_eq!(bytes, b"first and back");
    })
    .await;
}

/// Many requests at once, to an application that does something wrong with most of
/// them. Each gets its own answer or none.
#[tokio::test]
async fn two_answers_are_never_swapped() {
    const DOES: [&str; 10] = [
        "a", "extra", "cut", "chunks", "leave", "slow", "mute", "early", "lengths", "continue",
    ];
    local(async {
        let client = Client::start().await;
        let tasks: Vec<_> = (0..16_usize)
            .map(|task| {
                let client = client.clone();
                spawn_local(async move {
                    let mut good = 0;
                    for round in 0..60_usize {
                        // Every kind follows every other one.
                        let does = DOES[(round * (task % 9 + 1) + task) % DOES.len()];
                        let path = format!("/{does}/{task}/{round}");
                        let answer = client.ask(&path, b"uuuuuuuu").await;
                        if let Ok(body) = answer {
                            assert_eq!(body, path);
                            assert!(!["cut", "mute", "lengths"].contains(&does));
                            good += 1;
                        }
                    }
                    good
                })
            })
            .collect();
        let mut good = 0;
        for task in tasks {
            good += task.await.unwrap();
        }
        let requests = client.app.requests.borrow();
        let mut different = requests.clone();
        different.sort();
        different.dedup();
        assert_eq!(different.len(), requests.len(), "a request was sent twice");
        // Some fail because their connection closed a moment before.
        assert!(good > 500, "{good} good answers");
        // Some connections were used again, or this test shows nothing.
        assert!(client.app.connections.get() < requests.len());
    })
    .await;
}

/// The runtime of a core may ask for this, although a core has one thread.
#[test]
fn an_exchange_can_move_between_threads() {
    fn check<T: Send>(_: impl FnOnce(Connection<TcpStream>) -> T) {}
    check(|connection| async {
        let request = Request::get("/").body(Full::new(Bytes::new())).unwrap();
        let mut exchange = connection.send(request, Settings::default()).unwrap();
        let _ = exchange.head().await;
        exchange.data().await
    });
}
