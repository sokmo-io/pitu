//! A whole connection, with visitors that are slow, leave, or do not wait.

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::future::pending;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, Response};
use http_body::{Body, Frame};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full};
use pitu_http::Refusal;
use pitu_http::request::Limits;
use pitu_http::visitor::{Connection, Error, Next, Upload};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use crate::hostile::{Random, requests};
use crate::invariants::{End, read};

type Answer = Response<UnsyncBoxBody<Bytes, Error>>;

fn never(error: Infallible) -> Error {
    match error {}
}

fn text(body: impl Into<Bytes>) -> Answer {
    Response::new(Full::new(body.into()).map_err(never).boxed_unsync())
}

fn empty(status: u16) -> Answer {
    let empty = Empty::new().map_err(never).boxed_unsync();
    Response::builder().status(status).body(empty).unwrap()
}

/// A body without a length, in these parts.
fn parts(parts: &[&'static str]) -> Answer {
    let frames: Vec<_> = parts
        .iter()
        .map(|part| Bytes::from_static(part.as_bytes()))
        .collect();
    Response::new(Parts(frames).map_err(never).boxed_unsync())
}

/// Everything that is there comes at once.
struct Parts(Vec<Bytes>);

impl Body for Parts {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.0.is_empty() {
            return Poll::Ready(None);
        }
        Poll::Ready(Some(Ok(Frame::data(self.0.remove(0)))))
    }
}

/// Polls a connection only when it was woken. The visitor of a test often runs in the
/// same task, and would hide that nobody wakes the connection.
struct Woken<F> {
    connection: Pin<Box<F>>,
    news: Arc<News>,
}

struct News {
    is_there: AtomicBool,
    task: Waker,
}

impl Wake for News {
    fn wake(self: Arc<Self>) {
        self.is_there.store(true, Ordering::SeqCst);
        self.task.wake_by_ref();
    }
}

async fn woken<F: Future>(connection: F) -> F::Output {
    let task = std::future::poll_fn(|cx| Poll::Ready(cx.waker().clone())).await;
    let is_there = AtomicBool::new(true);
    let news = Arc::new(News { is_there, task });
    let connection = Box::pin(connection);
    Woken { connection, news }.await
}

impl<F: Future> Future for Woken<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<F::Output> {
        if !self.news.is_there.swap(false, Ordering::SeqCst) {
            return Poll::Pending;
        }
        let waker = Waker::from(Arc::clone(&self.news));
        let mut cx = Context::from_waker(&waker);
        self.connection.as_mut().poll(&mut cx)
    }
}

/// Answer every request of a connection. Returns why it ended.
async fn serve<S, F>(io: S, application: impl FnMut(Request<Upload>) -> F) -> Result<(), Error>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: Future<Output = Answer>,
{
    woken(serve_all(io, application)).await
}

async fn serve_all<S, F>(
    io: S,
    mut application: impl FnMut(Request<Upload>) -> F,
) -> Result<(), Error>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: Future<Output = Answer>,
{
    let mut connection = Connection::new(io, Limits::default());
    let result = async {
        while let Some(head) = connection.head().await? {
            if connection.answer(head, &mut application).await? != Next::Request {
                break;
            }
        }
        Ok(())
    };
    let result = result.await;
    if !matches!(result, Err(Error::Left | Error::Io(_) | Error::Body(_))) {
        connection.close().await?;
    }
    result
}

/// Send bytes at once and read until the connection ends or falls silent.
async fn say<F>(
    bytes: &str,
    application: impl FnMut(Request<Upload>) -> F,
) -> (String, Option<Result<(), Error>>)
where
    F: Future<Output = Answer>,
{
    let (mut visitor, io) = duplex(1 << 20);
    visitor.write_all(bytes.as_bytes()).await.unwrap();
    let mut heard = Vec::new();
    let mut serving = pin!(serve(io, application));
    let mut result = None;
    let talking = async {
        tokio::select! {
            ended = &mut serving => result = Some(ended),
            _ = visitor.read_to_end(&mut heard) => {}
        }
    };
    let _ = timeout(Duration::from_secs(60), talking).await;
    if result.is_none() {
        // It said goodbye and waits for the visitor to do the same.
        let _ = visitor.shutdown().await;
        result = timeout(Duration::from_secs(60), serving).await.ok();
    }
    let _ = timeout(Duration::from_secs(1), visitor.read_to_end(&mut heard)).await;
    (String::from_utf8(heard).unwrap(), result)
}

const GET: &str = "GET / HTTP/1.1\r\nHost: a\r\n\r\n";
const LAST: &str = "GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";

async fn echo(request: Request<Upload>) -> Answer {
    let path = request.uri().path().to_owned();
    match request.into_body().collect().await {
        Ok(body) => text(format!("{path} {:?}", body.to_bytes())),
        Err(_) => empty(400),
    }
}

#[tokio::test(start_paused = true)]
async fn requests_that_do_not_wait_are_answered_in_order() {
    let request = "POST /1 HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\n\r\nab\
        POST /2 HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nc\r\n0\r\n\r\n\
        \r\nGET /3 HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\nGET /4 HTTP/1.1\r\nHost: a\r\n\r\n";
    let (heard, result) = say(request, echo).await;
    assert_eq!(
        heard,
        "HTTP/1.1 200 OK\r\ncontent-length: 8\r\n\r\n/1 b\"ab\"\
         HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\n/2 b\"c\"\
         HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 6\r\n\r\n/3 b\"\""
    );
    assert!(matches!(result, Some(Ok(()))), "{result:?}");
}

type Make = Box<dyn Fn() -> Answer>;

const NEW: &str = "GET / HTTP/1.1\r\nHost: a\r\n";
const HEAD: &str = "HEAD / HTTP/1.1\r\nHost: a\r\n";
const OLD: &str = "GET / HTTP/1.0\r\n";
const OLD_KEEP: &str = "GET / HTTP/1.0\r\nConnection: keep-alive\r\n";

fn with(mut answer: Answer, name: &'static str, value: &'static str) -> Answer {
    answer.headers_mut().append(name, value.parse().unwrap());
    answer
}

/// A request, the answer of the application, what the visitor hears of it, and
/// whether the connection goes on.
fn forms() -> Vec<(&'static str, Make, &'static str, bool)> {
    vec![
        (
            NEW,
            Box::new(|| text("ab")),
            "200 OK\r\ncontent-length: 2\r\n\r\nab",
            true,
        ),
        (
            NEW,
            Box::new(|| text("")),
            "200 OK\r\ncontent-length: 0\r\n\r\n",
            true,
        ),
        (
            NEW,
            Box::new(|| parts(&["ab", "", "c"])),
            "200 OK\r\ntransfer-encoding: chunked\r\n\r\n2\r\nab\r\n1\r\nc\r\n0\r\n\r\n",
            true,
        ),
        (
            OLD,
            Box::new(|| parts(&["ab", "c"])),
            "200 OK\r\nconnection: close\r\n\r\nabc",
            false,
        ),
        (
            OLD,
            Box::new(|| text("ab")),
            "200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nab",
            false,
        ),
        (
            OLD_KEEP,
            Box::new(|| text("ab")),
            "200 OK\r\nconnection: keep-alive\r\ncontent-length: 2\r\n\r\nab",
            true,
        ),
        // Without a body, but with the length that GET would have.
        (
            HEAD,
            Box::new(|| text("ab")),
            "200 OK\r\ncontent-length: 2\r\n\r\n",
            true,
        ),
        (
            HEAD,
            Box::new(|| with(empty(200), "content-length", "9")),
            "200 OK\r\ncontent-length: 9\r\n\r\n",
            true,
        ),
        (HEAD, Box::new(|| parts(&["ab"])), "200 OK\r\n\r\n", true),
        (
            NEW,
            Box::new(|| with(empty(304), "content-length", "9")),
            "304 Not Modified\r\ncontent-length: 9\r\n\r\n",
            true,
        ),
        // 204 states no length at all.
        (
            NEW,
            Box::new(|| with(empty(204), "content-length", "0")),
            "204 No Content\r\n\r\n",
            true,
        ),
        // Where the answer ends is not up to the application.
        (
            NEW,
            Box::new(|| with(text("ab"), "transfer-encoding", "gzip")),
            "200 OK\r\ncontent-length: 2\r\n\r\nab",
            true,
        ),
        (
            NEW,
            Box::new(|| with(text("ab"), "connection", "close")),
            "200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nab",
            false,
        ),
    ]
}

#[tokio::test(start_paused = true)]
async fn the_answer_has_the_form_that_the_visitor_can_read() {
    for (request, make, expected, stays) in forms() {
        let next = if stays { GET } else { "" };
        let served = Cell::new(0);
        let (heard, _) = say(&format!("{request}\r\n{next}"), |_| {
            served.set(served.get() + 1);
            let answer = if served.get() == 1 {
                make()
            } else {
                text("next")
            };
            async { answer }
        })
        .await;
        let heard = heard.strip_prefix("HTTP/1.1 ").unwrap();
        assert!(heard.starts_with(expected), "{heard:?} is not {expected:?}");
        let rest = &heard[expected.len()..];
        assert_eq!(rest.is_empty(), !stays, "{expected:?} {rest:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_with_two_readings_never_leaves() {
    for (length, body, sent) in [
        // Known before the first byte.
        ("3", text("ab"), ""),
        ("1", text("ab"), ""),
        ("2, 3", text("ab"), ""),
        ("x", text("ab"), ""),
        // Found on the way, and then the connection ends without a complete answer.
        ("3", parts(&["ab"]), "ab"),
        ("3", parts(&["ab", "cd"]), "ab"),
    ] {
        let mut answer = Some(body);
        let (heard, result) = say(&GET.repeat(2), |_| {
            let mut answer = answer.take().expect("no second request");
            let value = length.parse().unwrap();
            answer.headers_mut().insert("content-length", value);
            async { answer }
        })
        .await;
        let body = heard.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        assert_eq!(body, sent, "{length}");
        let expected = matches!(result, Some(Err(Error::Answer(_)))) && heard.is_empty();
        assert!(
            expected || matches!(result, Some(Err(Error::Body(_)))),
            "{result:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_request_is_the_last_one() {
    for (request, code, refusal) in [
        ("GET / HTTP/1.1\r\n\r\n", "400 Bad Request", Refusal::Host),
        (
            "GET / HTTP/3.0\r\n\r\n",
            "505 HTTP Version Not Supported",
            Refusal::Version,
        ),
    ] {
        let (heard, result) = say(&format!("{GET}{request}{GET}"), echo).await;
        let (first, second) = heard.split_at(heard.rfind("HTTP/1.1").unwrap());
        assert!(first.starts_with("HTTP/1.1 200"), "{heard}");
        let end = "\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
        assert_eq!(second, format!("HTTP/1.1 {code}{end}"));
        assert!(matches!(result, Some(Err(Error::Refused(found))) if found == refusal));
    }
    // HTTP/2 gets no answer that it could not read.
    let (heard, _) = say("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", echo).await;
    assert_eq!(heard, "");
}

#[tokio::test(start_paused = true)]
async fn a_broken_chunk_reaches_the_application_as_an_error() {
    let request = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nx\r\n";
    let (heard, _) = say(&format!("{request}{GET}"), echo).await;
    let expected = "HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
    assert_eq!(heard, expected);
}

/// Read until `end` was heard.
async fn hear(visitor: &mut (impl AsyncReadExt + Unpin), end: &str) -> String {
    let mut heard = Vec::new();
    while !heard.ends_with(end.as_bytes()) {
        let mut byte = [0];
        let read = timeout(Duration::from_secs(5), visitor.read_exact(&mut byte)).await;
        let heard_so_far = String::from_utf8_lossy(&heard);
        read.unwrap_or_else(|_| panic!("silent after {heard_so_far:?}"))
            .unwrap();
        heard.push(byte[0]);
    }
    String::from_utf8(heard).unwrap()
}

const EXPECT: &str =
    "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n";

#[tokio::test(start_paused = true)]
async fn the_word_to_go_on_comes_when_the_application_reads() {
    let (mut visitor, io) = duplex(1024);
    let reads = Rc::new(Cell::new(false));
    let seen = Rc::clone(&reads);
    let application = move |request: Request<Upload>| {
        let reads = Rc::clone(&reads);
        async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            reads.set(true);
            echo(request).await
        }
    };
    let talking = async {
        visitor.write_all(EXPECT.as_bytes()).await.unwrap();
        let mut byte = [0];
        let early = timeout(Duration::from_millis(900), visitor.read_exact(&mut byte)).await;
        assert!(early.is_err() && !seen.get());
        assert_eq!(
            hear(&mut visitor, "\r\n\r\n").await,
            "HTTP/1.1 100 Continue\r\n\r\n"
        );
        visitor.write_all(b"ab").await.unwrap();
        assert!(
            hear(&mut visitor, "/ b\"ab\"")
                .await
                .starts_with("HTTP/1.1 200")
        );
        drop(visitor);
    };
    let (result, ()) = tokio::join!(serve(io, application), talking);
    assert!(result.is_ok());
}

#[tokio::test(start_paused = true)]
async fn the_word_to_go_on_is_left_out_when_nobody_needs_it() {
    // The body is there already.
    let (heard, _) = say(&format!("{EXPECT}ab{LAST}"), echo).await;
    assert!(!heard.contains("100 Continue"), "{heard}");
    assert_eq!(heard.matches("HTTP/1.1 200").count(), 2);
    // The application does not want it. The visitor may send it or not, so the next
    // bytes could be both.
    let (heard, _) = say(EXPECT, |_| async { empty(403) }).await;
    let expected = "HTTP/1.1 403 Forbidden\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
    assert_eq!(heard, expected);
}

/// The upload is the answer, so it is read after the head of the answer left.
#[tokio::test(start_paused = true)]
async fn the_word_to_go_on_is_never_inside_an_answer() {
    let (mut visitor, io) = duplex(1024);
    let application =
        |request: Request<Upload>| async { Response::new(request.into_body().boxed_unsync()) };
    let talking = async {
        visitor.write_all(EXPECT.as_bytes()).await.unwrap();
        let mut heard = hear(&mut visitor, "\r\n\r\n").await;
        // Nobody told the visitor to go on, and it may do so all the same.
        tokio::time::sleep(Duration::from_secs(1)).await;
        visitor.write_all(b"ab").await.unwrap();
        visitor.read_to_string(&mut heard).await.unwrap();
        drop(visitor);
        heard
    };
    let both = async { tokio::join!(serve(io, application), talking) };
    let (result, heard) = timeout(Duration::from_secs(9), both)
        .await
        .expect("it ends");
    assert!(result.is_ok(), "{result:?}");
    let expected = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 2\r\n\r\nab";
    assert_eq!(heard, expected);
}

/// The visitor does not listen, so only a part of the word fits. Then the application
/// gives up.
#[tokio::test(start_paused = true)]
async fn an_answer_never_cuts_the_word_to_go_on() {
    let word = "HTTP/1.1 100 Continue\r\n\r\n";
    let first = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nab";
    let last = "HTTP/1.1 408 Request Timeout\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
    for fits in 0..=word.len() {
        let (mut visitor, io) = duplex(first.len() + fits);
        let application = |request: Request<Upload>| async move {
            if request.method() == "GET" {
                return text("ab");
            }
            let mut upload = request.into_body();
            let part = timeout(Duration::from_secs(1), upload.frame()).await;
            assert!(part.is_err());
            empty(408)
        };
        let talking = async {
            let both = format!("{GET}{EXPECT}");
            visitor.write_all(both.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            if fits > 0 {
                visitor.write_all(b"abnonsense\r\n\r\n").await.unwrap();
            }
            let mut heard = String::new();
            visitor.read_to_string(&mut heard).await.unwrap();
            drop(visitor);
            heard
        };
        let both = async { tokio::join!(serve(io, application), talking) };
        let (_, heard) = timeout(Duration::from_secs(9), both)
            .await
            .expect("it ends");
        // A word that did not start is not needed any more.
        let word = if fits == 0 { "" } else { word };
        // With it the visitor sends its body, and then this is not the last answer. The
        // word is not repeated before the next one.
        let end = if fits == 0 {
            last
        } else {
            "HTTP/1.1 408 Request Timeout\r\ncontent-length: 0\r\n\r\n\
             HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
        };
        assert_eq!(heard, format!("{first}{word}{end}"), "{fits} bytes fit");
    }
}

/// The same when the answer cannot be written, and the caller refuses the request.
#[tokio::test(start_paused = true)]
async fn a_refusal_never_cuts_the_word_to_go_on() {
    let word = "HTTP/1.1 100 Continue\r\n\r\n";
    let first = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nab";
    let last = "HTTP/1.1 502 Bad Gateway\r\nconnection: close\r\ncontent-length: 0\r\n\r\n";
    for fits in 0..=word.len() {
        let (mut visitor, io) = duplex(first.len() + fits);
        let mut connection = Connection::new(io, Limits::default());
        let serving = woken(async {
            while let Some(head) = connection.head().await.unwrap() {
                let application = |request: Request<Upload>| async move {
                    if request.method() == "GET" {
                        return text("ab");
                    }
                    let mut upload = request.into_body();
                    let part = timeout(Duration::from_secs(1), upload.frame()).await;
                    assert!(part.is_err());
                    // Nobody asked to switch.
                    empty(101)
                };
                match connection.answer(head, application).await {
                    Ok(Next::Request) => {}
                    Err(Error::Answer(_)) => {
                        let refusal = http::StatusCode::BAD_GATEWAY;
                        connection.refuse(refusal).await.unwrap();
                        break;
                    }
                    other => panic!("{other:?}"),
                }
            }
            connection.close().await.unwrap();
        });
        let talking = async {
            let both = format!("{GET}{EXPECT}");
            visitor.write_all(both.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            let mut heard = String::new();
            visitor.read_to_string(&mut heard).await.unwrap();
            drop(visitor);
            heard
        };
        let both = async { tokio::join!(serving, talking) };
        let ((), heard) = timeout(Duration::from_secs(9), both)
            .await
            .expect("it ends");
        let word = if fits == 0 { "" } else { word };
        assert_eq!(heard, format!("{first}{word}{last}"), "{fits} bytes fit");
    }
}

#[tokio::test(start_paused = true)]
async fn an_early_answer_ends_the_connection_only_if_much_is_missing() {
    let post =
        |length: usize| format!("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: {length}\r\n\r\n");
    let refuse = |_| async { empty(403) };
    // The rest is there.
    let all = "x".repeat(10_000);
    let (heard, _) = say(&format!("{}{all}{LAST}", post(10_000)), refuse).await;
    assert_eq!(heard.matches("HTTP/1.1 403").count(), 2);
    // Some of it is not, or it is a lot, and then nobody looks for a request behind it.
    let much = 300_000;
    for (length, sent, behind) in [(10_000, 9_999, ""), (much, much, LAST)] {
        let request = format!("{}{}{behind}", post(length), "x".repeat(sent));
        let (heard, result) = say(&request, refuse).await;
        assert_eq!(heard.matches("HTTP/1.1 403").count(), 1);
        assert!(matches!(result, Some(Ok(()))), "{result:?}");
    }
}

#[tokio::test]
async fn a_visitor_who_is_still_sending_hears_the_answer() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = async {
        let (io, _) = listener.accept().await.unwrap();
        serve(io, |_| async { text("too much") }).await.unwrap();
    };
    let talking = async {
        let mut visitor = TcpStream::connect(address).await.unwrap();
        let post = "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 8000000\r\n\r\n";
        visitor.write_all(post.as_bytes()).await.unwrap();
        // Everything goes out before the visitor listens. Without the wait at the
        // end, the system would drop the answer.
        for _ in 0..8 {
            visitor.write_all(&vec![b'x'; 1_000_000]).await.unwrap();
        }
        let mut heard = String::new();
        visitor.read_to_string(&mut heard).await.unwrap();
        assert!(heard.ends_with("too much"), "{heard}");
    };
    tokio::join!(serving, talking);
}

/// Notices when it is dropped.
struct Work(Rc<Cell<bool>>);

impl Drop for Work {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

#[tokio::test(start_paused = true)]
async fn the_work_stops_when_the_visitor_leaves() {
    let post = "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nab";
    // While the application works, in the middle of an upload, and of a head.
    for (request, starts) in [(GET, true), (post, true), ("GET / HT", false)] {
        let (mut visitor, io) = duplex(1024);
        visitor.write_all(request.as_bytes()).await.unwrap();
        let stopped = Rc::new(Cell::new(false));
        let work = Rc::clone(&stopped);
        let asked = Rc::new(Cell::new(false));
        let asks = Rc::clone(&asked);
        let application = move |request: Request<Upload>| {
            asks.set(true);
            let work = Work(Rc::clone(&work));
            async move {
                let _work = work;
                let _ = request.into_body().collect().await;
                pending().await
            }
        };
        let leaving = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(!stopped.get());
            drop(visitor);
        };
        let (result, ()) = tokio::join!(serve(io, application), leaving);
        assert!(matches!(result, Err(Error::Left)), "{result:?}");
        assert_eq!((asked.get(), stopped.get()), (starts, starts));
    }
}

#[tokio::test(start_paused = true)]
async fn a_visitor_who_does_not_read_holds_back_the_answer() {
    struct Endless(Arc<AtomicUsize>);
    impl Body for Endless {
        type Data = Bytes;
        type Error = Infallible;
        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            self.0.fetch_add(1000, Ordering::Relaxed);
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&[b'x'; 1000])))))
        }
    }
    let (mut visitor, io) = duplex(1000);
    visitor.write_all(GET.as_bytes()).await.unwrap();
    let made = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&made);
    let application = move |_| {
        let body = Endless(Arc::clone(&count)).map_err(never).boxed_unsync();
        async { Response::new(body) }
    };
    let waiting = timeout(Duration::from_secs(60), serve(io, application));
    assert!(waiting.await.is_err());
    let made = made.load(Ordering::Relaxed);
    assert!(made <= 20_000, "{made} bytes");
}

/// Memory from the application that counts while somebody holds it.
struct Held(Vec<u8>, Arc<AtomicUsize>);

impl Held {
    fn bytes(content: &str, count: &Arc<AtomicUsize>) -> Bytes {
        count.fetch_add(1, Ordering::Relaxed);
        Bytes::from_owner(Self(content.into(), Arc::clone(count)))
    }
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.1.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The headers of an answer point into all that was read with them, and a part that left
/// is only a pointer to nothing. Neither may stay for as long as a slow visitor takes.
#[tokio::test(start_paused = true)]
async fn what_the_stream_took_is_not_held_as_well() {
    struct Slow(Option<Bytes>);
    impl Body for Slow {
        type Data = Bytes;
        type Error = Infallible;
        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            let part = self.0.take().map(|part| Some(Ok(Frame::data(part))));
            part.map_or(Poll::Pending, Poll::Ready)
        }
    }
    let (mut visitor, io) = duplex(100);
    // It takes the whole answer at once, as TLS does.
    let io = tokio::io::BufStream::with_capacity(1000, 100_000, io);
    visitor.write_all(GET.as_bytes()).await.unwrap();
    let held = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&held);
    let application = move |_| {
        let part = Held::bytes(&"x".repeat(10_000), &count);
        let mut answer = Response::new(Slow(Some(part)).map_err(never).boxed_unsync());
        let value = HeaderValue::from_maybe_shared(Held::bytes("a", &count)).unwrap();
        answer.headers_mut().insert("x-a", value);
        async { answer }
    };
    let talking = async {
        hear(&mut visitor, "\r\n\r\n").await;
        assert_eq!(held.load(Ordering::Relaxed), 0);
    };
    tokio::select! {
        result = serve(io, application) => panic!("{result:?}"),
        () = talking => {}
    }
}

#[tokio::test(start_paused = true)]
async fn a_large_answer_arrives_whole() {
    // Below and above the size that is copied, and far more than one write takes.
    for (size, count) in [
        (1, 30_000),
        (3_000, 40),
        (4_096, 20),
        (4_097, 20),
        (90_000, 3),
    ] {
        for length in [None, Some(size * count)] {
            let (mut visitor, io) = duplex(777);
            visitor.write_all(LAST.as_bytes()).await.unwrap();
            let application = |_| {
                let part = Bytes::from(vec![b'x'; size]);
                let body = Parts(vec![part; count]).map_err(never).boxed_unsync();
                let mut answer = Response::new(body);
                if let Some(length) = length {
                    answer.headers_mut().insert("content-length", length.into());
                }
                async { answer }
            };
            let talking = async {
                let mut heard = Vec::new();
                visitor.read_to_end(&mut heard).await.unwrap();
                drop(visitor);
                heard
            };
            let (result, heard) = tokio::join!(serve(io, application), talking);
            assert!(result.is_ok(), "{result:?}");
            let bytes = heard
                .iter()
                .map(|&byte| usize::from(byte == b'x'))
                .sum::<usize>();
            assert_eq!(bytes, size * count, "{count} parts of {size}, {length:?}");
            let last = if length.is_some() {
                "x"
            } else {
                "x\r\n0\r\n\r\n"
            };
            assert!(heard.ends_with(last.as_bytes()));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_end_of_a_chunk_leaves_before_the_next_chunk() {
    let start = "HTTP/1.1 200 OK\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n";
    let large = "x".repeat(5_000);
    // Nothing follows, or a part that is copied, or one that is not.
    for second in ["", "world", &"y".repeat(5_000)] {
        let first = format!("{start}1388\r\n{large}");
        let next = if second.is_empty() {
            String::new()
        } else {
            format!("{:x}\r\n{second}\r\n", second.len())
        };
        let expected = format!("{first}\r\n{next}0\r\n\r\n");
        // How much of the end the stream has room for.
        for fits in 0..=2 {
            let (mut visitor, io) = duplex(first.len() + fits);
            let application = |_| {
                let parts = [&large[..], second].into_iter();
                let parts = parts.filter(|part| !part.is_empty());
                let parts = parts.map(|part| Bytes::copy_from_slice(part.as_bytes()));
                let body = Parts(parts.collect()).map_err(never).boxed_unsync();
                async move { Response::new(body) }
            };
            let talking = async {
                visitor.write_all(LAST.as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut heard = String::new();
                visitor.read_to_string(&mut heard).await.unwrap();
                drop(visitor);
                heard
            };
            let both = async { tokio::join!(serve(io, application), talking) };
            let (result, heard) = timeout(Duration::from_secs(9), both)
                .await
                .expect("it ends");
            assert!(result.is_ok(), "{result:?}");
            let place = heard.bytes().zip(expected.bytes());
            let place = place.take_while(|(one, other)| one == other).count();
            let is_same = heard == expected;
            let rest: String = heard[place..].chars().take(20).collect();
            assert!(is_same, "{fits} bytes fit, other at {place}: {rest:?}");
        }
    }
}

/// Notices how much was read from it.
async fn left_in(visitor: &mut DuplexStream) -> bool {
    timeout(
        Duration::from_secs(1),
        visitor.write_all(&vec![b'x'; 200_000]),
    )
    .await
    .is_err()
}

#[tokio::test(start_paused = true)]
async fn an_application_that_does_not_read_holds_back_the_upload() {
    let (mut visitor, io) = duplex(64 * 1024);
    let post = "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1000000\r\n\r\n";
    visitor.write_all(post.as_bytes()).await.unwrap();
    let application = |request: Request<Upload>| async move {
        // One part, and then never again.
        let mut upload = request.into_body();
        let _ = upload.frame().await;
        let _upload = upload;
        pending().await
    };
    let mut serving = pin!(serve(io, application));
    tokio::select! {
        _ = &mut serving => panic!("it ended"),
        blocked = left_in(&mut visitor) => assert!(blocked),
    }
}

#[tokio::test(start_paused = true)]
async fn upload_and_answer_can_go_on_at_the_same_time() {
    let (mut visitor, io) = duplex(1024);
    let post =
        "POST / HTTP/1.1\r\nHost: a\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n";
    visitor.write_all(post.as_bytes()).await.unwrap();
    // The upload comes back as the answer.
    let application =
        |request: Request<Upload>| async move { Response::new(request.into_body().boxed_unsync()) };
    let talking = async {
        hear(&mut visitor, "\r\n\r\n").await;
        for part in ["a", "bc"] {
            let part = format!("{}\r\n{part}\r\n", part.len());
            visitor.write_all(part.as_bytes()).await.unwrap();
            assert_eq!(hear(&mut visitor, &part).await, part);
        }
        visitor.write_all(b"0\r\n\r\n").await.unwrap();
        hear(&mut visitor, "0\r\n\r\n").await;
        drop(visitor);
    };
    let (result, ()) = tokio::join!(serve(io, application), talking);
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test(start_paused = true)]
async fn an_upload_can_be_read_by_another_task() {
    let (mut visitor, io) = duplex(1024);
    let application = |request: Request<Upload>| async move {
        let reading = tokio::spawn(request.into_body().collect());
        text(reading.await.unwrap().unwrap().to_bytes())
    };
    let talking = async {
        let post =
            "POST / HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 4000\r\n\r\n";
        visitor.write_all(post.as_bytes()).await.unwrap();
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(1)).await;
            visitor.write_all(&[b'x'; 100]).await.unwrap();
        }
        hear(&mut visitor, &"x".repeat(4000)).await;
        drop(visitor);
    };
    let (result, ()) = tokio::join!(serve(io, application), talking);
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test(start_paused = true)]
async fn an_upload_that_is_kept_says_whether_it_was_whole() {
    let post = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n";
    for (end, whole) in [("0\r\n\r\n", true), ("", false)] {
        let kept = RefCell::new(None);
        let application = |request: Request<Upload>| async {
            let mut upload = request.into_body();
            let part = upload.frame().await.unwrap().unwrap();
            assert_eq!(part.into_data().unwrap(), "ab");
            *kept.borrow_mut() = Some(upload);
            text("ab")
        };
        say(&format!("{post}{end}"), application).await;
        let mut upload = kept.take().unwrap();
        let last = upload.frame().await;
        assert!(if whole {
            last.is_none()
        } else {
            matches!(last, Some(Err(Error::Left)))
        });
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_head_can_be_given_up_and_taken_up_again() {
    let (mut visitor, io) = duplex(1024);
    let mut connection = Connection::new(io, Limits::default());
    for part in ["GET /a HT", "TP/1.1\r\nHo", "st: a\r\n"] {
        visitor.write_all(part.as_bytes()).await.unwrap();
        let waiting = timeout(Duration::from_millis(10), connection.head()).await;
        assert!(waiting.is_err() && !connection.is_quiet());
    }
    visitor.write_all(b"\r\n").await.unwrap();
    let head = connection.head().await.unwrap().unwrap();
    assert_eq!(head.request.uri(), "/a");
    assert!(connection.is_quiet());
}

/// Most connections are quiet most of the time, so what they keep counts.
#[tokio::test]
async fn a_quiet_connection_is_small() {
    let connection = size_of::<Connection<()>>();
    let mut quiet = Connection::new(tokio::io::empty(), Limits::default());
    let waiting = size_of_val(&quiet.head());
    println!("{connection} bytes, and {waiting} to wait");
    assert!(connection <= 256 && waiting <= 512);
}

#[tokio::test(start_paused = true)]
async fn a_goodbye_is_in_the_next_head() {
    let (mut visitor, io) = duplex(1024);
    visitor.write_all(GET.as_bytes()).await.unwrap();
    let mut connection = Connection::new(io, Limits::default());
    let request = connection.head().await.unwrap().unwrap();
    let goodbye = connection.goodbye();
    let application = |_| async move {
        goodbye.say();
        text("ab")
    };
    let next = connection.answer(request, application).await.unwrap();
    assert_eq!(next, Next::Close);
    let heard = hear(&mut visitor, "ab").await;
    assert!(heard.contains("\r\nconnection: close\r\n"), "{heard}");
}

#[tokio::test(start_paused = true)]
async fn a_goodbye_wakes_a_quiet_connection() {
    // Nothing of a request, a complete one, and a part of one that follows later.
    for (before, after, answers) in [
        ("", "", 0),
        (GET, "", 1),
        ("GET / HTTP/1.1\r\nHo", "st: a\r\n\r\n", 1),
    ] {
        let (mut visitor, io) = duplex(1024);
        let mut connection = Connection::new(io, Limits::default());
        let goodbye = connection.goodbye();
        let serving = woken(async {
            let mut served = 0;
            while let Some(head) = connection.head().await.unwrap() {
                served += 1;
                let next = connection.answer(head, |_| async { text("ab") }).await;
                if next.unwrap() != Next::Request {
                    break;
                }
            }
            served
        });
        let talking = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            visitor.write_all(before.as_bytes()).await.unwrap();
            if answers == 0 || !after.is_empty() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            goodbye.say();
            tokio::time::sleep(Duration::from_secs(1)).await;
            visitor.write_all(after.as_bytes()).await.unwrap();
        };
        let both = async { tokio::join!(serving, talking) };
        let (served, ()) = timeout(Duration::from_secs(9), both)
            .await
            .expect("it ends");
        assert_eq!(served, answers, "{before:?}");
        if answers > 0 {
            let heard = hear(&mut visitor, "ab").await;
            assert!(heard.contains("\r\nconnection: close\r\n"), "{heard}");
        }
    }
}

/// TLS keeps bytes back until it is asked to send them.
#[tokio::test(start_paused = true)]
async fn a_stream_with_a_buffer_is_flushed() {
    let (mut visitor, io) = duplex(1024);
    let io = tokio::io::BufStream::new(io);
    let talking = async {
        visitor.write_all(EXPECT.as_bytes()).await.unwrap();
        hear(&mut visitor, "100 Continue\r\n\r\n").await;
        visitor.write_all(b"ab").await.unwrap();
        hear(&mut visitor, "/ b\"ab\"").await;
        visitor.write_all(b"?\r\n").await.unwrap();
        hear(&mut visitor, "content-length: 0\r\n\r\n").await;
        drop(visitor);
    };
    let (result, ()) = tokio::join!(serve(io, echo), talking);
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
}

/// The buffer empties one piece at a time, because the visitor is slow to listen.
#[tokio::test(start_paused = true)]
async fn the_word_to_go_on_leaves_a_buffer_that_is_slow() {
    let (mut visitor, io) = duplex(10);
    let io = tokio::io::BufStream::new(io);
    let talking = async {
        visitor.write_all(EXPECT.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        hear(&mut visitor, "100 Continue\r\n\r\n").await;
        visitor.write_all(b"ab").await.unwrap();
        hear(&mut visitor, "/ b\"ab\"").await;
        drop(visitor);
    };
    let both = async { tokio::join!(serve(io, echo), talking) };
    let (result, ()) = timeout(Duration::from_secs(9), both)
        .await
        .expect("it ends");
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test(start_paused = true)]
async fn a_tunnel_needs_a_question_and_gets_every_byte() {
    let switch = || {
        let mut answer = empty(101);
        answer
            .headers_mut()
            .insert("upgrade", "websocket".parse().unwrap());
        answer
    };
    let offer = "GET / HTTP/1.1\r\nHost: a\r\nConnection: upgrade\r\nUpgrade: websocket\r\n";
    let (mut visitor, io) = duplex(1024);
    visitor
        .write_all(format!("{offer}\r\nearly").as_bytes())
        .await
        .unwrap();
    let mut connection = Connection::new(io, Limits::default());
    let request = connection.head().await.unwrap().unwrap();
    let next = connection
        .answer(request, |_| async { switch() })
        .await
        .unwrap();
    assert_eq!(next, Next::Tunnel);
    let (mut io, early) = connection.into_tunnel();
    assert_eq!(early, "early");
    let expected = "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\
        connection: upgrade\r\n\r\n";
    assert_eq!(hear(&mut visitor, "\r\n\r\n").await, expected);
    io.write_all(b"other").await.unwrap();
    assert_eq!(hear(&mut visitor, "other").await, "other");

    let unread = format!("{offer}Content-Length: 5\r\n\r\nab");
    for request in [GET, &unread] {
        let (heard, result) = say(request, |_| async { switch() }).await;
        assert_eq!(heard, "");
        assert!(matches!(result, Some(Err(Error::Answer(_)))), "{result:?}");
    }
}

/// The connection reads the same requests as the parser alone, and answers each.
#[tokio::test(start_paused = true)]
async fn generated_requests_get_one_answer_each() {
    let mut random = Random(0x5eed);
    let (mut all, mut answers) = (0, 0);
    for round in 0..5_000 {
        let mut input = requests(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        let (expected, end) = read(&[&input], &Limits::default());
        let (mut visitor, io) = duplex(1 << 16);
        let seen = RefCell::new(Vec::new());
        let application = |request: Request<Upload>| {
            let (parts, upload) = request.into_parts();
            let seen = &seen;
            async move {
                let line = format!("{} {} {:?}", parts.method, parts.uri, parts.headers);
                match upload.collect().await {
                    Ok(body) => {
                        seen.borrow_mut().push((line, body.to_bytes().to_vec()));
                        empty(200)
                    }
                    Err(_) => empty(400),
                }
            }
        };
        let cut = random.below(input.len() + 1);
        let talking = async {
            for part in [&input[..cut], &input[cut..]] {
                visitor.write_all(part).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            visitor.shutdown().await.unwrap();
            let mut heard = String::new();
            visitor.read_to_string(&mut heard).await.unwrap();
            heard
        };
        let (_, heard) = tokio::join!(serve(io, application), talking);
        let whole = expected.iter().filter(|one| one.end.is_some());
        let whole: Vec<_> = whole
            .map(|one| {
                let request = &one.head.request;
                let line = format!(
                    "{} {} {:?}",
                    request.method(),
                    request.uri(),
                    request.headers()
                );
                (line, one.body.clone())
            })
            .collect();
        let shown = input.escape_ascii();
        assert_eq!(*seen.borrow(), whole, "{shown}");
        assert_eq!(
            heard.matches("HTTP/1.1 200").count(),
            whole.len(),
            "{shown} {heard}"
        );
        let refused = matches!(end, End::Refused(refusal) if refusal != Refusal::Preface);
        let final_answers = heard.matches("HTTP/1.1 ").count() - heard.matches(" 100 ").count();
        assert_eq!(
            final_answers,
            whole.len() + usize::from(refused),
            "{shown} {heard}"
        );
        all += 1;
        answers += whole.len();
    }
    assert!(answers > all, "{answers} answers");
}

#[tokio::test(start_paused = true)]
async fn a_visitor_who_leaves_is_noticed_although_nobody_reads_the_upload() {
    let post = "POST / HTTP/1.1\r\nHost: a\r\n";
    for rest in [
        // A part of the body, all of it, and nothing yet.
        "Content-Length: 5\r\n\r\nab",
        "Content-Length: 2\r\n\r\nab",
        "Content-Length: 5\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n",
        "Content-Length: 5\r\nExpect: 100-continue\r\n\r\n",
    ] {
        let (mut visitor, io) = duplex(1024);
        visitor
            .write_all(format!("{post}{rest}").as_bytes())
            .await
            .unwrap();
        let leaving = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Nobody asked for the body, so there is no word to go on.
            let heard = timeout(Duration::from_secs(1), visitor.read(&mut [0])).await;
            assert!(heard.is_err(), "{rest}");
            drop(visitor);
        };
        let application = |request: Request<Upload>| async move {
            let _upload = request.into_body();
            pending().await
        };
        let both = async { tokio::join!(serve(io, application), leaving) };
        let (result, ()) = timeout(Duration::from_secs(9), both).await.expect(rest);
        assert!(matches!(result, Err(Error::Left)), "{result:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn little_is_read_of_an_upload_that_nobody_reads() {
    let (mut visitor, io) = duplex(1024);
    let application = |request: Request<Upload>| async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        text(request.into_body().collect().await.unwrap().to_bytes())
    };
    let talking = async {
        let post =
            "POST / HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 9000\r\n\r\n";
        visitor.write_all(post.as_bytes()).await.unwrap();
        let mut sent = 0;
        let pause = Duration::from_millis(10);
        while timeout(pause, visitor.write_all(&[b'x'; 100]))
            .await
            .is_ok()
        {
            sent += 100;
        }
        // What the connection took, and what fits into the stream.
        assert!((4096..=4096 + 2 * 1024 + 100).contains(&sent), "{sent}");
        // Every byte arrives in the end, also those of the write that was cut.
        visitor.write_all(&vec![b'x'; 9000 - sent]).await.ok();
        hear(&mut visitor, &"x".repeat(8900)).await;
        drop(visitor);
    };
    let (_, ()) = tokio::join!(serve(io, application), talking);
}

#[tokio::test(start_paused = true)]
async fn an_upload_goes_on_after_the_answer_for_as_long_as_somebody_reads_it() {
    // Until its end, until the reader has enough, and while the reader waits for more.
    for (most, sent, gives_up, next) in [
        (9000, 9000, false, true),
        (300, 9000, false, false),
        (9000, 300, true, false),
    ] {
        let (mut visitor, io) = duplex(100_000);
        let read = Rc::new(Cell::new(0));
        let (report, mut reports) = tokio::sync::mpsc::unbounded_channel();
        let application = |request: Request<Upload>| {
            let report = report.clone();
            async move {
                let is_post = request.method() == "POST";
                let mut upload = request.into_body();
                tokio::spawn(async move {
                    let mut read = 0;
                    let reading = async {
                        while read < most {
                            let Some(Ok(part)) = upload.frame().await else {
                                break;
                            };
                            read += part.into_data().unwrap().len();
                        }
                    };
                    // Drops the upload in the middle of a question.
                    let limit = Duration::from_secs(if gives_up { 2 } else { 100 });
                    let _ = timeout(limit, reading).await;
                    drop(upload);
                    if is_post {
                        report.send(read).unwrap();
                    }
                });
                text("early")
            }
        };
        let talking = async {
            let post = "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 9000\r\n\r\n";
            visitor.write_all(post.as_bytes()).await.unwrap();
            hear(&mut visitor, "early").await;
            for _ in 0..sent / 100 {
                tokio::time::sleep(Duration::from_millis(1)).await;
                visitor.write_all(&[b'x'; 100]).await.unwrap();
            }
            read.set(reports.recv().await.unwrap());
            if next {
                visitor.write_all(LAST.as_bytes()).await.unwrap();
            }
            let mut heard = String::new();
            visitor.read_to_string(&mut heard).await.unwrap();
            assert_eq!(heard.ends_with("early"), next, "{heard}");
            drop(visitor);
        };
        let both = async { tokio::join!(serve(io, application), talking) };
        timeout(Duration::from_secs(20), both)
            .await
            .expect("it ends")
            .0
            .unwrap();
        assert!((most.min(sent)..=most.min(sent) + 8900).contains(&read.get()));
    }
}

#[tokio::test(start_paused = true)]
async fn the_body_is_dropped_before_a_slow_visitor_has_it() {
    struct Noticed(Option<Bytes>, Rc<Cell<bool>>);

    impl Body for Noticed {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            Poll::Ready(self.0.take().map(|part| Ok(Frame::data(part))))
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_none()
        }
    }

    impl Drop for Noticed {
        fn drop(&mut self) {
            self.1.set(true);
        }
    }

    let (mut visitor, io) = duplex(100);
    visitor.write_all(LAST.as_bytes()).await.unwrap();
    let mut connection = Connection::new(io, Limits::default());
    let head = connection.head().await.unwrap().unwrap();
    let dropped = Rc::new(Cell::new(false));
    let body = Noticed(Some(vec![b'x'; 10_000].into()), Rc::clone(&dropped));
    let answering = connection.answer(head, |_| async { Response::new(body) });
    let talking = async {
        hear(&mut visitor, "\r\n\r\n").await;
        assert!(dropped.get());
        hear(&mut visitor, &"x".repeat(10_000)).await;
        visitor
    };
    let (next, _visitor) = tokio::join!(answering, talking);
    assert_eq!(next.unwrap(), Next::Close);
}

#[tokio::test(start_paused = true)]
async fn a_new_limit_counts_after_the_arrival_and_a_refusal_has_a_date() {
    let (mut visitor, io) = duplex(1024);
    let date = || http::HeaderValue::from_static("now");
    let mut connection = Connection::new(io, Limits::default()).dated(date);
    visitor.write_all(&GET.as_bytes()[..5]).await.unwrap();
    connection.arrival().await.unwrap();
    connection.limit(Limits {
        head_bytes: 20,
        headers: 1,
    });
    visitor.write_all(&GET.as_bytes()[5..]).await.unwrap();
    let refused = connection.head().await;
    assert!(matches!(
        refused,
        Err(Error::Refused(Refusal::HeadTooLarge))
    ));
    connection
        .refuse(http::StatusCode::BAD_GATEWAY)
        .await
        .unwrap();
    let rest = "connection: close\r\ncontent-length: 0\r\n\r\n";
    let expected = format!(
        "HTTP/1.1 431 Request Header Fields Too Large\r\ndate: now\r\n{rest}\
         HTTP/1.1 502 Bad Gateway\r\ndate: now\r\n{rest}"
    );
    let mut heard = vec![0; expected.len()];
    visitor.read_exact(&mut heard).await.unwrap();
    assert_eq!(String::from_utf8(heard).unwrap(), expected);
}
