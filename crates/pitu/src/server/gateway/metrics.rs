//! Requests that never need a listening socket.
use super::*;
use crate::config::Config;
use crate::live::Live;
use crate::metrics::End;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

const SHOP: &str = "[[sites]]\nid='shop'\nhost='example.com'\nport=8001\nredirect_from=['www.example.com']\nrate={requests=1,per_seconds=60,burst=0}\n[sites.maintenance]\n";

pub(in crate::server) fn gateway(live: &Arc<Live>, core: usize) -> (Arc<Gateway>, Origin) {
    let mut gateway = tests::gateway_at("", 8001).0;
    gateway.view = View::new(Arc::clone(live));
    gateway.core = core;
    let address = [192, 0, 2, 1].into();
    let origin = Origin {
        address,
        visitor: gateway.load.visitors.at(address),
        port: 80,
        ends: Ends {
            client: 1234,
            server: address,
        },
        certificate: None,
        drops: None,
    };
    (Arc::new(gateway), origin)
}

async fn ask(
    gateway: &Arc<Gateway>,
    origin: &Origin,
    method: &str,
    host: &str,
    status: u16,
) -> u64 {
    let (mut client, socket) = duplex(16384);
    let (_tx, stopping) = watch::channel(false);
    let server = Arc::clone(gateway).http1(socket, origin, stopping);
    let visit = async {
        let request = format!("{method} / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
        body.len() as u64
    };
    tokio::join!(server, visit).1
}

#[tokio::test(start_paused = true)]
async fn the_maintenance_page_belongs_to_its_site() {
    let pages = crate::maintenance::test_folder();
    let body = "<p>Back soon</p>";
    std::fs::write(pages.path().join("pages/shop.html"), body).unwrap();
    for engine in ["hyper", "pitu-http"] {
        let config = format!(
            "[server]\nvisitor_engine='{engine}'\n{SHOP}page='/var/lib/pitu/pages/shop.html'\n"
        );
        let live = Live::new(Config::parse(&config).unwrap()).unwrap();
        let live = Arc::new(live.with_metrics(1));
        let (gateway, origin) = gateway(&live, 0);
        let sent = ask(&gateway, &origin, "GET", "example.com", 503).await;
        assert_eq!(sent, body.len() as u64);
        let row = live.metrics("shop").unwrap();
        assert_eq!(row.requests(), 1);
        assert_eq!(row.responses(Some(StatusCode::SERVICE_UNAVAILABLE)), 1);
        assert_eq!(row.answers(End::Complete), 1);
        assert_eq!(row.response_body_bytes(), sent);
    }
}

#[tokio::test(start_paused = true)]
async fn metrics_follow_the_site_even_on_early_returns() {
    for engine in ["hyper", "pitu-http"] {
        let config =
            Config::parse(&format!("[server]\nvisitor_engine='{engine}'\n{SHOP}")).unwrap();
        let live = Live::new(config).unwrap();
        assert!(live.metrics("shop").is_none());
        let live = Arc::new(live.with_metrics(2));
        let (gateway, origin) = gateway(&live, 1);
        ask(&gateway, &origin, "GET", "unknown.example.com", 421).await;
        assert!(live.metrics("unknown.example.com").is_none());
        assert_eq!(live.metrics("shop").unwrap().requests(), 0);
        let mut sent = 0;
        for (count, method, host, status) in [
            (1, "GET", "www.example.com", 308),
            (2, "HEAD", "example.com", 503),
            (3, "GET", "example.com", 429),
        ] {
            sent += ask(&gateway, &origin, method, host, status).await;
            let row = live.metrics("shop").unwrap();
            assert_eq!(row.requests(), count);
            assert_eq!(row.answers(End::Complete), count);
            assert_eq!(
                row.responses(Some(StatusCode::from_u16(status).unwrap())),
                1
            );
            assert_eq!(row.response_body_bytes(), sent);
        }
    }
}

#[test]
fn metrics_sum_workers_and_reuse_only_consecutive_ids() {
    let live = Arc::new(
        Live::new(Config::parse(SHOP).unwrap())
            .unwrap()
            .with_metrics(4),
    );
    let together = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for core in 0..4 {
            let (gateway, origin) = gateway(&live, core);
            let barrier = &together;
            scope.spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                barrier.wait();
                runtime.block_on(ask(&gateway, &origin, "GET", "www.example.com", 308));
                let index = gateway.view.for_request().2.unwrap();
                let row = index.row("shop", core).unwrap();
                assert_eq!(row.requests(), 1);
                assert_eq!(row.answers(End::Complete), 1);
                assert_eq!(row.responses(Some(StatusCode::PERMANENT_REDIRECT)), 1);
            });
        }
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../target/metrics-{}.toml", std::process::id()));
    let reload = |text: &str| {
        std::fs::write(&path, text).unwrap();
        live.reload(&path)
    };
    let other = "[[sites]]\nhost='other.example.com'\nport=8002\n";
    let renamed = SHOP.replace("example.com", "new.example.com");
    reload(&format!("{other}{renamed}")).unwrap();
    assert!(reload("broken").is_err());
    assert_eq!(live.metrics("shop").unwrap().requests(), 4);
    reload(other).unwrap();
    assert!(live.metrics("shop").is_none());
    reload(SHOP).unwrap();
    assert_eq!(live.metrics("shop").unwrap().requests(), 0);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancelling_an_upload_keeps_its_wait_and_only_its_old_row() {
    use std::fs;
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap()
        .join(format!("metrics-upload-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("index.php"), "").unwrap();
    let socket = folder.join("s");
    let config =
        format!("[[sites]]\nhost='example.com'\npublic={folder:?}\nphp={{socket={socket:?}}}\n");
    let next = folder.join("next.toml");
    for engine in ["hyper", "pitu-http"] {
        let config = format!("[server]\nvisitor_engine='{engine}'\n{config}");
        let live = Live::new(Config::parse(&config).unwrap())
            .unwrap()
            .trusting(folder.clone())
            .with_metrics(2);
        let live = Arc::new(live);
        let (gateway, origin) = gateway(&live, 0);
        let revision = Arc::downgrade(&live.current());
        let program = {
            let now = live.current();
            let site = now.folders().of(&now.config().sites[0]).unwrap();
            Arc::downgrade(site.program().unwrap().0)
        };
        let (_, _, index) = gateway.view.for_request();
        let index = index.unwrap();
        let old = index.row("example.com", 0).unwrap();
        let retired = Arc::downgrade(&index);
        drop(index);
        let (mut client, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let mut server = Box::pin(Arc::clone(&gateway).http1(socket, &origin, stopping));
        client
            .write_all(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 10\r\n\r\npart")
            .await
            .unwrap();
        poll_fn(|cx| {
            assert!(server.as_mut().poll(cx).is_pending());
            if gateway.load.for_php.count() == 4 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        fs::write(&next, SHOP).unwrap();
        live.reload(&next).unwrap();
        assert!(retired.upgrade().is_none());
        assert!(program.upgrade().is_none());
        assert!(revision.upgrade().is_none());
        assert!(live.metrics("example.com").is_none());
        fs::write(&next, &config).unwrap();
        live.reload(&next).unwrap();
        assert_eq!(old.requests(), 0);
        tokio::time::advance(Duration::from_millis(700)).await;
        drop(server);
        assert_eq!(old.requests(), 1);
        assert_eq!(old.answers(End::Unknown), 1);
        assert_eq!(old.responses(None), 1);
        assert_eq!(old.received_bytes(), 4);
        assert_eq!(old.duration_us(), 700_000);
        assert_eq!(live.metrics("example.com").unwrap().requests(), 0);
    }
    fs::remove_dir_all(folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stream_past_its_deadline_does_not_charge_its_neighbour() {
    let live = Arc::new(
        Live::new(Config::parse(SHOP).unwrap())
            .unwrap()
            .with_metrics(1),
    );
    let (gateway, origin) = gateway(&live, 0);
    let (client, socket) = duplex(16_384);
    let (_tx, stopping) = watch::channel(false);
    let server = gateway.visitor_http2(socket, &origin, stopping);
    let visit = async {
        let (mut sender, connection) = h2::client::Builder::new()
            .initial_window_size(0)
            .handshake::<_, Bytes>(client)
            .await
            .unwrap();
        tokio::spawn(connection);
        let redirect = Request::get("http://www.example.com/").body(()).unwrap();
        let (first, _) = sender.send_request(redirect, true).unwrap();
        let mut first = first.await.unwrap();
        assert_eq!(first.status(), 308);
        let head = Request::head("http://example.com/").body(()).unwrap();
        let (second, _) = sender.send_request(head, true).unwrap();
        assert_eq!(second.await.unwrap().status(), 503);
        assert_eq!(live.metrics("shop").unwrap().requests(), 1);
        // The stream cannot send even one byte until we open the window.
        let error = first.body_mut().data().await.unwrap().unwrap_err();
        assert_eq!(error.reason(), Some(h2::Reason::CANCEL));
    };
    tokio::join!(server, visit);
    let row = live.metrics("shop").unwrap();
    assert_eq!(row.requests(), 2);
    assert_eq!(row.answers(End::Complete), 1);
    assert_eq!(row.answers(End::Limit), 1);
    assert_eq!(row.response_body_bytes(), 0);
}

async fn stalled_downloads(own: bool, window: u32) -> crate::metrics::SiteMetrics {
    let files = crate::maintenance::test_folder();
    let folder = files.path().canonicalize().unwrap();
    std::fs::write(folder.join("large.txt"), vec![b'x'; 1 << 20]).unwrap();
    let config = format!("[[sites]]\nhost='example.com'\nport=8001\npublic={folder:?}\n");
    let live = Live::new(Config::parse(&config).unwrap()).unwrap();
    let live = Arc::new(live.trusting(folder).with_metrics(1));
    let (gateway, origin) = gateway(&live, 0);
    let (client, socket) = duplex(16_384);
    let (_tx, stopping) = watch::channel(false);
    let server = async {
        if own {
            gateway.visitor_http2(socket, &origin, stopping).await;
        } else {
            gateway.http2(socket, &origin, stopping).await;
        }
    };
    let visit = async {
        let (mut sender, connection) = h2::client::Builder::new()
            .initial_window_size(window)
            .handshake::<_, Bytes>(client)
            .await
            .unwrap();
        tokio::spawn(connection);
        let mut get = || {
            let request = Request::get("http://example.com/large.txt")
                .body(())
                .unwrap();
            sender.send_request(request, true).unwrap().0
        };
        let (one, two) = tokio::join!(get(), get());
        let (mut one, mut two) = (one.unwrap(), two.unwrap());
        assert_eq!(
            (one.status(), two.status()),
            (StatusCode::OK, StatusCode::OK)
        );
        let mut remaining = (2 * window).min(65_535) as usize;
        while remaining > 0 {
            let part = tokio::select! {
                part = one.body_mut().data() => part,
                part = two.body_mut().data() => part,
            };
            remaining -= part.unwrap().unwrap().len();
        }
        assert_eq!(live.metrics("example.com").unwrap().requests(), 0);
        // No more window updates. Keep both streams until the server ends them.
        tokio::time::pause();
        for response in [&mut one, &mut two] {
            assert!(response.body_mut().data().await.unwrap().is_err());
        }
        tokio::time::resume();
    };
    tokio::join!(server, visit);
    live.metrics("example.com").unwrap()
}

#[tokio::test]
async fn only_a_stream_limit_names_the_download_with_hyper() {
    check_windows(false).await;
}

#[tokio::test]
async fn only_a_stream_limit_names_the_download_with_pitu_http() {
    check_windows(true).await;
}

async fn check_windows(own: bool) {
    for (window, end) in [(1024, End::Limit), (1 << 20, End::Unknown)] {
        let row = stalled_downloads(own, window).await;
        assert_eq!(row.requests(), 2);
        assert_eq!(row.answers(end), 2, "{window} {row:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn metrics_count_only_decisions_without_a_site_across_engines() {
    let config = format!("[server]\nvisitor_engine='hyper'\n{SHOP}");
    let start = || Live::new(Config::parse(&config).unwrap()).unwrap();
    let live = Arc::new(start().with_metrics(1));
    let (gateway, origin) = gateway(&live, 0);
    let totals = || live.server_metrics(&gateway.load, None).unwrap();
    assert!(start().server_metrics(&gateway.load, None).is_none());
    ask(&gateway, &origin, "GET", "unknown.example.com", 421).await;
    assert_eq!(totals().refused_without_site, 1);
    let file = std::env::temp_dir().join(format!("no-site-{}.toml", std::process::id()));
    std::fs::write(
        &file,
        format!("[server]\nvisitor_engine='pitu-http'\n{SHOP}"),
    )
    .unwrap();
    live.reload(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    ask(&gateway, &origin, "GET", "example.com", 503).await;
    ask(&gateway, &origin, "GET", "example.com", 429).await;
    assert_eq!(totals().refused_without_site, 1);
    let limit = amount(live.current().server().connections());
    let _full = gateway.load.requests.hold(limit);
    ask(&gateway, &origin, "GET", "example.com", 503).await;
    assert_eq!(totals().refused_without_site, 2);
    assert_eq!(live.metrics("shop").unwrap().requests(), 2);
    assert_eq!(
        start()
            .with_metrics(1)
            .server_metrics(&gateway.load, None)
            .unwrap()
            .refused_without_site,
        0
    );
}

// Compress the whole burst into one read, so no answer can free a place.
fn packed_heads() -> Vec<u8> {
    use pitu_http::fields::{integer, request::Gather};
    use pitu_http::http2::frame::{PREFACE, write};
    let mut fields = Gather::default();
    fields.add(b":method", b"GET", false);
    fields.add(b":scheme", b"http", false);
    fields.add(b":path", b"/", false);
    fields.add(b":authority", b"example.com", false);
    for _ in 0..8 {
        fields.add(b"x", b"", false);
    }
    let base = fields.finish(http::Version::HTTP_2).unwrap().memory;
    let limit = 2 * 1024 * 1024;
    let value = (limit / 100 - base) / 7;
    let room = limit - 100 * (base + value * 7);
    let mut bytes = PREFACE.to_vec();
    write::settings(&mut bytes, &[]);
    for i in 0..300 {
        write::headers(&mut bytes, i * 2 + 1, true, 16384, |block| {
            block.extend_from_slice(b"\x82\x86\x84\x01\x0bexample.com");
            if i > 100 {
                return;
            }
            // Index the large value once. The next references use HPACK slot 62.
            if i == 0 {
                block.extend_from_slice(b"\x40\x01x");
                integer::write(block, 0, 7, value as u64);
                block.resize(block.len() + value, b'a');
            }
            block.extend_from_slice(&[0xbe; 7][usize::from(i == 0)..]);
            let padding = match i {
                99 => room + 1,
                100 => room,
                _ => 0,
            };
            block.extend_from_slice(b"\x00\x01x");
            integer::write(block, 0, 7, padding as u64);
            block.resize(block.len() + padding, b'b');
        });
    }
    bytes
}

#[tokio::test(start_paused = true)]
async fn metrics_http2_at_both_limits_and_out_of_reset_credit() {
    let config = Config::parse(&format!("[server]\nvisitor_engine='pitu-http'\n{SHOP}")).unwrap();
    let live = Arc::new(Live::new(config).unwrap().with_metrics(1));
    let (gateway, origin) = gateway(&live, 0);
    let burst = packed_heads();
    let (mut client, socket) = duplex(burst.len());
    client.write_all(&burst).await.unwrap();
    client.shutdown().await.unwrap();
    let (_tx, stopping) = watch::channel(false);
    Arc::clone(&gateway)
        .visitor_http2(socket, &origin, stopping)
        .await;
    let totals = live.server_metrics(&gateway.load, None).unwrap();
    // One byte over, then exactly 2 MiB and 100 streams. Even the reset
    // that ends the connection belongs to exactly one of the two counts.
    assert_eq!(totals.http2_header_limit, 1);
    assert_eq!(totals.http2_stream_limit, 199);
    assert_eq!(totals.refused_without_site, 0);
    let folder = crate::maintenance::test_folder();
    let file = folder.path().join("hyper.toml");
    std::fs::write(&file, format!("[server]\nvisitor_engine='hyper'\n{SHOP}")).unwrap();
    live.reload(&file).unwrap();
    assert_eq!(live.server_metrics(&gateway.load, None).unwrap(), totals);
}

#[tokio::test]
async fn both_queue_failures_keep_the_same_answer_and_separate_counts_in_the_log() {
    use crate::failures::Writer;
    use crate::metrics::SiteMetrics;
    use crate::server::observation::Guard;
    use crate::turns::NoTurn;
    use http_body_util::BodyExt;

    let (tx, rx) = std::sync::mpsc::channel();
    let writer = Writer::start(move |line| tx.send(line.to_owned()).unwrap()).unwrap();
    let (mut gateway, site, _) = tests::gateway_at("", 8001);
    gateway.log = Log::new(Some(writer.failures()));
    let row = Arc::new(SiteMetrics::default());
    for cause in [NoTurn::Full, NoTurn::Expired] {
        let watch = gateway.watch();
        let guard = Box::new(Guard::new(Arc::clone(&row), Instant::now(), &watch));
        let response = gateway.failed(
            &Destination::from(&site),
            Failure::AllBusy(8, cause),
            Pending::default(),
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "10");
        let guard = guard.handoff(&response, false);
        let reply = Reply::new(
            response.into_body(),
            watch,
            Reservation::Direct(None),
            Pending::default(),
            None,
            true,
            guard,
        );
        assert_eq!(
            reply.collect().await.unwrap().to_bytes(),
            "503 Service Unavailable\n"
        );
    }
    assert_eq!(row.requests(), 2);
    assert_eq!(row.responses(Some(StatusCode::SERVICE_UNAVAILABLE)), 2);
    assert_eq!(row.answers(End::Complete), 2);
    writer.finish().await;
    let lines: Vec<_> = rx.try_iter().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("Site shop: the queue for 8 PHP processes is full (503)"));
    assert!(lines[1].ends_with(
        "Site shop: a request waited 10 seconds in the queue for 8 PHP processes (503)"
    ));
}
