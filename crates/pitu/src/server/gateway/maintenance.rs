//! Visitors on in-memory connections, without an application.

use super::*;
use crate::config::Config;
use crate::live::Live;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

fn closed(engine: &str) -> (Arc<Gateway>, Origin) {
    let text = format!(
        "[server]\nvisitor_engine='{engine}'\n[networks]\nfront=['192.0.2.1']\n\
        [[sites]]\nhost='example.com'\nport=8001\ntrusted_proxies={{from=['front'],header='x-forwarded-for'}}\n\
        rate={{requests=1,per_seconds=60,burst=0}}\n[sites.maintenance]"
    );
    configured(&text)
}

fn configured(text: &str) -> (Arc<Gateway>, Origin) {
    let mut gateway = tests::gateway_at("", 8001).0;
    let config = Config::parse(text).unwrap();
    gateway.view = View::new(Arc::new(Live::new(config).unwrap()));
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

#[tokio::test(start_paused = true)]
async fn a_partial_request_does_not_cut_short_the_page_with_hyper() {
    slow_reader("hyper").await;
}

#[tokio::test(start_paused = true)]
async fn a_partial_request_does_not_cut_short_the_page_with_pitu_http() {
    slow_reader("pitu-http").await;
}

async fn slow_reader(engine: &str) {
    let (gateway, origin) = closed(engine);
    // Even the headers of the maintenance page cannot leave in one write.
    let (mut client, socket) = duplex(64);
    let (_tx, stopping) = watch::channel(false);
    let server = gateway.http1(socket, &origin, stopping);
    let visit = async {
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();
        let mut reply = vec![client.read_u8().await.unwrap()];
        client.write_all(b"GET / HTTP/1.1\r\nHo").await.unwrap();
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            reply.push(client.read_u8().await.unwrap());
        }
        let drain = Instant::now();
        client.read_to_end(&mut reply).await.unwrap();
        let reply = String::from_utf8(reply).unwrap();
        assert!(
            reply.ends_with("\r\n\r\n503 Service Unavailable\n"),
            "{reply}"
        );
        assert_eq!(drain.elapsed().as_secs(), 10);
    };
    tokio::join!(server, visit);
}

#[tokio::test(start_paused = true)]
async fn maintenance_precedes_upload_and_upgrade_but_uses_rate_allowance() {
    for engine in ["hyper", "pitu-http"] {
        for (method, extra) in [
            (
                "POST",
                "Content-Length: 999999999\r\nExpect: 100-continue\r\n",
            ),
            (
                "GET",
                "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            ),
            ("HEAD", "Content-Length: 999999999\r\n"),
        ] {
            let (gateway, origin) = closed(engine);
            for code in [503, 429] {
                let (mut client, socket) = duplex(16384);
                let (_tx, stopping) = watch::channel(false);
                let server = Arc::clone(&gateway).http1(socket, &origin, stopping);
                let visit = async {
                    let request = format!(
                        "{method} /build/assets/app-BkX3f9aZ.js HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-Proto: https\r\nAccept-Encoding: gzip, zstd\r\nConnection: close\r\n{extra}\r\n"
                    );
                    client.write_all(request.as_bytes()).await.unwrap();
                    let mut reply = String::new();
                    client.read_to_string(&mut reply).await.unwrap();
                    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
                    let head = head.to_ascii_lowercase();
                    assert!(
                        head.starts_with(&format!("http/1.1 {code} ")),
                        "{engine} {head}"
                    );
                    if code == 503 {
                        for line in [
                            "retry-after: 300",
                            "cache-control: no-store",
                            "strict-transport-security: max-age=31536000",
                            "x-content-type-options: nosniff",
                            "x-frame-options: sameorigin",
                            "referrer-policy: strict-origin-when-cross-origin",
                            "content-type: text/plain; charset=utf-8",
                        ] {
                            assert!(
                                head.lines().any(|found| found == line),
                                "{line} missing in {head}"
                            );
                        }
                        assert!(!head.contains("content-encoding:"));
                        assert_eq!(
                            body,
                            if method == "HEAD" {
                                ""
                            } else {
                                "503 Service Unavailable\n"
                            }
                        );
                    }
                };
                tokio::join!(server, visit);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn maintenance_over_http2_answers_before_data() {
    let (gateway, origin) = closed("pitu-http");
    let (client, socket) = duplex(16384);
    let (_tx, stopping) = watch::channel(false);
    let server = gateway.visitor_http2(socket, &origin, stopping);
    let visit = async {
        let (mut sender, connection) = h2::client::handshake(client).await.unwrap();
        tokio::spawn(connection);
        let request = Request::post("http://example.com/")
            .header("content-length", "999999999")
            .body(())
            .unwrap();
        let (response, _upload) = sender.send_request(request, false).unwrap();
        let answer = response.await.unwrap();
        assert_eq!(answer.status(), 503);
        assert_eq!(answer.headers()["retry-after"], "300");
        assert_eq!(answer.headers()["cache-control"], "no-store");
        assert!(
            !answer
                .headers()
                .contains_key(header::STRICT_TRANSPORT_SECURITY)
        );
        let mut body = answer.into_body();
        assert_eq!(
            body.data().await.unwrap().unwrap(),
            "503 Service Unavailable\n"
        );
    };
    tokio::join!(server, visit);
}

#[tokio::test(start_paused = true)]
async fn maintenance_missing_page_does_not_hide_a_later_page() {
    let folder = crate::maintenance::test_folder();
    std::fs::write(folder.path().join("pages/other.html"), "Back soon").unwrap();
    for engine in ["hyper", "pitu-http"] {
        let (gateway, origin) = configured(&format!(
            "[server]\nvisitor_engine='{engine}'\n\
             [[sites]]\nhost='example.com'\nport=8001\n[sites.maintenance]\n\
             retry_after_seconds=17\npage='/var/lib/pitu/pages/missing.html'\n\
             [[sites]]\nhost='other.example.com'\nport=8002\n[sites.maintenance]\n\
             page='/var/lib/pitu/pages/other.html'"
        ));
        let (mut client, socket) = duplex(16384);
        let (_tx, stopping) = watch::channel(false);
        let server = gateway.http1(socket, &origin, stopping);
        let visit = async {
            let requests = "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n\
                            GET / HTTP/1.1\r\nHost: other.example.com\r\nConnection: close\r\n\r\n";
            client.write_all(requests.as_bytes()).await.unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).await.unwrap();
            let (first, rest) = reply.split_once("\r\n\r\n").unwrap();
            assert!(first.starts_with("HTTP/1.1 503 "), "{first}");
            assert!(
                first
                    .to_ascii_lowercase()
                    .lines()
                    .any(|line| line == "retry-after: 17")
            );
            let second = rest.strip_prefix("503 Service Unavailable\n").unwrap();
            let (head, body) = second.split_once("\r\n\r\n").unwrap();
            assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
            assert_eq!(body, "Back soon");
        };
        tokio::join!(server, visit);
    }
}

#[tokio::test(start_paused = true)]
async fn maintenance_page_is_kept_for_get_and_head_after_removal() {
    let folder = crate::maintenance::test_folder();
    let page = folder.path().join("pages/shop.html");
    let html = "<p>Back soon</p>".repeat(256);
    std::fs::write(&page, &html).unwrap();
    let text = "[[sites]]\nhost='example.com'\npublic='/nowhere'\nphp={socket='/nowhere/app.sock'}\n[sites.maintenance]\nretry_after_seconds=9\npage='/var/lib/pitu/pages/shop.html'";
    let (gateway, origin) = configured(text);
    std::fs::remove_file(page).unwrap();
    let (mut client, socket) = duplex(16384);
    let (_tx, stopping) = watch::channel(false);
    let server = gateway.http1(socket, &origin, stopping);
    let visit = async {
        client.write_all(b"HEAD / HTTP/1.1\r\nHost: example.com\r\n\r\nGET / HTTP/1.1\r\nHost: example.com\r\nAccept-Encoding: gzip, zstd\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        let (first, rest) = reply.split_once("\r\n\r\n").unwrap();
        let (second, body) = rest.split_once("\r\n\r\n").unwrap();
        for head in [first, second] {
            let head = head.to_ascii_lowercase();
            assert!(head.starts_with("http/1.1 503 "), "{head}");
            for line in [
                "retry-after: 9",
                "cache-control: no-store",
                "content-type: text/html; charset=utf-8",
                &format!("content-length: {}", html.len()),
            ] {
                assert!(
                    head.lines().any(|found| found == line),
                    "{line} missing in {head}"
                );
            }
            assert!(!head.contains("content-encoding:"));
        }
        assert_eq!(body, html);
    };
    tokio::join!(server, visit);
}

#[tokio::test(start_paused = true)]
async fn maintenance_switches_on_an_open_http2_connection() {
    let open = "[[sites]]\nhost='example.com'\nport=8001\n";
    let closed = format!("{open}[sites.maintenance]\n");
    let (gateway, origin) = configured(open);
    let root = crate::maintenance::test_folder();
    let file = root.path().join("pitu.toml");
    let (client, socket) = duplex(16384);
    let (_tx, stopping) = watch::channel(false);
    let server = Arc::clone(&gateway).visitor_http2(socket, &origin, stopping);
    let visit = async {
        let (mut sender, connection) = h2::client::handshake(client).await.unwrap();
        tokio::spawn(connection);
        for (config, code) in [(open, 413), (&closed, 503), (open, 413)] {
            std::fs::write(&file, config).unwrap();
            gateway.view.live().reload(&file).unwrap();
            let request = Request::head("http://example.com/")
                .header("content-length", "999999999")
                .body(())
                .unwrap();
            let (response, _upload) = sender.send_request(request, false).unwrap();
            let answer = response.await.unwrap();
            assert_eq!(answer.status(), code);
            assert!(answer.into_body().data().await.is_none());
        }
    };
    tokio::join!(server, visit);
}
