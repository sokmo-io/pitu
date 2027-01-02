//! Count only the shared state for an upload, on the thread serving both connections.
use super::*;
use crate::parts;
use crate::server::{Origin, gateway::tests::gateway_at, php::Ends, transfer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::watch;

fn counts() -> (usize, usize, usize, usize) {
    (
        parts::ALLOCATIONS.replace(0),
        parts::LOCKS.replace(0),
        transfer::ALLOCATIONS.replace(0),
        transfer::LOCKS.replace(0),
    )
}

fn assert_requests(gateway: &Gateway, open: usize) {
    assert_eq!(gateway.load.requests.count(), open);
    assert_eq!(gateway.requests.count(), open);
}

async fn head(stream: &mut BufReader<DuplexStream>) -> String {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut head).await.unwrap(), 0, "{head}");
    }
    head
}

fn origin(gateway: &Gateway) -> Origin {
    let address = [192, 0, 2, 1].into();
    Origin {
        address,
        visitor: gateway.load.visitors.at(address),
        port: 80,
        ends: Ends {
            client: 1234,
            server: address,
        },
        certificate: None,
        drops: None,
    }
}

async fn setup(
    visitor: &str,
    client: &str,
    many: bool,
    room: usize,
) -> (Arc<Gateway>, Origin, DuplexStream) {
    setup_log(visitor, client, many, room, None).await
}

async fn setup_log(
    visitor: &str,
    client: &str,
    many: bool,
    room: usize,
    log: Option<crate::server::Log>,
) -> (Arc<Gateway>, Origin, DuplexStream) {
    let settings = format!("visitor_engine='{visitor}'\napplication_client='{client}'");
    let (mut gateway, _, mut route) = gateway_at(&settings, 8001);
    if let Some(log) = log {
        let config = gateway.view.current().config().clone();
        let live = crate::live::Live::new(config).unwrap().with_metrics(1);
        gateway.view = crate::live::View::new(Arc::new(live));
        gateway.log = log;
    }
    let gateway = Arc::new(gateway);
    let origin = origin(&gateway);
    route.many = many;
    // The first request has no previous exchange to rely on.
    let app = if client == "pitu-http" {
        fresh(&gateway, room)
    } else {
        lend(&gateway, route, room).await.0
    };
    (gateway, origin, app)
}

async fn lend(
    gateway: &Arc<Gateway>,
    route: Route,
    room: usize,
) -> (DuplexStream, Option<Current>) {
    let (stream, app) = duplex(room);
    if gateway.view.current().server().application_client == crate::config::ApplicationClient::Hyper
    {
        let current = Current::default();
        let socket = Reported::new(stream, current.clone());
        let (sender, connection) = client::handshake(TokioIo::new(socket)).await.unwrap();
        let task = Some(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let connection = Application {
            sender,
            current: current.clone(),
            task,
        };
        gateway.pools[0].put(route, Instant::now(), connection);
        (app, Some(current))
    } else {
        gateway.keep_test(route.owner, stream);
        (app, None)
    }
}

async fn http2(
    gateway: &Arc<Gateway>,
    origin: &Origin,
    stream: DuplexStream,
    stopping: watch::Receiver<bool>,
) {
    let engine = gateway.view.current().server().visitor_engine;
    match engine {
        crate::config::VisitorEngine::Hyper => {
            Arc::clone(gateway).http2(stream, origin, stopping).await;
        }
        crate::config::VisitorEngine::PituHttp => {
            Arc::clone(gateway)
                .visitor_http2(stream, origin, stopping)
                .await;
        }
    }
}

async fn kept(visitor: &str, client: &str, many: bool) -> (usize, usize, usize, usize) {
    let (gateway, origin, app) = setup(visitor, client, many, 16384).await;
    let serve = async {
        let mut app = BufReader::new(app);
        for _ in 0..2 {
            assert!(head(&mut app).await.starts_with("GET / HTTP/1.1"));
            app.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
        }
    };
    let (stream, socket) = duplex(16384);
    let (_tx, stopping) = watch::channel(false);
    let server = async {
        if many {
            http2(&gateway, &origin, socket, stopping).await;
        } else {
            gateway.http1(socket, &origin, stopping).await;
        }
    };
    let visit = async {
        if many {
            let (mut sender, connection) = h2::client::handshake(stream).await.unwrap();
            tokio::spawn(connection);
            for _ in 0..2 {
                let request = Request::get("http://shop/").body(()).unwrap();
                counts();
                let (answer, _) = sender.send_request(request, true).unwrap();
                assert_eq!(answer.await.unwrap().status(), 204);
            }
        } else {
            let mut visitor = BufReader::new(stream);
            for _ in 0..2 {
                counts();
                visitor
                    .write_all(b"GET / HTTP/1.1\r\nHost: shop\r\n\r\n")
                    .await
                    .unwrap();
                assert!(head(&mut visitor).await.starts_with("HTTP/1.1 204"));
            }
        }
        let result = counts();
        println!("{visitor} to {client} h2={many}: {result:?}");
        result
    };
    tokio::join!(serve, server, visit).2
}

// #140, second GET on the same two connections. The default client used
// one Transfer and locked it five times over HTTP/1.1 or four over HTTP/2.
#[tokio::test(start_paused = true)]
async fn a_kept_get_needs_no_shared_upload_with_the_default_client() {
    for visitor in ["hyper", "pitu-http"] {
        for many in [false, true] {
            assert_eq!(kept(visitor, "pitu-http", many).await, (0, 0, 0, 0));
            // The order in which hyper polls the two tasks can cost another lock.
            let (held, locks, shared, progress) = kept(visitor, "hyper", many).await;
            assert_eq!((held, locks, shared), (0, 0, 1));
            assert!(matches!(progress, 6 | 7), "{progress}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_head_the_answer_and_a_missing_upload_have_separate_limits() {
    for visitor in ["hyper", "pitu-http"] {
        for client in ["hyper", "pitu-http"] {
            for (room, extra, code, seconds) in [
                (16384, "", 504, 300),
                (8, "", 504, 3600),
                (16384, "Content-Length: 1\r\n", 408, 20),
            ] {
                let (gateway, origin, _app) = setup(visitor, client, false, room).await;
                let (stream, socket) = duplex(16384);
                let (_tx, stopping) = watch::channel(false);
                let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
                let visit = async {
                    let mut stream = BufReader::new(stream);
                    let get = format!("GET / HTTP/1.1\r\nHost: shop\r\n{extra}\r\n");
                    let start = Instant::now();
                    stream.write_all(get.as_bytes()).await.unwrap();
                    let answer = head(&mut stream).await;
                    assert!(
                        answer.starts_with(&format!("HTTP/1.1 {code} ")),
                        "{visitor} {client} {answer}"
                    );
                    assert_eq!(
                        start.elapsed().as_secs(),
                        seconds,
                        "{visitor} {client} {extra}"
                    );
                };
                tokio::join!(server, visit);
                assert_requests(&gateway, 0);
                assert!(origin.visitor.ask(1).is_some());
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_empty_data_frame_still_ends_an_upload() {
    for visitor in ["hyper", "pitu-http"] {
        for client in ["hyper", "pitu-http"] {
            let (gateway, origin, app) = setup(visitor, client, true, 16384).await;
            let (stream, socket) = duplex(16384);
            let (_tx, stopping) = watch::channel(false);
            let server = http2(&gateway, &origin, socket, stopping);
            let visit = async {
                let mut app = BufReader::new(app);
                let (mut sender, connection) = h2::client::handshake(stream).await.unwrap();
                tokio::spawn(connection);
                counts();
                let request = Request::get("http://shop/").body(()).unwrap();
                let (answer, mut upload) = sender.send_request(request, false).unwrap();
                let request = head(&mut app).await;
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("transfer-encoding: chunked")
                );
                let (held, locks, shared, progress) = counts();
                assert_eq!(held, usize::from(visitor == "hyper"));
                assert_eq!(locks > 0, visitor == "hyper");
                assert_eq!(shared, 1);
                assert!(progress > 0);
                upload.send_data(hyper::body::Bytes::new(), true).unwrap();
                assert_eq!(head(&mut app).await, "0\r\n\r\n");
                assert_requests(&gateway, 1);
                assert!(origin.visitor.ask(1).is_none());
                app.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                    .await
                    .unwrap();
                assert_eq!(answer.await.unwrap().status(), 204);
            };
            tokio::join!(server, visit);
            assert_requests(&gateway, 0);
            assert!(origin.visitor.ask(1).is_some());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_head_keeps_its_place_until_hyper_drops_it() {
    use std::task::{Context, Waker};
    for visitor in ["hyper", "pitu-http"] {
        let (gateway, origin, _app) = setup(visitor, "hyper", false, 16384).await;
        let (mut stream, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let mut server = Box::pin(Arc::clone(&gateway).http1(socket, &origin, stopping));
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: shop\r\n\r\n")
            .await
            .unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(server.as_mut().poll(&mut cx).is_pending());
        assert_requests(&gateway, 1);
        // The connection task has the request but has not had a turn yet.
        drop(server);
        assert_requests(&gateway, 1);
        assert!(origin.visitor.ask(1).is_none());
        tokio::task::yield_now().await;
        assert_requests(&gateway, 0);
        assert!(origin.visitor.ask(1).is_some());
    }
}

/// Only the default client can pass a WebSocket on.
#[tokio::test(start_paused = true)]
async fn a_websocket_keeps_both_places_until_it_ends() {
    for visitor in ["hyper", "pitu-http"] {
        let (gateway, origin, app) = setup(visitor, "pitu-http", false, 16384).await;
        let (stream, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
        let visit = async {
            let (mut stream, mut app) = (BufReader::new(stream), BufReader::new(app));
            let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
            let ask = format!("GET / HTTP/1.1\r\nHost: shop\r\nExpect: 100-continue\r\n{upgrade}");
            stream.write_all(ask.as_bytes()).await.unwrap();
            let asked = head(&mut app).await;
            assert!(!asked.to_ascii_lowercase().contains("expect:"));
            let answer = format!("HTTP/1.1 101 Switching Protocols\r\n{upgrade}");
            app.write_all(answer.as_bytes()).await.unwrap();
            // Known difference from RFC 9110 section 7.8. The first answer is 101.
            assert!(head(&mut stream).await.starts_with("HTTP/1.1 101"));
            stream.write_all(b"hello").await.unwrap();
            app.read_exact(&mut [0; 5]).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_requests(&gateway, 1);
            assert!(origin.visitor.ask(1).is_none());
        };
        tokio::join!(server, visit);
        assert_requests(&gateway, 0);
        assert!(origin.visitor.ask(1).is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn an_empty_get_keeps_both_places_while_its_answer_waits() {
    for visitor in ["hyper", "pitu-http"] {
        for client in ["hyper", "pitu-http"] {
            let (gateway, origin, app) = setup(visitor, client, true, 16384).await;
            let (stream, socket) = duplex(16384);
            let (stop, stopping) = watch::channel(false);
            let server = http2(&gateway, &origin, socket, stopping);
            let visit = async {
                let mut app = BufReader::new(app);
                let (mut sender, connection) = h2::client::Builder::new()
                    .initial_window_size(1)
                    .handshake::<_, hyper::body::Bytes>(stream)
                    .await
                    .unwrap();
                tokio::spawn(connection);
                let request = Request::get("http://shop/").body(()).unwrap();
                let (answer, _) = sender.send_request(request, true).unwrap();
                assert!(head(&mut app).await.starts_with("GET / HTTP/1.1"));
                app.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab")
                    .await
                    .unwrap();
                let mut body = answer.await.unwrap().into_body();
                assert_eq!(body.data().await.unwrap().unwrap(), "a");
                stop.send(true).unwrap();
                assert_requests(&gateway, 1);
                assert!(origin.visitor.ask(1).is_none());
                body.flow_control().release_capacity(1).unwrap();
                assert_eq!(body.data().await.unwrap().unwrap(), "b");
            };
            tokio::join!(server, visit);
            assert_requests(&gateway, 0);
            assert!(origin.visitor.ask(1).is_some());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn only_the_engine_can_rule_out_a_body_on_a_kept_connection() {
    for visitor in ["hyper", "pitu-http"] {
        for client in ["hyper", "pitu-http"] {
            let (gateway, origin, app) = setup(visitor, client, false, 16384).await;
            let (stream, socket) = duplex(16384);
            let (_tx, stopping) = watch::channel(false);
            let server = gateway.http1(socket, &origin, stopping);
            let visit = async {
                let mut stream = BufReader::new(stream);
                let mut app = BufReader::new(app);
                for (method, extra, data, shared) in [
                    ("GET", "", "", 0),
                    (
                        "GET",
                        "Content-Length: 3\r\nExpect: 100-continue\r\n",
                        "abc",
                        1,
                    ),
                    ("POST", "", "", 0),
                    ("GET", "Transfer-Encoding: chunked\r\n", "0\r\n\r\n", 1),
                    ("GET", "Content-Length: 0\r\n", "", 0),
                    (
                        "GET",
                        "Connection: Upgrade\r\nUpgrade: websocket\r\n",
                        "",
                        1,
                    ),
                ] {
                    counts();
                    let get = format!("{method} / HTTP/1.1\r\nHost: shop\r\n{extra}\r\n");
                    stream.write_all(get.as_bytes()).await.unwrap();
                    if extra.contains("Expect") {
                        assert!(head(&mut stream).await.starts_with("HTTP/1.1 100"));
                    }
                    stream.write_all(data.as_bytes()).await.unwrap();
                    let sent = head(&mut app).await.to_ascii_lowercase();
                    assert!(!sent.contains("expect:"));
                    if method == "POST" {
                        assert!(sent.contains("content-length: 0"));
                    }
                    let mut got = vec![0; data.len()];
                    app.read_exact(&mut got).await.unwrap();
                    assert_eq!(got, data.as_bytes());
                    app.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                        .await
                        .unwrap();
                    assert!(head(&mut stream).await.starts_with("HTTP/1.1 204"));
                    let (_, _, transfers, locks) = counts();
                    let shared = shared.max(usize::from(client == "hyper"));
                    assert_eq!(transfers, shared, "{visitor} {client} {extra}");
                    assert_eq!(locks > 0, shared > 0);
                }
            };
            tokio::join!(server, visit);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn each_write_of_a_blocked_head_buys_time_to_take_the_rest() {
    use tokio::time::sleep;
    for extra in ["", "Connection: Upgrade\r\nUpgrade: websocket\r\n"] {
        let (gateway, origin, app) = setup("hyper", "pitu-http", false, 8).await;
        let (stream, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let server = gateway.http1(socket, &origin, stopping);
        let visit = async {
            let mut stream = BufReader::new(stream);
            let mut app = BufReader::new(app);
            let get = format!("GET / HTTP/1.1\r\nHost: shop\r\n{extra}\r\n");
            stream.write_all(get.as_bytes()).await.unwrap();
            // Each pause fits the idle limit, but together they exceed it.
            for _ in 0..2 {
                app.read_exact(&mut [0; 8]).await.unwrap();
                sleep(Duration::from_secs(2000)).await;
            }
            head(&mut app).await;
            // The response limit starts with the last write.
            sleep(Duration::from_secs(299)).await;
            app.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
            assert!(head(&mut stream).await.starts_with("HTTP/1.1 204"));
        };
        tokio::join!(server, visit);
    }
}

#[tokio::test(start_paused = true)]
async fn an_early_answer_leaves_the_place_with_the_blocked_head() {
    for extra in ["", "Connection: Upgrade\r\nUpgrade: websocket\r\n"] {
        let (gateway, origin, app) = setup("hyper", "pitu-http", false, 8).await;
        let (stream, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
        let visit = async {
            let mut stream = BufReader::new(stream);
            let mut app = BufReader::new(app);
            let get = format!("GET / HTTP/1.1\r\nHost: shop\r\n{extra}\r\n");
            counts();
            stream.write_all(get.as_bytes()).await.unwrap();
            app.read_exact(&mut [0; 8]).await.unwrap();
            app.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
            assert!(head(&mut stream).await.starts_with("HTTP/1.1 204"));
            assert_eq!(counts().2, 1);
            assert_requests(&gateway, 1);
            assert!(origin.visitor.ask(1).is_none());
            head(&mut app).await;
        };
        tokio::join!(server, visit);
        assert_requests(&gateway, 0);
        assert!(origin.visitor.ask(1).is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn time_spent_connecting_does_not_count_against_a_blocked_write() {
    use crate::server::{Agreed, Facts};
    use http_body_util::{Either, Empty};

    let mut reservation = transfer::Reservation::Shared(Arc::new(Transfer::new(None)));
    tokio::time::advance(Duration::from_secs(10)).await;
    let (gateway, site, route) = gateway_at("", 8001);
    let gateway = Arc::new(gateway);
    let (mut stream, _app) = duplex(1);
    stream.write_all(b"x").await.unwrap();
    gateway.keep_test(route.owner, stream);
    let destination = Destination::from(&site);
    let agreed = Agreed::default();
    let facts = Facts {
        origin: &origin(&gateway),
        many: false,
        tells_room: false,
        agreed: Some(&agreed),
        uploading: None,
    };
    let request = Request::get("/")
        .header(header::HOST, "shop")
        .body(Either::Left(Empty::new()))
        .unwrap();
    let start = Instant::now();
    let result = gateway
        .exchange(
            request,
            &destination,
            &facts,
            &gateway.watch(),
            &mut reservation,
            false,
        )
        .await;
    assert!(matches!(result, Err(Failure::Application(Reason::NotRead))));
    assert_eq!(start.elapsed().as_secs(), 3600);
}

#[tokio::test]
async fn failure_reasons_at_handoff() {
    use crate::failures::Writer;
    use crate::metrics::End;
    use crate::server::Log;

    for visitor in ["hyper", "pitu-http"] {
        for client in ["hyper", "pitu-http"] {
            for (answer, code, end, reason) in [
                (
                    "",
                    502,
                    End::Complete,
                    "closed the connection before it answered (502)",
                ),
                (
                    "HTTP/1.1 200 OK\r\nX: private",
                    502,
                    End::Complete,
                    "broke off in the headers",
                ),
                (
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 2\r\n\r\nno",
                    502,
                    End::Complete,
                    "",
                ),
                (
                    "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\npart",
                    200,
                    End::Application,
                    "broke off in the middle",
                ),
                (
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\nprivate\r\n",
                    200,
                    End::Application,
                    "sent an invalid body",
                ),
            ] {
                let (tx, rx) = std::sync::mpsc::channel();
                let writer = Writer::start(move |line| tx.send(line.to_owned()).unwrap()).unwrap();
                let log = Log::new(Some(writer.failures()));
                let (gateway, origin, app) =
                    setup_log(visitor, client, false, 8192, Some(log)).await;
                let (mut stream, socket) = duplex(8192);
                let (_tx, stopping) = watch::channel(false);
                let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
                let visit = async {
                    stream
                        .write_all(
                            b"GET /?private HTTP/1.1\r\nHost: shop\r\nConnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    let mut reply = Vec::new();
                    stream.read_to_end(&mut reply).await.unwrap();
                    assert!(
                        reply.starts_with(format!("HTTP/1.1 {code} ").as_bytes()),
                        "{client} {visitor} {reason}: {reply:?}"
                    );
                };
                let serve = async move {
                    let mut app = BufReader::new(app);
                    head(&mut app).await;
                    app.write_all(answer.as_bytes()).await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(server, visit, serve)
                })
                .await
                .unwrap();
                let row = gateway.view.live().metrics("shop").unwrap();
                assert_eq!(row.requests(), 1);
                assert_eq!(row.responses(Some(StatusCode::from_u16(code).unwrap())), 1);
                assert_eq!(row.answers(end), 1, "{client} {visitor} {reason}");
                writer.finish().await;
                let lines: Vec<_> = rx.try_iter().collect();
                assert_eq!(lines.len(), usize::from(!reason.is_empty()), "{lines:?}");
                for line in lines {
                    assert!(!line.contains("private"));
                    assert!(line.contains(reason), "{client} {visitor} {reason}: {line}");
                }
            }
        }
    }
}

// A new socket and a pooled one must be distinguishable, even without TCP.
fn fresh(gateway: &Gateway, room: usize) -> DuplexStream {
    let (socket, app) = duplex(room);
    assert!(gateway.fresh.lock().unwrap().replace(socket).is_none());
    app
}

mod kept_close;
mod repeat;
