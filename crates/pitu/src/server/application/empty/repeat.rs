//! Issue 40. Let the application choose the exact point where it closes.
use super::*;
use crate::live::{Live, View};
use tokio::time::sleep;

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
const SECOND: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
enum End {
    First,
    Close,
    Partial(&'static [u8]),
    Timeout,
    Leave,
    Repeat,
    Twice,
    Late,
    Stalled,
    Unsent,
}

fn measured_gateway(engine: &str, end: End) -> (Arc<Gateway>, Route) {
    let (mut gateway, _, route) = gateway_at(&format!("visitor_engine='{engine}'"), 8001);
    let mut config = gateway.view.current().config().clone();
    if matches!(end, End::Stalled) {
        config.sites[0].limits.stream_idle_seconds = 3;
    }
    let live = Live::new(config).unwrap().with_metrics(1);
    gateway.view = View::new(Arc::new(live));
    (Arc::new(gateway), route)
}

async fn check(engine: &str, method: &str, extra: &str, body: &str, end: End) {
    let (gateway, route) = measured_gateway(engine, end);
    let mut app = BufReader::new(fresh(&gateway, 4096));
    let (stream, socket) = duplex(4096);
    let mut visitor = BufReader::new(stream);
    let (_tx, stopping) = watch::channel(false);
    let origin = origin(&gateway);
    let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
    let repeats = matches!(end, End::Repeat | End::Twice | End::Late | End::Stalled);
    let warm = !matches!(end, End::First);
    let visit = async {
        if warm {
            visitor
                .write_all(b"GET / HTTP/1.1\r\nHost: shop\r\n\r\n")
                .await
                .unwrap();
            head(&mut app).await;
            app.write_all(OK).await.unwrap();
            assert!(head(&mut visitor).await.starts_with("HTTP/1.1 200"));
        }
        let start = Instant::now();
        let request = format!("{method} /orders?q=1 HTTP/1.1\r\nHost: shop\r\n{extra}\r\n{body}");
        visitor.write_all(request.as_bytes()).await.unwrap();
        let original = head(&mut app).await;
        assert!(original.starts_with(method));
        if body == "once" {
            app.read_exact(&mut [0; 4]).await.unwrap();
        }
        let room = if matches!(end, End::Stalled) { 1 } else { 4096 };
        let mut next = BufReader::new(fresh(&gateway, room));
        // Any attempt to use another kept socket instead will stall here.
        let (_spare, _) = lend(&gateway, route, 4096).await;
        assert_eq!(gateway.load.requests.count(), 1);
        match end {
            End::Partial(part) => app.write_all(part).await.unwrap(),
            End::Leave => {
                drop(visitor);
                drop(app);
                return;
            }
            End::Timeout => {
                assert!(head(&mut visitor).await.starts_with("HTTP/1.1 504"));
                return;
            }
            End::Late => sleep(299 * SECOND).await,
            End::Stalled => sleep(4 * SECOND).await,
            End::Unsent => next.shutdown().await.unwrap(),
            _ => {}
        }
        drop(app);
        if matches!(end, End::Stalled) {
            sleep(2 * SECOND).await;
            // Make room for one more byte, then stop reading.
            assert_eq!(next.read_u8().await.unwrap(), b'G');
        } else if repeats {
            assert_eq!(head(&mut next).await, original);
            assert_eq!(gateway.load.requests.count(), 1);
            assert!(origin.visitor.ask(1).is_none());
            match end {
                End::Repeat => next.write_all(OK).await.unwrap(),
                End::Twice => drop(next),
                _ => {}
            }
        }
        let code = match end {
            End::Repeat => 200,
            End::Late | End::Stalled => 504,
            _ => 502,
        };
        let answer = head(&mut visitor).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {code} ")),
            "{engine} {end:?} {answer}"
        );
        match end {
            End::Late => assert_eq!(start.elapsed().as_secs(), 300),
            End::Stalled => assert_eq!(start.elapsed().as_secs(), 4 + 2 + 3),
            _ => {}
        }
    };
    timeout(305 * SECOND, async { tokio::join!(server, visit) })
        .await
        .unwrap();
    assert_eq!(gateway.load.requests.count(), 0);
    assert!(origin.visitor.ask(1).is_some());
    let live = gateway.view.live();
    let totals = live.server_metrics(&gateway.load, None).unwrap();
    assert_eq!(
        totals.application_repeats,
        u64::from(repeats),
        "{engine} {method} {end:?}"
    );
    let dialed = repeats || matches!(end, End::Unsent);
    assert_eq!(gateway.fresh.lock().unwrap().is_none(), dialed);
    assert_eq!(
        live.metrics("shop").unwrap().requests(),
        1 + u64::from(warm)
    );
    while exchange::close_unused() {}
}

#[tokio::test(start_paused = true)]
async fn only_once_on_a_new_connection_with_the_same_deadline() {
    for engine in ["hyper", "pitu-http"] {
        for end in [End::Repeat, End::Twice, End::Late] {
            check(engine, "GET", "", "", end).await;
        }
        check(engine, "HEAD", "Content-Length: 0\r\n", "", End::Repeat).await;
    }
}

#[tokio::test(start_paused = true)]
async fn no_other_method_body_or_upgrade() {
    for engine in ["hyper", "pitu-http"] {
        for (method, fields, body) in [
            ("POST", "", ""),
            ("PUT", "", ""),
            ("OPTIONS", "", ""),
            ("GET", "Content-Length: 4\r\n", "once"),
            ("GET", "Transfer-Encoding: chunked\r\n", "0\r\n\r\n"),
            ("GET", "Upgrade: h2c\r\nConnection: Upgrade\r\n", ""),
            ("GET", "Upgrade: websocket\r\nConnection: Upgrade\r\n", ""),
        ] {
            check(engine, method, fields, body, End::Close).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn no_first_use_answer_byte_timeout_or_departed_visitor() {
    for engine in ["hyper", "pitu-http"] {
        for end in [
            End::First,
            End::Partial(b"H"),
            End::Partial(b"HTTP/1.1 200 OK\r\nContent-Len"),
            End::Partial(b"HTTP/1.1 103 Early Hints\r\n\r\n"),
            End::Timeout,
            // With another request buffered, the visitor engine may not see EOF before the repeat.
            End::Leave,
        ] {
            check(engine, "GET", "", "", end).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_repeat_has_its_own_write_progress() {
    for engine in ["hyper", "pitu-http"] {
        check(engine, "GET", "", "", End::Stalled).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_fresh_socket_that_takes_nothing_counts_no_repeat() {
    for engine in ["hyper", "pitu-http"] {
        check(engine, "GET", "", "", End::Unsent).await;
    }
}
