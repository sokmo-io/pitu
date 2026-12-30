//! A connection without a socket or a clock, and a visitor who sends any frames.
//!
//! The connection is polled only when something woke it, so a lost call shows up as an
//! answer that never comes.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::error::Error as StdError;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker, ready};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response};
use http_body::{Body, Frame as Part, SizeHint};
use pitu_http::http2::frame::{Head, MOST_PAYLOAD, PREFACE, Setting, write};
use pitu_http::http2::hpack::{Decoder, Encoder, Indexing};
use pitu_http::http2::{Connection, Error, Limits, Unserved};
use pitu_http::request::status;
use pitu_http::visitor::Upload;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

use crate::invariants::{Reading, Seen, read_block, read_frames};

pub type AnyError = Box<dyn StdError + Send + Sync>;
pub type AnyBody = Pin<Box<dyn Body<Data = Bytes, Error = AnyError>>>;
pub type Answer = Response<AnyBody>;
pub type AnyFuture = Pin<Box<dyn Future<Output = Answer>>>;
type Application = Box<dyn FnMut(Request<Upload>) -> AnyFuture>;

pub const SECOND: Duration = Duration::from_secs(1);

/// What a socket without room says to a write.
#[derive(Default, PartialEq, Eq)]
enum Full {
    #[default]
    Wait,
    /// It took 0 bytes, and will never take more.
    Nothing,
    /// It said so already.
    Said,
}

/// Both directions of the wire.
#[derive(Default)]
struct Wire {
    to_server: VecDeque<u8>,
    /// The most bytes of one read, as TLS gives one record at a time.
    record: Option<usize>,
    is_closed: bool,
    to_visitor: Vec<u8>,
    /// How many bytes the socket still takes.
    room: usize,
    full: Full,
    /// A layer above the socket, as TLS is: it takes all bytes, and what the socket has
    /// no room for waits here until the next write or flush.
    layer: Option<Vec<u8>>,
    /// All bytes that the socket took.
    left: u64,
    /// How often somebody wrote to it.
    writes: usize,
    delay_shutdown: bool,
    is_shut: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

impl Wire {
    /// Whether the socket took everything that the layer kept.
    fn empty_layer(&mut self, cx: &Context<'_>) -> bool {
        let kept = self.layer.as_mut().map(std::mem::take).unwrap_or_default();
        let (now, later) = kept.split_at(kept.len().min(self.room));
        self.room -= now.len();
        self.to_visitor.extend_from_slice(now);
        self.left += u64::try_from(now.len()).unwrap();
        if !later.is_empty() {
            self.layer = Some(later.to_vec());
            self.writer = Some(cx.waker().clone());
        }
        later.is_empty()
    }
}

pub struct Io(Rc<RefCell<Wire>>);

impl Io {
    /// What a layer above the socket knows, and a write does not say.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn left(&self) -> Option<u64> {
        let wire = self.0.borrow();
        wire.layer.is_some().then_some(wire.left)
    }
}

impl AsyncRead for Io {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut wire = self.0.borrow_mut();
        if wire.to_server.is_empty() && !wire.is_closed {
            wire.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let most = buffer.remaining().min(wire.to_server.len());
        let most = most.min(wire.record.unwrap_or(most));
        let bytes: Vec<u8> = wire.to_server.drain(..most).collect();
        buffer.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Io {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut wire = self.0.borrow_mut();
        assert!(!wire.is_shut, "bytes after the end");
        wire.writes += 1;
        if wire.layer.is_some() {
            if !wire.empty_layer(cx) {
                return Poll::Pending;
            }
            wire.layer = Some(bytes.to_vec());
            wire.empty_layer(cx);
            return Poll::Ready(Ok(bytes.len()));
        }
        if wire.room == 0 && wire.full != Full::Wait {
            assert!(wire.full != Full::Said, "asked again after 0 bytes");
            wire.full = Full::Said;
            return Poll::Ready(Ok(0));
        }
        if wire.room == 0 {
            wire.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let most = bytes.len().min(wire.room);
        wire.room -= most;
        wire.to_visitor.extend_from_slice(&bytes[..most]);
        Poll::Ready(Ok(most))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        assert!(!self.0.borrow().is_shut, "flush after the end");
        if self.0.borrow_mut().empty_layer(cx) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.as_mut().poll_flush(cx))?;
        let mut wire = self.0.borrow_mut();
        if std::mem::take(&mut wire.delay_shutdown) {
            wire.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        wire.is_shut = true;
        Poll::Ready(Ok(()))
    }
}

struct Flag(AtomicBool);

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// What the visitor got. Header blocks are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Got {
    Head {
        stream: u32,
        status: u16,
        headers: Vec<(String, String)>,
        is_end: bool,
    },
    Data(u32, Vec<u8>, bool),
    Reset(u32, u32),
    Goaway(u32, u32),
    Window(u32, u32),
    Ping([u8; 8]),
    PingAck([u8; 8]),
    Settings(Vec<Setting>),
    SettingsAck,
}

type Tested = Connection<Io, Application, AnyFuture, AnyBody>;

pub struct Server {
    pub connection: Tested,
    wire: Rc<RefCell<Wire>>,
    flag: Arc<Flag>,
    pub now: Instant,
    pub ended: Option<Result<(), Error>>,
    pub encoder: Encoder,
    /// The text for a request that breaks a rule.
    pub words: Option<&'static [u8]>,
    decoder: Decoder,
}

impl Server {
    /// A connection after the first frames of both sides.
    pub fn new<F: Future<Output = Answer> + 'static>(
        application: impl FnMut(Request<Upload>) -> F + 'static,
    ) -> Self {
        let mut server = Self::silent(Limits::default(), application);
        server.send(PREFACE);
        server.frame(|output| write::settings(output, &[]));
        let got = server.got();
        assert!(matches!(got[0], Got::Settings(_)), "{got:?}");
        assert_eq!(
            got[1..],
            [Got::Window(0, (1 << 20) - 65_535), Got::SettingsAck]
        );
        server.frame(write::settings_ack);
        server
    }

    /// A connection whose visitor said nothing yet.
    pub fn silent<F: Future<Output = Answer> + 'static>(
        limits: Limits,
        mut application: impl FnMut(Request<Upload>) -> F + 'static,
    ) -> Self {
        let wire = Rc::new(RefCell::new(Wire {
            room: usize::MAX,
            ..Wire::default()
        }));
        let now = Instant::now();
        let application: Application = Box::new(move |request| Box::pin(application(request)));
        let mut server = Self {
            connection: Connection::new(Io(Rc::clone(&wire)), limits, now, application),
            wire,
            flag: Arc::new(Flag(AtomicBool::new(true))),
            now,
            ended: None,
            encoder: Encoder::default(),
            words: None,
            decoder: Decoder::default(),
        };
        server.run();
        server
    }

    /// Set up the connection in another way.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn change(self, change: impl FnOnce(Tested) -> Tested) -> Self {
        Self {
            connection: change(self.connection),
            ..self
        }
    }

    /// Poll as long as somebody wakes the connection.
    pub fn run(&mut self) {
        for _ in 0..100_000 {
            if !self.turn() {
                return;
            }
        }
        panic!("the connection never rests");
    }

    /// Poll once if somebody woke the connection. Returns whether that was so.
    pub fn turn(&mut self) -> bool {
        if self.ended.is_some() || !self.flag.0.swap(false, Ordering::SeqCst) {
            return false;
        }
        let waker = Waker::from(Arc::clone(&self.flag));
        let mut cx = Context::from_waker(&waker);
        let words = |reason| {
            let Unserved::Rule(refusal) = reason else {
                return None;
            };
            let mut answer = Response::new(Bytes::from_static(self.words?));
            *answer.status_mut() = status(refusal)?;
            Some(answer)
        };
        let polled = self
            .connection
            .poll_with_events(&mut cx, self.now, |_| {}, words);
        if let Poll::Ready(result) = polled {
            self.ended = Some(result);
        }
        true
    }

    /// Let time pass, and wake the connection at its deadlines.
    pub fn wait(&mut self, time: Duration) {
        let end = self.now + time;
        self.run();
        while self.ended.is_none() {
            let Some(deadline) = self.connection.deadline().filter(|&at| at <= end) else {
                break;
            };
            assert!(deadline >= self.now, "a deadline in the past");
            self.now = deadline;
            self.flag.0.store(true, Ordering::SeqCst);
            self.run();
            assert!(
                self.ended.is_some() || self.connection.deadline() != Some(deadline),
                "a deadline that stays"
            );
        }
        self.now = end;
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.queue(bytes);
        self.run();
    }

    /// Bytes that arrive while the connection does something else.
    pub fn queue(&mut self, bytes: &[u8]) {
        let mut wire = self.wire.borrow_mut();
        wire.to_server.extend(bytes);
        if let Some(reader) = wire.reader.take() {
            reader.wake();
        }
    }

    pub fn frame(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        let mut bytes = Vec::new();
        write(&mut bytes);
        self.send(&bytes);
    }

    /// The visitor closes its side.
    pub fn close(&mut self) {
        let mut wire = self.wire.borrow_mut();
        wire.is_closed = true;
        if let Some(reader) = wire.reader.take() {
            reader.wake();
        }
        drop(wire);
        self.run();
    }

    /// How many more bytes the socket takes.
    pub fn set_room(&mut self, room: usize) {
        let mut wire = self.wire.borrow_mut();
        wire.room = room;
        if let Some(writer) = wire.writer.take() {
            writer.wake();
        }
        drop(wire);
        self.run();
    }

    /// Once it has no more room, the socket takes 0 bytes instead of a wait.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn stop_taking(&mut self) {
        let mut wire = self.wire.borrow_mut();
        wire.full = Full::Nothing;
        if let Some(writer) = wire.writer.take() {
            writer.wake();
        }
        drop(wire);
        self.run();
    }

    /// Put a layer above the socket that has something of its own to say, as TLS does
    /// after a key update.
    pub fn add_layer(&mut self, message: &[u8]) {
        self.wire.borrow_mut().layer = Some(message.to_vec());
    }

    /// The bytes that wait in that layer.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn in_layer(&self) -> usize {
        self.wire.borrow().layer.as_ref().map_or(0, Vec::len)
    }

    /// A request in one block.
    pub fn request(&mut self, stream: u32, method: &str, path: &str, more: &[(&str, &str)]) {
        let bytes = self.head(stream, method, path, more, method == "GET");
        self.send(&bytes);
    }

    pub fn get(&mut self, stream: u32, path: &str) {
        self.request(stream, "GET", path, &[]);
    }

    pub fn head(
        &mut self,
        stream: u32,
        method: &str,
        path: &str,
        more: &[(&str, &str)],
        ends_stream: bool,
    ) -> Vec<u8> {
        let start = [
            (":method", method),
            (":scheme", "https"),
            (":authority", "example.com"),
            (":path", path),
        ];
        self.fields(stream, &[&start, more].concat(), ends_stream)
    }

    /// `HEADERS` with exactly these headers.
    pub fn fields(&mut self, stream: u32, fields: &[(&str, &str)], ends_stream: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        write::headers(&mut bytes, stream, ends_stream, MOST_PAYLOAD, |output| {
            let mut block = self.encoder.block(output);
            for (name, value) in fields {
                block.field(name.as_bytes(), value.as_bytes(), Indexing::Add);
            }
        });
        bytes
    }

    pub fn data(&mut self, stream: u32, text: &[u8], is_end: bool) {
        self.send(&data(stream, text, is_end));
    }

    pub fn open_window(&mut self, stream: u32, by: u32) {
        self.frame(|output| write::window_update(output, stream, by));
    }

    /// Give the connection at most this many bytes for each read.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn set_record(&mut self, record: usize) {
        self.wire.borrow_mut().record = Some(record);
    }

    /// How many bytes for the connection nobody read yet.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn unread(&self) -> usize {
        self.wire.borrow().to_server.len()
    }

    /// How many writes the visitor got since the last call.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn writes(&mut self) -> usize {
        std::mem::take(&mut self.wire.borrow_mut().writes)
    }

    pub fn has_bytes(&self) -> bool {
        !self.wire.borrow().to_visitor.is_empty()
    }

    pub fn is_shut(&self) -> bool {
        self.wire.borrow().is_shut
    }

    /// The same when the socket can have stopped inside of a frame.
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn got_whole(&mut self) -> Vec<Got> {
        let bytes = std::mem::take(&mut self.wire.borrow_mut().to_visitor);
        let (mut end, mut open) = (0, false);
        while let Some(head) = bytes[end..].first_chunk::<9>() {
            let head = Head::read(*head);
            let next = end + 9 + head.length as usize;
            if next > bytes.len() {
                break;
            }
            end = next;
            open = matches!(head.kind, 1 | 9) && head.flags & 4 == 0;
        }
        // The parts of one header block leave together here.
        let end = if open { 0 } else { end };
        let got = self.read(&bytes[..end]);
        self.wire.borrow_mut().to_visitor = bytes[end..].to_vec();
        got
    }

    /// The bytes that arrived since the last look, for [`Self::read`].
    #[allow(dead_code, reason = "not every user of this file needs it")]
    pub fn bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.wire.borrow_mut().to_visitor)
    }

    /// Everything that arrived since the last look.
    pub fn got(&mut self) -> Vec<Got> {
        let bytes = std::mem::take(&mut self.wire.borrow_mut().to_visitor);
        self.read(&bytes)
    }

    pub fn read(&mut self, bytes: &[u8]) -> Vec<Got> {
        let Reading {
            frames,
            is_open,
            end,
        } = read_frames([&[0, 0, 0, 4, 0, 0, 0, 0, 0], bytes], 1 << 20);
        // Every look is a new reader, and that wants SETTINGS first.
        let frames = frames.into_iter().skip(1);
        assert!(!is_open && end.is_none(), "{end:?}");
        let mut got: Vec<Got> = Vec::new();
        let mut block = Vec::new();
        for frame in frames {
            let (bytes, ends_block) = match frame {
                Seen::Headers {
                    stream,
                    block,
                    ends_block,
                    ends_stream,
                } => {
                    got.push(Got::Head {
                        stream,
                        status: 0,
                        headers: Vec::new(),
                        is_end: ends_stream,
                    });
                    (block, ends_block)
                }
                Seen::Continuation(_, bytes, ends_block) => (bytes, ends_block),
                frame => {
                    got.push(plain(frame));
                    continue;
                }
            };
            block.extend(bytes);
            if ends_block {
                let fields = read_block(&mut self.decoder, &std::mem::take(&mut block)).unwrap();
                let Some(Got::Head {
                    status, headers, ..
                }) = got.last_mut()
                else {
                    panic!("no head");
                };
                let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
                *status = text(&fields[0].value).parse().unwrap();
                let fields = fields[1..].iter();
                *headers = fields
                    .map(|field| (text(&field.name), text(&field.value)))
                    .collect();
            }
        }
        got
    }

    /// The bytes of a body that arrived, and whether it ended. Drops all other frames.
    pub fn body(&mut self, id: u32) -> (usize, bool) {
        let (mut size, mut has_end) = (0, false);
        for got in self.got() {
            match got {
                Got::Data(stream, text, is_end) if stream == id => {
                    size += text.len();
                    has_end |= is_end;
                }
                _ => {}
            }
        }
        (size, has_end)
    }

    /// Why the connection ended, after the visitor closed it too.
    pub fn end(&mut self) -> Result<(), Error> {
        self.close();
        self.ended.take().expect("the connection goes on")
    }
}

fn plain(frame: Seen) -> Got {
    match frame {
        Seen::Data {
            stream,
            text,
            ends_stream,
            ..
        } => Got::Data(stream, text, ends_stream),
        Seen::Reset(stream, code) => Got::Reset(stream, code),
        Seen::Goaway(last, code) => Got::Goaway(last, code),
        Seen::WindowUpdate(stream, by) => Got::Window(stream, by),
        Seen::Ping(bytes) => Got::Ping(bytes),
        Seen::PingAck(bytes) => Got::PingAck(bytes),
        Seen::Settings(settings) => Got::Settings(settings),
        Seen::SettingsAck => Got::SettingsAck,
        other => panic!("{other:?} from a server"),
    }
}

/// A `DATA` frame.
pub fn data(stream: u32, text: &[u8], is_end: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let length = u32::try_from(text.len()).unwrap();
    write::data(&mut bytes, stream, length, is_end);
    bytes.extend_from_slice(text);
    bytes
}

/// A frame of any kind.
pub fn raw(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let mut bytes = length[1..].to_vec();
    bytes.extend([kind, flags]);
    bytes.extend(stream.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// A body in parts, that can wait, go on later or break.
#[derive(Clone, Default)]
pub struct Tap(Rc<RefCell<Flow>>);

#[derive(Default)]
struct Flow {
    parts: VecDeque<Result<Bytes, AnyError>>,
    is_complete: bool,
    length: Option<u64>,
    asked: usize,
    waker: Option<Waker>,
}

impl Tap {
    pub fn with_length(length: u64) -> Self {
        let tap = Self::default();
        tap.0.borrow_mut().length = Some(length);
        tap
    }

    fn change(&self, change: impl FnOnce(&mut Flow)) {
        let mut flow = self.0.borrow_mut();
        change(&mut flow);
        if let Some(waker) = flow.waker.take() {
            waker.wake();
        }
    }

    pub fn give(&self, part: impl Into<Bytes>) {
        self.change(|flow| flow.parts.push_back(Ok(part.into())));
    }

    pub fn fail(&self) {
        self.change(|flow| flow.parts.push_back(Err("broken".into())));
    }

    pub fn finish(&self) {
        self.change(|flow| flow.is_complete = true);
    }

    /// How many parts were asked for and came.
    pub fn asked(&self) -> usize {
        self.0.borrow().asked
    }

    /// The connection still has the body.
    pub fn is_held(&self) -> bool {
        Rc::strong_count(&self.0) > 1
    }

    pub fn answer(&self) -> Answer {
        Response::new(Box::pin(self.clone()))
    }
}

impl Body for Tap {
    type Data = Bytes;
    type Error = AnyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Part<Bytes>, AnyError>>> {
        let mut flow = self.0.borrow_mut();
        if let Some(part) = flow.parts.pop_front() {
            flow.asked += 1;
            return Poll::Ready(Some(part.map(Part::data)));
        }
        if flow.is_complete {
            return Poll::Ready(None);
        }
        flow.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn size_hint(&self) -> SizeHint {
        let length = self.0.borrow().length;
        length.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

/// An answer with a body that is there.
pub fn whole(body: impl Into<Bytes>) -> Answer {
    let body = body.into();
    let tap = Tap::with_length(body.len() as u64);
    if !body.is_empty() {
        tap.give(body);
    }
    tap.finish();
    tap.answer()
}

/// The next part of an upload.
pub async fn part(upload: &mut Upload) -> Option<Result<Bytes, pitu_http::visitor::Error>> {
    let next = std::future::poll_fn(|cx| Pin::new(&mut *upload).poll_frame(cx)).await;
    next.map(|part| part.map(|part| part.into_data().unwrap()))
}

/// All of an upload.
pub async fn collect(upload: &mut Upload) -> Result<Vec<u8>, pitu_http::visitor::Error> {
    let mut all = Vec::new();
    while let Some(next) = part(upload).await {
        all.extend_from_slice(&next?);
    }
    Ok(all)
}

/// Answers `/size/N` with N bytes, `/never` not at all, and others with their body.
pub async fn usual(request: Request<Upload>) -> Answer {
    let path = request.uri().path().to_owned();
    if let Some(size) = path.strip_prefix("/size/") {
        return whole(vec![b'x'; size.parse().unwrap()]);
    }
    if path == "/never" {
        return std::future::pending().await;
    }
    match collect(&mut request.into_body()).await {
        Ok(body) => whole(body),
        Err(_) => std::future::pending().await,
    }
}

#[test]
fn a_shutdown_that_has_to_wait_finishes_only_once() {
    let mut server = Server::new(usual);
    server.wire.borrow_mut().delay_shutdown = true;
    server.frame(|out| write::goaway(out, 0, pitu_http::http2::frame::Code::NoError));
    assert_eq!(server.got(), [Got::Goaway(0, 0)]);
    assert!(!server.is_shut() && server.ended.is_none());
    server.set_room(1024);
    assert!(server.is_shut() && server.ended.is_none());
    server.send(b"late");
    server.end().unwrap();
}
