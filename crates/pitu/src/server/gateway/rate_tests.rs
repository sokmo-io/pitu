//! At the boundary before a file, upload or application can be chosen.

use super::*;
use crate::config::Config;
use crate::live::Live;
use crate::server::gateway::tests::gateway_at;

const ONE: &str = "rate = { requests = 1, per_seconds = 7, burst = 0 }";
const SITE: &str = "[networks]\nfront=['192.0.2.1']\n[[sites]]\nhost='example.com'\nport=8001\nredirect_from=['www.example.com']\ntrusted_proxies={from=['front'],header='x-forwarded-for'}\n";

fn gateway(settings: &str) -> Gateway {
    let mut gateway = gateway_at("", 8001).0;
    let config = Config::parse(&format!("{SITE}{settings}")).unwrap();
    gateway.view = View::new(Arc::new(Live::new(config).unwrap()));
    gateway
}

fn ask(gateway: &Gateway, host: &str, path: &str, ip: &str) -> (u16, Option<u64>) {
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
    let mut parts = Request::builder()
        .uri(path)
        .header("host", host)
        .header("x-forwarded-for", ip)
        .header("content-length", "999999999")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let revision = gateway.view.current();
    let mut place = gateway.place(100);
    let result = gateway.receiver(
        (&revision, &revision),
        &mut parts,
        &origin,
        &mut place,
        &mut None,
        |_| {},
    );
    let ControlFlow::Break(answer) = result else {
        panic!("the body is too large")
    };
    // Somebody who does not read the refusals must not fill the places of the others.
    assert_eq!(place.is_none(), answer.status() == 429);
    let delay = answer
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().parse().unwrap());
    (answer.status().as_u16(), delay)
}

#[tokio::test(start_paused = true)]
async fn rate_order_and_client() {
    let g = gateway(&format!(
        "{ONE}\naccess.deny=['192.0.2.5']\n[[sites.paths]]\nexact='/up'\npublic=true\n[[sites.paths]]\nprefix='/closed'\nblock=true"
    ));
    let _waiting = g
        .view
        .live()
        .challenges()
        .wait("example.com", "test", "proof")
        .unwrap();
    let host = "example.com";
    let ip = "192.0.2.5";
    for (name, path, client, status, delay) in [
        ("www.example.com", "/", ip, 308, None),
        (host, "/.well-known/acme-challenge/test", ip, 200, None),
        (host, "/closed", ip, 404, None),
        (host, "/.env", ip, 404, None),
        (host, "/index.php/composer.json", "2001:db8::1", 404, None),
        (host, "/", ip, 403, None),
        (host, "/up", ip, 413, None),
        (host, "/up", "::ffff:192.0.2.5", 429, Some(7)),
        (host, "/up", "2001:db8::1", 413, None),
        (host, "/up", "2001:db8::ffff", 429, Some(7)),
        (host, "/%2egit", "2001:db8::1", 404, None),
        (host, "/up", "2001:db8:0:1::1", 413, None),
    ] {
        assert_eq!(
            ask(&g, name, path, client),
            (status, delay),
            "{path} {client}"
        );
    }
    tokio::time::advance(Duration::from_secs(7)).await;
    assert_eq!(ask(&g, host, "/up", ip), (413, None));
}

#[tokio::test(start_paused = true)]
async fn rate_matches_all_readings_once_and_refusal_spends_nothing() {
    let g = gateway(&format!(
        "rate={{requests=1,per_seconds=20,burst=1}}\n[[sites.paths]]\nprefix='/login'\n{ONE}\n[[sites.paths]]\nexact='/login/form'\nrate={{requests=1,per_seconds=12,burst=0}}"
    ));
    let request = |path| ask(&g, "example.com", path, "192.0.2.3");
    assert_eq!(request("/index.php/login%2Fform"), (413, None));
    assert_eq!(request("//host/login/form"), (429, Some(12)));
    assert_eq!(request("/%6cogin/"), (429, Some(7)));
    assert_eq!(request("/"), (413, None));
    tokio::time::advance(Duration::from_secs(12)).await;
    assert_eq!(request("/login/form"), (429, Some(8)));
    tokio::time::advance(Duration::from_secs(8)).await;
    assert_eq!(request("/login/form"), (413, None));
}

#[tokio::test(start_paused = true)]
async fn rate_reload_keeps_the_same_rule_and_resets_a_changed_one() {
    let rules = format!("[[sites.paths]]\nprefix='/login'\n{ONE}");
    let g = gateway(&rules);
    let request = || ask(&g, "example.com", "/login", "192.0.2.2");
    assert_eq!(request(), (413, None));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/rate-reload-{}.toml",
        std::process::id()
    ));
    for (seconds, expected) in [(7, (429, Some(7))), (9, (413, None)), (9, (429, Some(9)))] {
        let next = format!(
            "{SITE}[[sites.paths]]\nexact='/other'\nblock=true\n{}",
            rules.replace('7', &seconds.to_string())
        );
        std::fs::write(&path, next).unwrap();
        g.view.live().reload(&path).unwrap();
        assert_eq!(request(), expected);
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test(start_paused = true)]
async fn rate_counts_a_prefix_once_across_readings_and_aliases() {
    let g = gateway(
        "aliases=['shop.example.com']\n[[sites.paths]]\nprefix='/login'\nrate={requests=2, per_seconds=9, burst=0}",
    );
    let ip = "192.0.2.60";
    for (host, path, code) in [
        ("example.com", "//host/login/form", 413),
        ("shop.example.com", "/%6cogin", 413),
        ("example.com", "/login", 429),
        ("example.com", "/logins", 413),
    ] {
        assert_eq!(ask(&g, host, path, ip).0, code);
    }
}

#[tokio::test(start_paused = true)]
async fn rate_refusal_on_the_wire_precedes_continue_on_both_engines() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
    for engine in ["hyper", "pitu-http"] {
        let g = Arc::new(gateway(&format!(
            "{ONE}\n[server]\nvisitor_engine='{engine}'"
        )));
        let address = [192, 0, 2, 1].into();
        let origin = Origin {
            address,
            visitor: g.load.visitors.at(address),
            port: 80,
            ends: Ends {
                client: 1234,
                server: address,
            },
            certificate: None,
            drops: None,
        };
        for status in [413, 429] {
            let (mut client, socket) = duplex(16384);
            let (_sender, stopping) = watch::channel(false);
            let server = Arc::clone(&g).http1(socket, &origin, stopping);
            let visitor = async {
                client.write_all(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 999999999\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n").await.unwrap();
                // Close after the head. Waiting for the server to close would
                // advance the paused clock to the unread body's timeout.
                let mut client = BufReader::new(client);
                let mut reply = String::new();
                while !reply.ends_with("\r\n\r\n") {
                    assert_ne!(client.read_line(&mut reply).await.unwrap(), 0);
                }
                drop(client);
                let reply = reply.to_ascii_lowercase();
                assert!(
                    reply.starts_with(&format!("http/1.1 {status} ")),
                    "{engine} {reply}"
                );
                if status == 429 {
                    assert!(reply.contains("\r\nretry-after: 7\r\n"), "{engine} {reply}");
                    assert!(
                        reply.contains("x-content-type-options: nosniff"),
                        "{engine} {reply}"
                    );
                }
            };
            tokio::join!(server, visitor);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn rate_of_a_whole_site_leaves_unusual_paths_alone() {
    let g = gateway("rate={requests=2,per_seconds=9,burst=0}");
    let ip = "192.0.2.61";
    for (path, code) in [("/a/../b", 413), ("/%zz", 413), ("/", 429)] {
        assert_eq!(ask(&g, "example.com", path, ip).0, code, "{path}");
    }
}

#[tokio::test]
async fn a_second_site_still_counts_clients_apart_over_tcp() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let hour = ONE.replace("seconds = 7", "seconds = 3600");
    let g = Arc::new(gateway(&format!(
        "{hour}\n[[sites]]\nhost='new.example.com'\nport=8002\ntrusted_proxies={{from=['front'],header='x-forwarded-for'}}\n{hour}"
    )));
    // Fill through the same rules without making thousands of connections.
    let revision = g.view.current();
    let host = crate::authority::Authority::parse("example.com").unwrap();
    let (_, _, rules) = revision.with_rules(&host).unwrap();
    let table = &g.load.rates;
    for i in 0..=u16::MAX {
        let ip = std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, i, 0, 0, 0, 1);
        let _ = rules.admit(&revision.config().sites[0], &[], |matched| {
            table.take(matched, ip.into(), || table.now(), |_| {})
        });
    }
    assert_eq!(ask(&g, "new.example.com", "/", "192.0.2.2"), (413, None));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut visitor = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (socket, _) = listener.accept().await.unwrap();
    let address = [192, 0, 2, 1].into();
    let origin = Origin {
        address,
        visitor: g.load.visitors.at(address),
        port: 80,
        ends: Ends {
            client: 1234,
            server: address,
        },
        certificate: None,
        drops: None,
    };
    let (_sender, stopping) = watch::channel(false);
    let request = async {
        visitor.write_all(b"POST / HTTP/1.1\r\nHost: new.example.com\r\nX-Forwarded-For: 192.0.2.3\r\nContent-Length: 999999999\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut status = String::new();
        BufReader::new(visitor)
            .read_line(&mut status)
            .await
            .unwrap();
        assert!(status.starts_with("HTTP/1.1 413 "), "{status}");
    };
    tokio::join!(g.http1(socket, &origin, stopping), request);
}

#[tokio::test(start_paused = true)]
async fn a_full_rate_table_names_the_rule_that_took_the_last_place() {
    use crate::failures::Writer;
    use std::sync::mpsc;

    let mut g = gateway(&format!(
        "id='shop'\n{ONE}\n[[sites.paths]]\nprefix='/login'\n{ONE}"
    ));
    Arc::get_mut(&mut g.load).unwrap().rates = Arc::new(crate::rate::Table::new(2));
    let (send, lines) = mpsc::channel();
    let writer = Writer::start(move |line| send.send(line.to_owned()).unwrap()).unwrap();
    g.log = Log::new(Some(writer.failures()));
    for (path, ip) in [("/login/form", "192.0.2.2"), ("/", "192.0.2.3")] {
        assert_eq!(ask(&g, "example.com", path, ip).0, 413);
    }
    assert_eq!(g.load.rate_table_full(), 1);
    tokio::time::advance(Duration::from_secs(8)).await;
    for ip in ["192.0.2.4", "192.0.2.5"] {
        assert_eq!(ask(&g, "example.com", "/", ip).0, 413);
    }
    assert_eq!(g.load.rate_table_full(), 2);
    drop(writer);
    let lines: Vec<_> = lines.into_iter().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("shop (whole site)"), "{lines:?}");
    let line = &lines[0];
    for part in ["shop", "prefix", "/login", "no room", "2 of 2"] {
        assert!(line.contains(part), "{line}");
    }
    assert!(!line.contains("/login/form"));
}
