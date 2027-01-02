//! Issue 40. Race the second request against an application's idle timeout.
use super::*;
use crate::config::Config;
use crate::live::Live;
use std::fmt::Write;
use std::future::poll_fn;
use std::task::Poll;
use tokio::time::{sleep, sleep_until};

const OFFSETS: [i64; 15] = [
    -300, -150, -100, -75, -50, -25, -10, 0, 10, 25, 50, 75, 100, 150, 300,
];
const ROUNDS: usize = 20;
const TRIALS: usize = ROUNDS * OFFSETS.len();

#[derive(Debug)]
enum Outcome {
    Same,
    Skipped,
    Repeated,
    Fresh,
    Failed { queued: bool },
}

// A timer tick is longer than the differences we want to see.
async fn until(at: Instant) {
    poll_fn(|cx| {
        if Instant::now() >= at {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

async fn answer(app: &mut BufReader<DuplexStream>, method: &str) {
    assert!(head(app).await.starts_with(method));
    if method == "POST" {
        let mut body = [0; 4];
        app.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"once");
    }
    app.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
}

async fn trial(live: Arc<Live>, port: u16, method: &str, idle: Duration, offset: i64) -> Outcome {
    let (gateway, origin) = crate::server::gateway::metrics::gateway(&live, 0);
    let host = format!("s{port}.example.com");
    let owner = Owner {
        site: host.clone().into(),
        port,
    };
    let route = Route { owner, many: false };
    let (spare, _) = lend(&gateway, route.clone(), 4096).await;
    let (warm, current) = lend(&gateway, route, 4096).await;
    let mut warm = BufReader::new(warm);
    let mut spare = BufReader::new(spare);
    let (visitor, socket) = duplex(4096);
    let mut visitor = BufReader::new(visitor);
    let (_tx, stopping) = watch::channel(false);
    let server = Arc::clone(&gateway);
    let server = tokio::spawn(async move { server.http1(socket, &origin, stopping).await });
    let get = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
    let write = format!("POST / HTTP/1.1\r\nHost: {host}\r\nContent-Length: 4\r\n\r\nonce");
    visitor.write_all(get.as_bytes()).await.unwrap();
    answer(&mut warm, "GET").await;
    let start = Instant::now();
    assert!(head(&mut visitor).await.starts_with("HTTP/1.1 200"));
    assert_eq!(gateway.load.requests.count(), 0);
    assert!(current.as_ref().is_none_or(Current::began));

    let end = start + idle;
    let delta = Duration::from_micros(offset.unsigned_abs());
    let at = if offset < 0 { end - delta } else { end + delta };
    sleep_until(end - Duration::from_millis(3)).await;
    let send = async {
        until(at).await;
        let request = if method == "GET" { get } else { write };
        visitor.write_all(request.as_bytes()).await.unwrap();
        head(&mut visitor).await
    };
    let mut queued = false;
    let serve = async {
        tokio::select! {
            biased;
            () = until(end) => {}
            result = warm.fill_buf() => {
                assert_ne!(result.unwrap(), b"");
                answer(&mut warm, method).await;
                return Outcome::Same;
            }
        }
        // On this one thread, with no files or filters, the default client takes
        // the pooled connection in the same poll that takes a request place.
        let active = gateway.load.requests.count() != 0;
        // Look once before dropping the stream. Bytes already in the pipe
        // must never turn up again on the spare, especially for POST.
        queued = tokio::select! {
            biased;
            bytes = warm.fill_buf() => !bytes.unwrap().is_empty(),
            () = std::future::ready(()) => false,
        };
        drop(warm);
        if queued && current.is_none() && method == "GET" {
            let mut new = BufReader::new(fresh(&gateway, 4096));
            answer(&mut new, method).await;
            return Outcome::Fresh;
        }
        answer(&mut spare, method).await;
        assert!(!queued);
        // Hyper can still take the connection before its driver sees EOF.
        // Current::set clears the warm answer's flag only on that path.
        if current.as_ref().map_or(active, |c| !c.began()) {
            Outcome::Repeated
        } else {
            Outcome::Skipped
        }
    };
    tokio::pin!(send);
    let outcome = tokio::select! {
        reply = &mut send => {
            assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
            Outcome::Failed { queued }
        }
        outcome = serve => {
            let reply = send.await;
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            outcome
        }
    };
    assert_eq!(
        gateway.load.application_repeats(),
        u64::from(matches!(outcome, Outcome::Fresh))
    );
    server.abort();
    outcome
}

async fn measure(client: &str) {
    // Different owners keep overlapping trials apart in the thread-local pool.
    let mut config = format!("[server]\napplication_client='{client}'\n");
    let mut ports = 8001..;
    for port in ports.clone().take(4 * TRIALS) {
        writeln!(config, "[[sites]]\nhost='s{port}.example.com'\nport={port}").unwrap();
    }
    let live = Arc::new(Live::new(Config::parse(&config).unwrap()).unwrap());
    let mut groups = Vec::new();
    for seconds in [10, 5] {
        for method in ["GET", "POST"] {
            let mut tasks = Vec::new();
            for offset in OFFSETS.into_iter().cycle().take(TRIALS) {
                let port = ports.next().unwrap();
                let idle = Duration::from_secs(seconds);
                tasks.push(tokio::spawn(trial(
                    Arc::clone(&live),
                    port,
                    method,
                    idle,
                    offset,
                )));
                // Spread the deadlines so the trials rarely wake together.
                sleep(Duration::from_millis(4)).await;
            }
            groups.push((seconds, method, tasks));
        }
    }
    for (seconds, method, tasks) in groups {
        let (mut same, mut skipped, mut repeated, mut failed) = (0, 0, 0, 0);
        let mut written = 0;
        let mut fresh = 0;
        for task in tasks {
            match task.await.unwrap() {
                Outcome::Same => same += 1,
                Outcome::Skipped => skipped += 1,
                Outcome::Repeated => repeated += 1,
                Outcome::Fresh => fresh += 1,
                Outcome::Failed { queued } => {
                    failed += 1;
                    written += usize::from(queued);
                }
            }
        }
        println!(
            "{client} {seconds}s {method} same={same} skipped={skipped} repeated={repeated} fresh={fresh} 502={failed} of which queued={written}"
        );
        assert_eq!(same + skipped + repeated + fresh + failed, TRIALS);
    }
    while exchange::close_unused() {}
}

#[tokio::test]
#[ignore = "measures the timing of an application closing an idle connection"]
async fn kept_close() {
    timeout(Duration::from_secs(55), async {
        for client in ["pitu-http", "hyper"] {
            measure(client).await;
        }
    })
    .await
    .unwrap();
}
