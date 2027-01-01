//! One warm visitor connection for bench/instructions.sh.

#[path = "../tests/common/mod.rs"]
#[allow(
    dead_code,
    reason = "the allocation tests also check storage and undated answers"
)]
mod common;
#[path = "../tests/common/warm.rs"]
#[allow(
    dead_code,
    reason = "only allocation tests split the warm request headers"
)]
mod warm;

use std::cell::RefCell;
use std::convert::Infallible;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, header};
use http_body_util::{BodyExt, Full};
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_http::fields::Limits;
use pitu_http::http2::frame::{HEAD_BYTES, Head, flag, kind};
use pitu_http::http2::hpack::Decoder;
use pitu_http::{http2 as h2, request, visitor};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf, duplex};
use tokio::time::Instant;

use common::{Case, LARGE, check_data, expected_http1, http1_input, start, take};
use warm::WARM;

const DATE: &str = "Wed, 23 Dec 2026 05:36:10 GMT";
const USAGE: &str = "usage: instructions <pitu-http|hyper> <h1|h2> <small|large|upload> <requests>";

fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args_os().skip(1).take(5).collect();
    let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    run(&args)?;
    println!("{} requests checked", args[3]);
    Ok(())
}

fn run(args: &[&str]) -> Result<(), &'static str> {
    let &[engine, protocol, name, count] = args else {
        return Err(USAGE);
    };
    let case = Rc::new(match name {
        "small" => Case::small_answer(),
        "large" => Case::large_answer(),
        "upload" => Case::large_upload(),
        _ => return Err(USAGE),
    });
    // One WINDOW_UPDATE must cover even the largest run, with the initial window.
    let Ok(n @ 1..=20_000) = count.parse::<u32>() else {
        return Err(USAGE);
    };
    let total = WARM + n;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let (io, server) = duplex(2 * LARGE);
    let app = Rc::clone(&case);
    let service = service_fn(move |request| {
        let case = Rc::clone(&app);
        async move { Ok::<_, Infallible>(dated(&case, request).await) }
    });
    match (engine, protocol) {
        ("pitu-http", "h1") => {
            let mut connection = visitor::Connection::new(server, request::Limits::default());
            let serve = async {
                loop {
                    let head = connection.head().await.unwrap().unwrap();
                    let next = connection
                        .answer(head, |req| dated(&case, req))
                        .await
                        .unwrap();
                    assert_eq!(next, visitor::Next::Request);
                }
            };
            drive_http1(&case, total, io, server_poller(serve, None));
        }
        ("hyper", "h1") => {
            let connection = http1::Builder::new()
                .auto_date_header(false)
                .header_read_timeout(None)
                .serve_connection(TokioIo::new(server), service);
            drive_http1(&case, total, io, server_poller(connection, None));
        }
        ("pitu-http", "h2") => {
            let now = Instant::now();
            let mut connection =
                h2::Connection::new(server, h2::Limits::default(), now, |req| dated(&case, req));
            let serve = std::future::poll_fn(|cx| connection.poll(cx, now));
            drive_http2(&case, total, io, server_poller(serve, None));
        }
        ("hyper", "h2") => {
            let task = StreamTask::default();
            let connection = http2::Builder::new(task.clone())
                .auto_date_header(false)
                .serve_connection(TokioIo::new(server), service);
            drive_http2(&case, total, io, server_poller(connection, Some(task)));
        }
        _ => return Err(USAGE),
    }
    Ok(())
}

async fn dated<B>(case: &Case, request: Request<B>) -> Response<Full<Bytes>>
where
    B: BodyExt<Data = Bytes> + Unpin,
    B::Error: std::fmt::Debug,
{
    let mut answer = case.serve(request).await;
    answer
        .headers_mut()
        .insert(header::DATE, HeaderValue::from_static(DATE));
    answer
}

struct Flag(AtomicBool);

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Task<F: ?Sized> {
    future: Pin<Box<F>>,
    ready: Arc<Flag>,
    waker: Waker,
}

impl<F: Future + ?Sized> Task<F> {
    fn new(future: Pin<Box<F>>) -> Self {
        let ready = Arc::new(Flag(AtomicBool::new(true)));
        let waker = Waker::from(Arc::clone(&ready));
        Self {
            future,
            ready,
            waker,
        }
    }

    fn poll(&mut self) -> Option<Poll<F::Output>> {
        // Clear before polling so a wake during the poll schedules another turn.
        if !self.ready.0.swap(false, Ordering::Relaxed) {
            return None;
        }
        let mut cx = Context::from_waker(&self.waker);
        Some(self.future.as_mut().poll(&mut cx))
    }
}

// Only one stream at a time, scheduled independently of hyper's connection.
type Stream = Task<dyn Future<Output = ()>>;

#[derive(Clone, Default)]
struct StreamTask(Rc<RefCell<Option<Stream>>>);

impl<F: Future<Output = ()> + 'static> hyper::rt::Executor<F> for StreamTask {
    fn execute(&self, task: F) {
        let stream = Stream::new(Box::pin(task));
        assert!(self.0.replace(Some(stream)).is_none());
    }
}

impl StreamTask {
    fn turn(&self) -> bool {
        let mut slot = self.0.borrow_mut();
        match slot.as_mut().and_then(Task::poll) {
            None => return false,
            Some(Poll::Ready(())) => *slot = None,
            Some(Poll::Pending) => {}
        }
        true
    }
}

fn server_poller(connection: impl Future, stream: Option<StreamTask>) -> impl FnMut() {
    let mut connection = Task::new(Box::pin(connection));
    move || {
        // A task that keeps waking itself must also fail a stalled run.
        for _ in 0..100_000 {
            let polled = match connection.poll() {
                Some(Poll::Ready(_)) => panic!("server closed the connection"),
                Some(Poll::Pending) => true,
                None => false,
            };
            let polled_stream = stream.as_ref().is_some_and(StreamTask::turn);
            if !polled && !polled_stream {
                return;
            }
        }
        panic!("server never rested");
    }
}

// Both pipes hold a complete exchange. A partial write would change the workload.
fn send(io: &mut DuplexStream, bytes: &[u8]) {
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(written) = Pin::new(io).poll_write(&mut cx, bytes) else {
        panic!("request did not fit in the pipe");
    };
    assert_eq!(written.unwrap(), bytes.len());
}

fn drive_http1(case: &Case, total: u32, mut io: DuplexStream, mut poll: impl FnMut()) {
    let input = http1_input(case);
    let expected = expected_http1(case.answer, &format!("date: {DATE}\r\n"));
    let mut buffer = vec![0; 2 * LARGE];
    for _ in 0..total {
        send(&mut io, input.as_bytes());
        poll();
        let mut read = ReadBuf::new(&mut buffer);
        let mut cx = Context::from_waker(Waker::noop());
        let Poll::Ready(result) = Pin::new(&mut io).poll_read(&mut cx, &mut read) else {
            panic!("server stopped before answering");
        };
        result.unwrap();
        assert_eq!(read.filled(), expected);
    }
}

fn send_http2(case: &Case, id: u32, mut write: impl FnMut(&[u8])) {
    write(&case.headers(id));
    for data in case.data(id) {
        write(&data);
    }
}

fn drive_http2(case: &Case, total: u32, mut io: DuplexStream, mut poll: impl FnMut()) {
    let window = total * u32::try_from(LARGE).unwrap();
    send(&mut io, &start(window));
    poll();
    let _ = take(&mut io);
    let mut decoder = Decoder::default();
    for n in 0..total {
        let id = 2 * n + 1;
        send_http2(case, id, |part| {
            send(&mut io, part);
            poll();
        });
        check_http2(&mut decoder, &take(&mut io), id, case.answer);
    }
}

// The encoders can choose different table entries and open windows at different times.
fn check_http2(decoder: &mut Decoder, mut bytes: &[u8], id: u32, size: usize) {
    loop {
        let (head, rest) = bytes
            .split_first_chunk::<HEAD_BYTES>()
            .expect("server stopped before answering");
        let head = Head::read(*head);
        let (payload, rest) = rest.split_at(head.length as usize);
        if head.kind == kind::WINDOW_UPDATE {
            assert!(head.stream == 0 || head.stream == id);
            assert_eq!(payload.len(), 4);
            bytes = rest;
            continue;
        }
        assert_eq!(
            (head.kind, head.stream, head.flags),
            (kind::HEADERS, id, flag::END_HEADERS)
        );
        let limits = Limits {
            fields: 3,
            bytes: 512,
        };
        let length = size.to_string();
        let mut expected = [
            (b":status".as_slice(), b"200".as_slice()),
            (b"date", DATE.as_bytes()),
            (b"content-length", length.as_bytes()),
        ]
        .into_iter();
        let count = decoder
            .read(payload, &limits, &mut Vec::new(), |field| {
                assert_eq!(expected.next(), Some((field.name, field.value)));
            })
            .unwrap();
        assert_eq!(count.over(&limits), None);
        assert_eq!(expected.next(), None);
        check_data(rest, id, size);
        return;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::poll_fn;

    use hyper::rt::Executor;

    use super::*;

    #[test]
    fn one_write_per_request_frame() {
        for case in [Case::small_answer(), Case::large_upload()] {
            let mut writes = Vec::new();
            send_http2(&case, 3, |part| writes.push(part.to_vec()));
            assert_eq!(writes.len(), 1 + case.upload.div_ceil(16_384));
            assert_eq!(writes[0], case.headers(3));
            let mut left = case.upload;
            for bytes in &writes[1..] {
                let (head, payload) = bytes.split_first_chunk::<HEAD_BYTES>().unwrap();
                let head = Head::read(*head);
                assert_eq!((head.kind, head.stream), (kind::DATA, 3));
                assert_eq!(payload.len(), left.min(16_384));
                assert_eq!(head.length as usize, payload.len());
                left -= payload.len();
                assert_eq!(head.flags, u8::from(left == 0));
            }
            assert_eq!(left, 0);
        }
    }

    #[test]
    #[should_panic(expected = "server stopped before answering")]
    fn no_retry_without_a_wake() {
        let (io, _server) = duplex(2 * LARGE);
        let mut polled = false;
        let server = poll_fn(|_| {
            assert!(!polled);
            polled = true;
            Poll::<()>::Pending
        });
        drive_http1(&Case::small_answer(), 1, io, server_poller(server, None));
    }

    #[test]
    #[should_panic(expected = "server stopped before answering")]
    fn missing_http2_answer_fails() {
        let (io, _server) = duplex(2 * LARGE);
        drive_http2(&Case::small_answer(), 1, io, || {});
    }

    #[test]
    fn only_the_woken_task_runs_again() {
        let connection_polls = Cell::new(0);
        let connection = poll_fn(|cx| {
            connection_polls.set(connection_polls.get() + 1);
            if connection_polls.get() == 1 {
                cx.waker().wake_by_ref();
                cx.waker().wake_by_ref();
            }
            Poll::<()>::Pending
        });
        let stream = StreamTask::default();
        let stream_polls = Rc::new(Cell::new(0));
        let polls = Rc::clone(&stream_polls);
        stream.execute(poll_fn(move |_| {
            polls.set(polls.get() + 1);
            Poll::Pending
        }));
        let mut poll = server_poller(connection, Some(stream));
        poll();
        poll();
        assert_eq!((connection_polls.get(), stream_polls.get()), (2, 1));
    }

    #[test]
    fn every_warm_exchange_is_checked() {
        for engine in ["pitu-http", "hyper"] {
            for protocol in ["h1", "h2"] {
                for case in ["small", "large", "upload"] {
                    run(&[engine, protocol, case, "32"]).unwrap();
                }
            }
        }
    }

    #[test]
    fn refuse_invalid_runs() {
        for args in [
            &["pitu-http", "h1", "small"][..],
            &["other", "h1", "small", "1"],
            &["hyper", "h3", "small", "1"],
            &["hyper", "h1", "other", "1"],
            &["hyper", "h1", "small", "0"],
            &["hyper", "h2", "large", "4294967295"],
            &["hyper", "h2", "large", "1", "extra"],
        ] {
            assert!(run(args).is_err(), "{args:?}");
        }
    }
}
