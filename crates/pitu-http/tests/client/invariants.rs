//! What must hold for any bytes from an application, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz targets in `fuzz/` share these
//! checks. Each function panics when an invariant is broken.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, Request, Response};
use http_body_util::Full;
use pitu_http::answer::{Asked, Framing, Head, Reader};
use pitu_http::chunked::Chunks;
use pitu_http::{Connection, Error, Refusal, Settings};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// What an application does next.
#[derive(Debug, Clone)]
pub enum Step {
    Say(Vec<u8>),
    /// Nothing for a moment.
    Pause,
    /// Wait until this many bytes arrived since the start.
    Hear(usize),
    Close,
    BreakFlush,
    Fail(io::ErrorKind),
}

/// A connection to an application that follows a script. After the last step it
/// stays open and silent.
#[derive(Debug, Clone)]
pub struct Wire {
    steps: VecDeque<Step>,
    heard: Arc<Mutex<Vec<u8>>>,
    /// The most bytes that the application takes at once.
    bite: usize,
    /// It takes nothing the next time.
    full: bool,
    reader: Option<Waker>,
}

impl Wire {
    pub fn new(steps: impl IntoIterator<Item = Step>, bite: usize) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            heard: Arc::default(),
            bite,
            full: false,
            reader: None,
        }
    }

    pub fn heard(&self) -> Arc<Mutex<Vec<u8>>> {
        Arc::clone(&self.heard)
    }
}

impl AsyncRead for Wire {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let heard = self.heard.lock().unwrap().len();
            match self.steps.front_mut() {
                Some(Step::Say(bytes)) if bytes.is_empty() => {}
                Some(Step::Say(bytes)) => {
                    let now = bytes.len().min(buffer.remaining());
                    buffer.put_slice(&bytes[..now]);
                    bytes.drain(..now);
                    return Poll::Ready(Ok(()));
                }
                Some(Step::Pause) => {
                    self.steps.pop_front();
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Some(Step::Hear(bytes)) if heard >= *bytes => {}
                Some(Step::Hear(_) | Step::BreakFlush) | None => {
                    self.reader = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                Some(Step::Close) => return Poll::Ready(Ok(())),
                Some(Step::Fail(kind)) => return Poll::Ready(Err((*kind).into())),
            }
            self.steps.pop_front();
        }
    }
}

impl AsyncWrite for Wire {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.full = !self.full;
        if !self.full && self.bite < usize::MAX {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let now = bytes.len().min(self.bite);
        self.heard.lock().unwrap().extend_from_slice(&bytes[..now]);
        if let Some(reader) = self.reader.take() {
            reader.wake();
        }
        Poll::Ready(Ok(now))
    }

    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if matches!(self.steps.front(), Some(Step::BreakFlush)) {
            self.steps.pop_front();
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Poll until the future is ready. `None` means that it waits for something that
/// the script never does.
pub fn run<T>(future: impl Future<Output = T>) -> Option<T> {
    let mut future = pin!(future);
    let woken = Arc::new(Woken::default());
    let waker = Arc::clone(&woken).into();
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return Some(value);
        }
        if !woken.0.swap(false, Ordering::Relaxed) {
            return None;
        }
    }
}

/// `bytes` in parts that end at `cuts`, which are in order.
pub fn parts<'a>(bytes: &'a [u8], cuts: &[usize]) -> Vec<&'a [u8]> {
    let mut start = 0;
    let mut parts = Vec::new();
    for &cut in cuts.iter().chain([&bytes.len()]) {
        let cut = cut.clamp(start, bytes.len());
        parts.push(&bytes[start..cut]);
        start = cut;
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// A head as text, so that two of them can be compared.
pub fn describe(head: &Head) -> String {
    let Head {
        response,
        framing,
        keep,
    } = head;
    format!("{response:?} {framing:?} {keep}")
}

/// Read one head that arrives in parts. Returns it with its length, or `None` if
/// it has no end.
pub fn read_head(
    parts: &[&[u8]],
    asked: &Asked,
    settings: &Settings,
) -> Result<Option<(Head, usize)>, Refusal> {
    let (mut reader, mut bytes, mut arrived) = (Reader::default(), BytesMut::new(), 0);
    for part in parts {
        bytes.extend_from_slice(part);
        arrived += part.len();
        if let Some(head) = reader.read(&mut bytes, asked, settings)? {
            return Ok(Some((head, arrived - bytes.len())));
        }
    }
    Ok(None)
}

/// Check the head at the start of `input`. Returns whether it was accepted, or
/// `None` if it has no end.
pub fn check_head(input: &[u8]) -> Option<bool> {
    let settings = Settings {
        head_bytes: 1024,
        headers: 20,
        ..Settings::default()
    };
    let mut accepted = None;
    for (method, protocol) in [("GET", None), ("HEAD", None), ("GET", Some("websocket"))] {
        let mut headers = HeaderMap::new();
        headers.extend(protocol.map(|name| (http::header::UPGRADE, name.parse().unwrap())));
        let asked = Asked::new(&method.parse().unwrap(), &headers);
        let whole = read_head(&[input], &asked, &settings);
        let text = |result: &Result<Option<(Head, usize)>, Refusal>| match result {
            Ok(Some((head, length))) => format!("{} {length}", describe(head)),
            other => format!("{other:?}"),
        };
        // However it is cut.
        let single: Vec<_> = input.chunks(1).collect();
        let few: Vec<_> = input.chunks(7).collect();
        for parts in [single, few] {
            let cut = read_head(&parts, &asked, &settings);
            assert_eq!(text(&cut), text(&whole));
        }
        // And whoever owns the values.
        let separate = Settings {
            separate_values: true,
            ..settings
        };
        assert_eq!(text(&read_head(&[input], &asked, &separate)), text(&whole));
        match &whole {
            Ok(Some((head, length))) => {
                check_accepted(head, &input[..*length], &asked, &settings);
                accepted = Some(true);
            }
            Ok(None) => assert!(input.len() < settings.head_bytes),
            Err(_) => accepted = accepted.or(Some(false)),
        }
    }
    accepted
}

/// Compare a head with a reading of its bytes that is simple on purpose.
fn check_accepted(head: &Head, bytes: &[u8], asked: &Asked, settings: &Settings) {
    assert!(bytes.len() <= settings.head_bytes);
    let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
    let text = text.strip_suffix("\r\n\r\n").unwrap();
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap();
    let is_plain = |c: char| c == '\t' || !c.is_ascii_control();
    assert!(text.split("\r\n").all(|line| line.chars().all(is_plain)));
    let code: u16 = status_line[9..12].parse().unwrap();
    assert_eq!(head.response.status().as_u16(), code);

    let lines: Vec<_> = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            assert!(!name.is_empty() && !name.contains([' ', '\t']), "{line:?}");
            (
                name.to_lowercase(),
                value.trim_matches([' ', '\t']).to_owned(),
            )
        })
        .collect();
    assert!(lines.len() <= settings.headers);
    let values = |wanted: &str| -> Vec<String> {
        let lines = lines.iter().filter(|(name, _)| name == wanted);
        let values = lines.flat_map(|(_, value)| value.split(','));
        values
            .map(|value| value.trim_matches([' ', '\t']).to_lowercase())
            .collect()
    };
    let (codings, lengths) = (values("transfer-encoding"), values("content-length"));
    assert!(codings.is_empty() || (lengths.is_empty() && codings == ["chunked"]));
    let mut numbers: Vec<u64> = lengths.iter().map(|text| text.parse().unwrap()).collect();
    numbers.dedup();
    assert!(numbers.len() <= 1);
    let left = head
        .response
        .headers()
        .get_all("content-length")
        .iter()
        .count();
    assert_eq!(left, numbers.len());

    let no_body = asked.head || code / 100 == 1 || code == 204 || code == 304;
    let expected = match (codings.is_empty(), numbers.first()) {
        _ if code == 101 => Framing::Tunnel,
        _ if no_body => Framing::Empty,
        (false, _) => Framing::Chunked,
        (true, Some(&length)) => Framing::Length(length),
        (true, None) => Framing::Close,
    };
    assert_eq!(head.framing, expected);
    if code == 101 {
        assert!(!asked.protocols.is_empty() && !values("upgrade").is_empty());
    }
    let options = values("connection");
    let has = |wanted: &str| options.iter().any(|option| option == wanted);
    if head.keep {
        assert!(!has("close") && !matches!(expected, Framing::Close | Framing::Tunnel));
        assert!(status_line.starts_with("HTTP/1.1") || has("keep-alive"));
        // Nothing may follow an answer without a body.
        let is_named = !codings.is_empty() || numbers.iter().any(|&number| number > 0);
        let is_open = asked.head && numbers.is_empty();
        assert!(code / 100 == 1 || !no_body || !(is_named || is_open));
    }
}

/// The text of a chunked body, and how many bytes it took. `None` means that the
/// end is missing.
pub type Text = Result<Option<(Vec<u8>, usize)>, Refusal>;

pub fn read_chunks(parts: &[&[u8]]) -> Text {
    let (mut chunks, mut text, mut used) = (Chunks::default(), Vec::new(), 0);
    for part in parts {
        let mut rest = *part;
        while let Some(piece) = chunks.next(&mut rest)? {
            assert_ne!(piece, b"");
            text.extend_from_slice(piece);
        }
        used += part.len() - rest.len();
        if chunks.is_end() {
            return Ok(Some((text, used)));
        }
        assert_eq!(rest, b"");
    }
    Ok(None)
}

/// Check the chunked body at the start of `input`. Returns whether it was
/// accepted, or `None` if it has no end.
pub fn check_chunked(input: &[u8]) -> Option<bool> {
    let whole = read_chunks(&[input]);
    for size in [1, 2, 7] {
        let parts: Vec<_> = input.chunks(size).collect();
        assert_eq!(read_chunks(&parts), whole);
    }
    let Ok(ended) = &whole else {
        return Some(false);
    };
    let (text, used) = ended.as_ref()?;
    // A simple reading of the same bytes.
    let (mut rest, mut simple) = (&input[..*used], Vec::new());
    loop {
        let end = rest.windows(2).position(|two| two == b"\r\n").unwrap();
        let line = std::str::from_utf8(&rest[..end]);
        let line = line.map_or_else(|error| &rest[..error.valid_up_to()], str::as_bytes);
        let line = std::str::from_utf8(line).unwrap();
        let size = line.split([';', ' ', '\t']).next().unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        rest = &rest[end + 2..];
        if size == 0 {
            break;
        }
        simple.extend_from_slice(&rest[..size]);
        assert_eq!(&rest[size..size + 2], b"\r\n");
        rest = &rest[size + 2..];
    }
    assert_eq!(&simple, text);
    assert!(rest.ends_with(b"\r\n"));
    // The first empty line ends the trailers, and nothing after it was taken.
    let trailers = [b"\r\n", rest].concat();
    let end = trailers.windows(4).position(|four| four == b"\r\n\r\n");
    assert_eq!(end, Some(trailers.len() - 4));
    Some(true)
}

/// A request for the checks of a whole connection.
pub fn request(method: &str, protocol: Option<&str>, body: &'static [u8]) -> Request<Full<Bytes>> {
    let mut request = Request::builder().method(method).uri("/");
    request = request.header("host", "example.com");
    if let Some(protocol) = protocol {
        request = request.header("connection", "upgrade");
        request = request.header("upgrade", protocol);
    }
    request.body(Full::new(Bytes::from_static(body))).unwrap()
}

/// How an exchange ended.
#[derive(Debug, Default)]
pub struct Outcome {
    pub head: Option<Response<()>>,
    pub body: Vec<u8>,
    pub error: Option<Error>,
    pub connection: Option<Connection<Wire>>,
    /// The rest of the bytes after a 101.
    pub tunnel: Option<Bytes>,
}

impl Outcome {
    /// Without what may depend on the way the bytes were cut: how much of a broken
    /// body came through before the mistake.
    pub fn describe(&self) -> String {
        let body = if self.error.is_none() {
            &self.body[..]
        } else {
            b""
        };
        let error = self.error.as_ref().map(|error| format!("{error:?}"));
        let keep = self.connection.is_some();
        format!(
            "{:?} {body:?} {error:?} {keep} {:?}",
            self.head, self.tunnel
        )
    }
}

/// Do one exchange. The outcome has no end if the application falls silent.
pub fn exchange(
    connection: Connection<Wire>,
    request: Request<Full<Bytes>>,
    settings: Settings,
) -> (Outcome, bool) {
    let mut outcome = Outcome::default();
    let mut exchange = match connection.send(request, settings) {
        Ok(exchange) => exchange,
        Err(error) => {
            outcome.error = Some(error);
            return (outcome, true);
        }
    };
    let ended = run(async {
        outcome.head = Some(exchange.head().await?);
        while let Some(part) = exchange.data().await {
            let part = part?;
            assert!(!part.is_empty() && part.len() <= settings.part_bytes.max(1));
            outcome.body.extend_from_slice(&part);
        }
        Ok(())
    });
    match ended {
        None => return (outcome, false),
        Some(Ok(())) => {
            if outcome.head.as_ref().unwrap().status() == 101 {
                outcome.tunnel = exchange.into_tunnel().map(|(_, bytes)| bytes);
            } else {
                outcome.connection = exchange.into_connection();
            }
        }
        Some(Err(error)) => {
            outcome.error = Some(error);
            assert!(exchange.into_connection().is_none());
        }
    }
    (outcome, true)
}

/// A script that says `bytes` in parts, once the request arrived.
pub fn script(bytes: &[u8], cuts: &[usize], close: bool) -> Vec<Step> {
    let mut steps = vec![Step::Hear(1)];
    for part in parts(bytes, cuts) {
        steps.extend([Step::Say(part.to_vec()), Step::Pause]);
    }
    steps.extend(close.then_some(Step::Close));
    steps
}

/// Check everything that one connection does with the bytes of an application.
/// The first bytes of `input` say how to ask and where to cut the rest.
///
/// Returns whether the connection could be used again.
pub fn check_connection(input: &[u8]) -> Option<bool> {
    let (&[kind, bite, first, second], answer) = input.split_first_chunk()?;
    let method = [Method::GET, Method::HEAD, Method::POST][usize::from(kind % 3)].clone();
    let protocol = (kind & 0x10 != 0).then_some("websocket");
    let close = kind & 0x20 != 0;
    let body: &[u8] = if method == Method::POST {
        b"abcdefgh"
    } else {
        b""
    };
    let ask = || request(method.as_str(), protocol, body);
    let settings = Settings {
        head_bytes: 1024,
        headers: 20,
        part_bytes: if kind & 0x40 != 0 { 5 } else { 64 * 1024 },
        separate_values: kind & 0x80 != 0,
    };
    // Any byte rules out a repeat, even if no head can be parsed from it.
    let mut steps = script(answer, &[], false);
    steps.push(Step::Fail(io::ErrorKind::ConnectionReset));
    let wire = Wire::new(steps, 1 + usize::from(bite));
    let written = wire.heard();
    let mut trial = Connection::new(wire).send(ask(), settings).unwrap();
    trial.keep_head();
    let _ = run(trial.head());
    assert_eq!(
        trial.into_repeat().is_some(),
        answer.is_empty()
            && protocol.is_none()
            && method != Method::POST
            && written.lock().unwrap().ends_with(b"\r\n\r\n")
    );
    let once = |cuts: &[usize], settings, bite| {
        let wire = Wire::new(script(answer, cuts, close), bite);
        let heard = wire.heard();
        let (outcome, ended) = exchange(Connection::new(wire), ask(), settings);
        (outcome, ended, heard)
    };
    let whole = Settings {
        part_bytes: 64 * 1024,
        ..settings
    };
    // In one part, after the application took the request in one part.
    let (plain, ended, heard) = once(&[], whole, usize::MAX);
    let sent = heard.lock().unwrap().clone();
    let first = usize::from(first);
    let cuts = [first, first + 1 + usize::from(second)];
    let (cut, cut_ended, heard) = once(&cuts, settings, usize::MAX);
    assert_eq!(cut_ended, ended);
    assert_eq!(*heard.lock().unwrap(), sent);
    // Bytes after the end of an answer can arrive later than the answer. Then only
    // the next look at the connection finds them.
    let quiet = |outcome: &mut Outcome| {
        let connection = outcome.connection.take();
        outcome.connection = connection.filter(|connection| {
            let mut left = connection.get_ref().steps.iter();
            left.all(|step| match step {
                Step::Say(bytes) => bytes.is_empty(),
                step => matches!(step, Step::Pause),
            })
        });
    };
    let (mut plain, mut cut) = (plain, cut);
    quiet(&mut plain);
    quiet(&mut cut);
    if ended && plain.tunnel.is_none() {
        assert_eq!(cut.describe(), plain.describe());
    }
    // An application that takes a few bytes at a time and answers early must not
    // stop anything. Its connection is of use only if it got the whole request.
    let (mut slow, _, heard) = once(&cuts, settings, 1 + usize::from(bite));
    quiet(&mut slow);
    if slow.error.is_none() && ended && plain.tunnel.is_none() {
        assert_eq!(slow.body, plain.body);
    }
    if slow.connection.is_some() {
        assert!(plain.connection.is_some());
        assert_eq!(*heard.lock().unwrap(), sent);
    }

    let Some(connection) = plain.connection else {
        return ended.then_some(false);
    };
    // Every byte belonged to this answer, so the next one starts clean.
    let mut wire = Wire::clone(connection.get_ref());
    wire.steps = VecDeque::from([
        Step::Hear(sent.len() + 1),
        Step::Say(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnext".to_vec()),
    ]);
    let (next, ended) = exchange(Connection::new(wire), request("GET", None, b""), whole);
    assert!(ended && next.connection.is_some());
    assert_eq!(next.body, b"next");
    Some(true)
}
