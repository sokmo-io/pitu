//! Requests whose answers belong to them alone. A byte that is missing, broken or
//! from somebody else's answer is found on one side or the other.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt::Write as _;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::client::conn::{http1, http2};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use pitu_bench::Error;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::{JoinSet, spawn_local};
use tokio::time::{Instant, timeout};
use tokio_rustls::TlsConnector;

use crate::Options;
use crate::client::{HOST, connector};

const END: &[u8] = b"\r\n\r\n";
/// The largest part that either side writes at once.
const PART: u64 = 40_000;
/// Nothing here takes that long, so the request hangs.
const PATIENCE: Duration = Duration::from_secs(20);

/// How the application marks the end of its answer, and what it does around it.
const KINDS: [&str; 8] = [
    "length", "chunked", "rest", "close", "empty", "interim", "early", "length",
];

/// The length of a request's head, once all of it is there.
pub fn head(request: &[u8]) -> Option<usize> {
    if request.starts_with(b"G") {
        return request.ends_with(END).then_some(request.len());
    }
    let end = request.windows(END.len()).position(|part| part == END)?;
    Some(end + END.len())
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = head.lines().filter_map(|line| line.split_once(": "));
    lines
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// The announced length of a request's body.
pub fn length(head: &[u8]) -> usize {
    let head = std::str::from_utf8(head).unwrap_or_default();
    let length = header(head, "content-length").and_then(|text| text.parse().ok());
    length.unwrap_or(0)
}

/// The body of a request comes in chunks.
pub fn is_chunked(head: &[u8]) -> bool {
    let head = std::str::from_utf8(head).unwrap_or_default();
    header(head, "transfer-encoding").is_some()
}

/// Numbers that look random and are the same on both sides (`SplitMix64`).
fn mix(number: u64) -> u64 {
    let number = number.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let number = (number ^ (number >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let number = (number ^ (number >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    number ^ (number >> 31)
}

/// The byte at `at` in the body with the number `seed`.
fn byte(seed: u64, at: u64) -> u8 {
    mix(seed ^ mix(at / 8)).to_le_bytes()[(at % 8) as usize]
}

fn bytes(seed: u64, from: u64, to: u64) -> Vec<u8> {
    (from..to).map(|at| byte(seed, at)).collect()
}

/// Where a side that is at `at` of `size` bytes stops for a moment.
fn stop(seed: u64, at: u64, size: u64) -> u64 {
    let most = if mix(seed ^ at) % 4 == 0 { PART } else { 2_000 };
    size.min(at + 1 + mix(seed.wrapping_add(at)) % most)
}

/// The body of a request, with the length or without it.
struct Upload {
    seed: u64,
    at: u64,
    size: u64,
    known: bool,
}

impl Body for Upload {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.at == self.size {
            return Poll::Ready(None);
        }
        let end = stop(self.seed, self.at, self.size);
        let part = bytes(self.seed, self.at, end);
        self.at = end;
        Poll::Ready(Some(Ok(Frame::data(part.into()))))
    }

    fn is_end_stream(&self) -> bool {
        self.known && self.at == self.size
    }

    fn size_hint(&self) -> SizeHint {
        if self.known {
            SizeHint::with_exact(self.size - self.at)
        } else {
            SizeHint::default()
        }
    }
}

/// What the application reads after a head.
struct Rest<'a, S> {
    stream: &'a mut S,
    unread: Vec<u8>,
}

impl<S: AsyncRead + Unpin> Rest<'_, S> {
    async fn more(&mut self) -> Option<()> {
        self.unread.reserve(16 * 1024);
        let read = self.stream.read_buf(&mut self.unread).await.ok()?;
        (read > 0).then_some(())
    }

    async fn line(&mut self) -> Option<String> {
        loop {
            let end = self.unread.windows(2).position(|part| part == b"\r\n");
            if let Some(end) = end {
                let line = String::from_utf8(self.unread.drain(..end + 2).collect()).ok()?;
                return Some(line.trim_end().to_owned());
            }
            self.more().await?;
        }
    }

    /// Compare the next `size` bytes with the body that was sent. Returns whether
    /// they are the same.
    async fn body(&mut self, seed: u64, at: u64, size: u64) -> Option<bool> {
        let (mut taken, mut same) = (0, true);
        while taken < size {
            if self.unread.is_empty() {
                self.more().await?;
            }
            let most = (size - taken).min(self.unread.len() as u64);
            for got in self.unread.drain(..most as usize) {
                same &= got == byte(seed, at + taken);
                taken += 1;
            }
        }
        Some(same)
    }

    /// Read an upload. Returns its size, or what is wrong with it.
    async fn upload(&mut self, head: &str, seed: u64) -> Option<String> {
        let (mut size, mut same) = (0, true);
        if header(head, "transfer-encoding").is_some() {
            loop {
                let line = self.line().await?;
                let Ok(part) = u64::from_str_radix(&line, 16) else {
                    return Some("no-size".into());
                };
                same &= self.body(seed, size, part).await?;
                size += part;
                if !self.line().await?.is_empty() {
                    return Some("no-end".into());
                }
                if part == 0 {
                    break;
                }
            }
        } else {
            size = length(head.as_bytes()) as u64;
            same = self.body(seed, 0, size).await?;
        }
        Some(if same {
            size.to_string()
        } else {
            "broken".into()
        })
    }
}

/// Answer a request of [`run`]. Returns the start of the next one, or nothing if the
/// connection has to close.
pub async fn answer(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    head: &[u8],
    rest: &[u8],
) -> Option<Vec<u8>> {
    let head = std::str::from_utf8(head).unwrap_or_default();
    let target = head.split(' ').nth(1).unwrap_or_default();
    let mut words = target.split('/').skip(2);
    let mut word = || words.next().unwrap_or_default();
    let (id, kind, size) = (word(), word(), word());
    let (Ok(seed), Ok(size)) = (id.parse::<u64>(), size.parse::<u64>()) else {
        return None;
    };
    let mut rest = Rest {
        stream,
        unread: rest.to_vec(),
    };
    let mut upload = None;
    if kind != "early" {
        // Nothing may follow a request that has no answer yet.
        let read = rest.upload(head, seed).await?;
        let alone = rest.unread.is_empty();
        upload = Some(if alone { read } else { "too-long".into() });
    }
    let known = upload.as_deref().unwrap_or("early");
    let known = if header(head, "x-id") == Some(id) {
        known
    } else {
        "mixed-up"
    };
    let mut out = String::new();
    if kind == "interim" {
        out.push_str("HTTP/1.1 103 Early Hints\r\nlink: </a.css>; rel=preload\r\n\r\n");
    }
    out.push_str(if kind == "empty" {
        "HTTP/1.1 204 No Content\r\n"
    } else {
        "HTTP/1.1 200 OK\r\n"
    });
    // Writing to a string cannot fail.
    let _ = write!(out, "x-id: {id}\r\nx-upload: {known}\r\n");
    let closes = matches!(kind, "rest" | "close");
    match kind {
        "chunked" => out.push_str("transfer-encoding: chunked\r\n"),
        "rest" | "empty" => {}
        _ => {
            let _ = write!(out, "content-length: {size}\r\n");
        }
    }
    if closes {
        out.push_str("connection: close\r\n");
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    let mut at = 0;
    if kind != "empty" && !head.starts_with("HEAD ") {
        while at < size {
            let end = stop(seed, at, size);
            let part = bytes(seed, at, end);
            if kind == "chunked" {
                out.extend(format!("{:x}\r\n", part.len()).bytes());
                out.extend(part);
                out.extend(b"\r\n");
            } else {
                out.extend(part);
            }
            at = end;
            // Some parts leave together and some alone.
            if mix(at) % 3 > 0 {
                rest.stream.write_all(&out).await.ok()?;
                out.clear();
                tokio::task::yield_now().await;
            }
        }
        if kind == "chunked" {
            out.extend(b"0\r\n\r\n");
        }
    }
    rest.stream.write_all(&out).await.ok()?;
    if kind == "early" && rest.upload(head, seed).await? == "broken" {
        eprintln!("the upload of {id} arrived broken after its answer");
        return None;
    }
    // The next request can follow an answer that came early right away.
    (!closes).then_some(rest.unread)
}

enum Sender {
    One(http1::SendRequest<Upload>),
    Many(http2::SendRequest<Upload>),
}

struct Check {
    address: String,
    h2: bool,
    tls: TlsConnector,
    until: Instant,
    next: Cell<u64>,
    seen: RefCell<BTreeMap<String, u64>>,
    bytes: Cell<u64>,
}

impl Check {
    fn count(&self, what: &str) {
        let mut seen = self.seen.borrow_mut();
        *seen.entry(what.to_owned()).or_default() += 1;
    }

    async fn open(&self) -> Result<Sender, Error> {
        let stream = TcpStream::connect(&self.address).await?;
        stream.set_nodelay(true)?;
        let stream = self
            .tls
            .connect(ServerName::try_from(HOST)?, stream)
            .await?;
        let stream = TokioIo::new(stream);
        if self.h2 {
            let (sender, connection) = http2::handshake(TokioExecutor::new(), stream).await?;
            spawn_local(connection);
            return Ok(Sender::Many(sender));
        }
        let (sender, connection) = http1::handshake(stream).await?;
        spawn_local(connection);
        Ok(Sender::One(sender))
    }

    /// Send requests on one connection until the time is over.
    async fn connection(self: Rc<Self>, slots: u32) {
        while Instant::now() < self.until {
            match self.open().await {
                Ok(Sender::One(sender)) => self.one_by_one(sender).await,
                Ok(Sender::Many(sender)) => {
                    let mut slots: JoinSet<()> = (0..slots)
                        .map(|_| (Rc::clone(&self), sender.clone()))
                        .map(|(check, sender)| async move { check.slot(sender).await })
                        .fold(JoinSet::new(), |mut set, slot| {
                            set.spawn_local(slot);
                            set
                        });
                    while slots.join_next().await.is_some() {}
                }
                Err(error) => self.count(&format!("failed: open: {error}")),
            }
        }
    }

    async fn one_by_one(&self, mut sender: http1::SendRequest<Upload>) {
        while Instant::now() < self.until && sender.ready().await.is_ok() {
            let plan = self.plan();
            let answer = sender.send_request(plan.request(self.h2));
            if !self.look(&plan, answer).await {
                return;
            }
        }
    }

    async fn slot(&self, mut sender: http2::SendRequest<Upload>) {
        while Instant::now() < self.until && sender.ready().await.is_ok() {
            let plan = self.plan();
            let answer = sender.send_request(plan.request(self.h2));
            self.look(&plan, answer).await;
        }
    }

    fn plan(&self) -> Plan {
        let id = self.next.get();
        self.next.set(id + 1);
        Plan::new(id)
    }

    /// Returns whether the connection can go on over HTTP/1.1.
    async fn look(
        &self,
        plan: &Plan,
        answer: impl Future<Output = hyper::Result<Response<Incoming>>>,
    ) -> bool {
        let checked = timeout(PATIENCE, plan.check(answer)).await;
        let checked = checked.unwrap_or_else(|_| Err("no end in 20 seconds".into()));
        match &checked {
            Ok(true) => {
                self.count(&format!("{} {}", plan.method, plan.kind));
                self.bytes.set(self.bytes.get() + plan.size + plan.upload);
            }
            Ok(false) => self.count("left early"),
            Err(why) => {
                eprintln!("{} {} {}: {why}", plan.method, plan.kind, plan.size);
                self.count(&format!("failed: {} {}: {why}", plan.method, plan.kind));
            }
        }
        checked == Ok(true)
    }
}

struct Plan {
    id: u64,
    method: Method,
    kind: &'static str,
    size: u64,
    upload: u64,
    known: bool,
    /// The client leaves before the end of the answer.
    leaves: bool,
}

impl Plan {
    fn new(id: u64) -> Self {
        let dice = |number: u64| mix(id ^ mix(number));
        let size = |dice: u64| match dice % 8 {
            0 => 0,
            1..=4 => mix(dice) % 2_000,
            5 | 6 => mix(dice) % 40_000,
            _ => mix(dice) % 300_000,
        };
        let method = match dice(1) % 8 {
            0 => Method::HEAD,
            1..=3 => Method::POST,
            _ => Method::GET,
        };
        let kind = match method {
            Method::HEAD => "length",
            _ => KINDS[(dice(2) % 8) as usize],
        };
        Self {
            id,
            kind,
            size: if kind == "empty" { 0 } else { size(dice(3)) },
            upload: if method == Method::POST {
                size(dice(4))
            } else {
                0
            },
            known: dice(5) % 2 == 0,
            leaves: dice(6) % 64 == 0,
            method,
        }
    }

    fn request(&self, h2: bool) -> Request<Upload> {
        let path = format!("/check/{}/{}/{}", self.id, self.kind, self.size);
        let request = Request::builder()
            .method(self.method.clone())
            .header("x-id", self.id);
        let request = if h2 {
            request.uri(format!("https://{HOST}{path}"))
        } else {
            request.uri(path).header("host", HOST)
        };
        let upload = Upload {
            seed: self.id,
            at: 0,
            size: self.upload,
            known: self.known || self.method != Method::POST,
        };
        request.body(upload).expect("the parts are valid")
    }

    /// Compare an answer with what it has to be. `false` is a client that left.
    async fn check(
        &self,
        answer: impl Future<Output = hyper::Result<Response<Incoming>>>,
    ) -> Result<bool, String> {
        let answer = answer
            .await
            .map_err(|error| format!("no answer: {error}"))?;
        let expected = match self.kind {
            "empty" => StatusCode::NO_CONTENT,
            _ => StatusCode::OK,
        };
        if answer.status() != expected {
            return Err(format!("status {}", answer.status()));
        }
        let header = |name| {
            let value = answer.headers().get(name);
            value.and_then(|value| value.to_str().ok().map(str::to_owned))
        };
        if header("x-id") != Some(self.id.to_string()) {
            return Err("the head of another answer".into());
        }
        let upload = match self.kind {
            "early" => "early".to_owned(),
            _ => self.upload.to_string(),
        };
        if header("x-upload").as_ref() != Some(&upload) {
            return Err(format!("the upload arrived as {:?}", header("x-upload")));
        }
        let bodiless = self.method == Method::HEAD;
        if bodiless && header("content-length") != Some(self.size.to_string()) {
            return Err("another length".into());
        }
        let size = if bodiless { 0 } else { self.size };
        let mut body = answer.into_body();
        let mut at = 0;
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| format!("cut off: {error}"))?;
            for got in frame.into_data().unwrap_or_default() {
                if at == size {
                    return Err("too long".into());
                }
                if got != byte(self.id, at) {
                    return Err("another byte".into());
                }
                at += 1;
            }
            if self.leaves && at < size {
                return Ok(false);
            }
        }
        if at < size {
            return Err("too short".into());
        }
        Ok(true)
    }
}

/// Print one line of JSON with the number of answers of each kind.
pub async fn run(options: &Options) -> Result<(), Error> {
    let h2 = options.text("proto", "h1") == "h2";
    let check = Rc::new(Check {
        address: options.text("to", "127.0.0.1:8443").to_owned(),
        h2,
        tls: connector(h2)?,
        until: Instant::now() + Duration::from_secs_f64(options.number("for", 8.0)?),
        next: Cell::new(1),
        seen: RefCell::default(),
        bytes: Cell::new(0),
    });
    let slots = options.number("m", 1.0)? as u32;
    let connections = (0..options.number("c", 16.0)? as u32)
        .map(|_| Rc::clone(&check).connection(slots))
        .fold(JoinSet::new(), |mut set, connection| {
            set.spawn_local(connection);
            set
        });
    connections.join_all().await;
    let seen = check.seen.borrow();
    let failed = seen.iter().filter(|(what, _)| what.starts_with("failed"));
    let failed: u64 = failed.map(|(_, count)| count).sum();
    let kinds: Vec<_> = seen
        .iter()
        .map(|(what, n)| format!("{what:?}:{n}"))
        .collect();
    println!(
        "{{\"answers\":{},\"bytes\":{},\"failed\":{failed},\"kinds\":{{{}}}}}",
        seen.values().sum::<u64>(),
        check.bytes.get(),
        kinds.join(","),
    );
    Ok(())
}
