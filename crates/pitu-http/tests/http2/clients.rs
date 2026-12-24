//! Whole connections with the h2 crate as the visitor, over a real runtime.

use std::future::poll_fn;
use std::pin::pin;
use std::process::Command;
use std::time::Duration;

use bytes::Bytes;
use h2::client;
use http::{Method, Request, Response};
use http_body_util::{BodyExt, Full};
use pitu_http::http2::{Connection, Error, Limits};
use pitu_http::visitor::Upload;
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio::net::TcpListener;
use tokio::task::LocalSet;
use tokio::time::{Instant, sleep, sleep_until};

use crate::hostile::Random;

/// Run a connection with the clock of the runtime.
async fn serve<S, F>(io: S, application: impl FnMut(Request<Upload>) -> F) -> Result<(), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = Response<Full<Bytes>>>,
{
    let mut connection = Connection::new(io, Limits::default(), Instant::now(), application);
    let mut alarm = pin!(sleep_until(Instant::now()));
    poll_fn(|cx| {
        loop {
            let result = connection.poll(cx, Instant::now());
            if result.is_ready() {
                return result;
            }
            let Some(deadline) = connection.deadline() else {
                return result;
            };
            alarm.as_mut().reset(deadline);
            if alarm.as_mut().poll(cx).is_pending() {
                return result;
            }
        }
    })
    .await
}

/// Gives back what it gets, after a while, or that many bytes.
async fn echo(request: Request<Upload>) -> Response<Full<Bytes>> {
    let wait = request.headers().get("x-wait");
    if let Some(wait) = wait {
        let wait = wait.to_str().unwrap().parse().unwrap();
        sleep(Duration::from_millis(wait)).await;
    }
    let size = request.uri().path().strip_prefix("/size/");
    if let Some(size) = size {
        return Response::new(Full::from(pattern(size.parse().unwrap())));
    }
    match request.into_body().collect().await {
        Ok(body) => Response::new(Full::new(body.to_bytes())),
        Err(_) => Response::builder()
            .status(400)
            .body(Full::default())
            .unwrap(),
    }
}

fn pattern(size: usize) -> Vec<u8> {
    (0..=250).cycle().take(size).collect()
}

/// Send an upload as the window allows, and return the answer to it.
async fn exchange(
    sender: client::SendRequest<Bytes>,
    size: usize,
    is_upload: bool,
    wait: usize,
) -> Vec<u8> {
    let method = if is_upload { Method::POST } else { Method::GET };
    let path = if is_upload { 0 } else { size };
    let request = Request::builder()
        .method(method)
        .uri(format!(
            "https://example.com{}{path}",
            if is_upload { "/" } else { "/size/" }
        ))
        .header("x-wait", wait)
        .body(())
        .unwrap();
    let mut sender = sender.ready().await.unwrap();
    let (answer, mut upload) = sender.send_request(request, !is_upload).unwrap();
    if is_upload {
        let mut body = Bytes::from(pattern(size));
        while !body.is_empty() {
            upload.reserve_capacity(body.len());
            let room = poll_fn(|cx| upload.poll_capacity(cx)).await;
            let part = body.split_to(room.unwrap().unwrap());
            upload.send_data(part, false).unwrap();
        }
        upload.send_data(Bytes::new(), true).unwrap();
    }
    let answer = answer.await.unwrap();
    assert_eq!(answer.status(), 200);
    let mut body = answer.into_body();
    let mut all = Vec::new();
    while let Some(part) = body.data().await {
        let part = part.unwrap();
        body.flow_control().release_capacity(part.len()).unwrap();
        all.extend_from_slice(&part);
    }
    all
}

#[tokio::test(start_paused = true)]
async fn many_exchanges_at_the_same_time() {
    let visitors = async {
        for seed in 1..=12 {
            let mut random = Random(seed);
            // A small pipe makes both sides wait for each other.
            let (ours, theirs) = duplex([100, 5_000, 1 << 20][random.below(3)]);
            let serving = tokio::task::spawn_local(serve(ours, echo));
            let window = [1_000, 65_535, 1 << 20][random.below(3)];
            let mut settings = client::Builder::new();
            settings.initial_window_size(window);
            settings.initial_connection_window_size(window.max(65_535));
            let (sender, connection) = settings.handshake::<_, Bytes>(theirs).await.unwrap();
            tokio::task::spawn_local(async move {
                let _ = connection.await;
            });
            let mut exchanges = Vec::new();
            for _ in 0..60 {
                let size = [0, 1, 1_000, 16_375, 16_384, 200_000][random.below(6)];
                let (is_upload, wait) = (random.below(2) == 0, random.below(50));
                let exchange = exchange(sender.clone(), size, is_upload, wait);
                exchanges.push((size, tokio::task::spawn_local(exchange)));
            }
            for (size, exchange) in exchanges {
                assert_eq!(exchange.await.unwrap(), pattern(size), "{seed}");
            }
            drop(sender);
            serving.await.unwrap().unwrap();
        }
    };
    LocalSet::new().run_until(visitors).await;
}

/// The other side sees what the rules say, and not only a closed connection.
#[tokio::test(start_paused = true)]
async fn a_quiet_connection_says_goodbye() {
    let (ours, theirs) = duplex(1 << 16);
    let start = Instant::now();
    let visitor = async {
        let (sender, connection) = client::handshake(theirs).await.unwrap();
        let (body, connection) = tokio::join!(
            async {
                let body = exchange(sender.clone(), 100, false, 0).await;
                // Keeps the connection open.
                let mut sender = sender;
                while poll_fn(|cx| sender.poll_ready(cx)).await.is_ok() {
                    sleep(Duration::from_secs(1)).await;
                }
                body
            },
            connection
        );
        assert_eq!(body, pattern(100));
        connection.unwrap();
    };
    let (served, ()) = tokio::join!(serve(ours, echo), visitor);
    served.unwrap();
    assert!((60..70).contains(&start.elapsed().as_secs()));
}

/// Runs h2spec, a program with tests for servers from others.
#[tokio::test]
#[ignore = "needs the program h2spec"]
async fn h2spec() {
    let program = std::env::var("PITU_H2SPEC").expect("PITU_H2SPEC names the program");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let serving = async {
        loop {
            let (io, _) = listener.accept().await.unwrap();
            let answer = |request: Request<Upload>| async move {
                let _ = request.into_body().collect().await;
                // Many tests send a wrong frame after a request and need its stream open.
                sleep(Duration::from_millis(100)).await;
                Response::new(Full::from("hello"))
            };
            tokio::task::spawn_local(serve(io, answer));
        }
    };
    let testing = tokio::task::spawn_blocking(move || {
        let mut command = Command::new(program);
        command.args(["-h", "127.0.0.1", "-p", &port, "-o", "2"]);
        command.output().unwrap()
    });
    let output = LocalSet::new()
        .run_until(async {
            tokio::select! {
                output = testing => output.unwrap(),
                () = serving => unreachable!(),
            }
        })
        .await;
    let report = String::from_utf8_lossy(&output.stdout);
    println!("{report}");
    // They stand once in the tests and once in the summary, which is what counts.
    let (_, summary) = report.split_once("Failures:").unwrap_or_default();
    let failures = summary
        .lines()
        .filter_map(|line| line.trim().strip_prefix("× "));
    let failures: Vec<_> = failures.collect();
    assert_eq!(failures, KNOWN);
}

/// Where Pitu does something else on purpose. h2spec has the rules of RFC 7540.
const KNOWN: [&str; 7] = [
    // Nobody keeps a list of streams that are over. A frame for one costs credit and has
    // no effect.
    "8: closed: Sends a DATA frame after sending RST_STREAM frame",
    "9: closed: Sends a HEADERS frame after sending RST_STREAM frame",
    "11: closed: Sends a DATA frame",
    "12: closed: Sends a HEADERS frame",
    "2: Sends stream identifier that is numerically smaller than previous",
    // RFC 9113 has no priorities of this kind any more.
    "1: Sends HEADERS frame that depend on itself",
    "2: Sends PRIORITY frame that depend on itself",
];
