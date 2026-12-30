//! Handshakes: certificates, names, protocols, key exchange and tickets.

use std::fs;
use std::io::Write;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use rustls::{CipherSuite, NamedGroup};
use rustls::version::{TLS12, TLS13};

use crate::frames::{DATA, Http2, PING, fields};
use crate::issue::issue_between;
use crate::secure::{Certificates, Client, connect};
use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, free_port, get, header, is_own_visitor, site, write_config,
};

const NAMES: &[&str] = &["example.com", "www.example.com"];

/// `example.com` with HTTPS, and a client that trusts its certificate.
fn secured(test: &str, port: u16) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", NAMES);
    let proxy = Proxy::secured(&site(port, ""), certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

fn ask(host: &str) -> String {
    format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n")
}

#[test]
fn both_versions_of_tls_serve_http1_and_offer_http2() {
    let app = App::echo("hello");
    let (proxy, client, _certificates) = secured("versions", app.port);
    for version in [&TLS12, &TLS13] {
        for (protocols, chosen) in [
            (&[][..], None),
            (&["http/1.1"][..], Some("http/1.1")),
            (&["h2", "http/1.1"][..], Some("h2")),
            // Pitu's own order counts.
            (&["http/1.1", "h2"][..], Some("h2")),
        ] {
            let client = Client {
                versions: vec![version],
                protocols,
                ..client.clone()
            };
            let mut wire = client.connect(&proxy, "example.com").unwrap();
            assert_eq!(wire.session().protocol_version(), Some(version.version));
            let found = wire.session().alpn_protocol();
            assert_eq!(found, chosen.map(str::as_bytes));
            if chosen != Some("h2") {
                // The connection stays open for another request.
                for _ in 0..2 {
                    assert_eq!(wire.ask(ask("example.com")), (200, "hello".into()));
                }
            }
        }
        let head = app.heads().pop().unwrap();
        assert_eq!(header(&head, "x-forwarded-proto"), Some("https"));
        let port = proxy.https.unwrap().port().to_string();
        assert_eq!(header(&head, "x-forwarded-port"), Some(&*port));
    }
    // A client that only speaks something else hears so in the handshake.
    let client = Client {
        protocols: &["http/0.9"],
        ..client
    };
    assert!(client.connect(&proxy, "example.com").is_err());
}

#[test]
fn a_client_that_sends_everything_first_can_still_read_the_refusal() {
    let app = App::echo("");
    let certificates = Certificates::new("refusal");
    let client = certificates.issue("example.com", NAMES);
    let config = site(app.port, "body_mib = 1");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let body = vec![b'a'; 32 << 20];
    let post = format!(
        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    for version in [&TLS12, &TLS13] {
        let client = Client {
            versions: vec![version],
            ..client.clone()
        };
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        wire.send(&post);
        wire.send(&body);
        assert_eq!(wire.response().unwrap().0, 413);
        wire.assert_closed();
    }
    assert_eq!(app.requests().len(), 0);
}

#[test]
fn a_client_that_ignores_the_refusal_is_cut_off() {
    let app = App::echo("");
    let certificates = Certificates::new("ignores");
    let client = certificates.issue("example.com", NAMES);
    let config = site(app.port, "body_mib = 1");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 99999999999\r\n\r\n";
    assert_eq!(wire.ask(post).0, 413);
    let start = Instant::now();
    let block = vec![b'a'; 1 << 16];
    while wire.try_send(&block).is_ok() {
        assert!(start.elapsed() < PATIENCE, "still reading");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(start.elapsed() > Duration::from_secs(3), "cut off at once");
    proxy.assert_settles(0);
}

#[test]
fn a_client_that_sends_on_hears_why_the_http2_connection_closes() {
    // hyper closes without waiting for the client.
    if !is_own_visitor() {
        return;
    }
    let app = App::echo("");
    let (proxy, client, _certificates) = secured("goaway", app.port);
    let mut http2 = Http2::open(&client, &proxy);
    // A PING has eight bytes.
    http2.send(PING, 0, 0, b"short");
    let part = vec![0; 16_000];
    for _ in 0..1_000 {
        http2.send(DATA, 0, 1, &part);
    }
    http2.read_to_end();
    // FRAME_SIZE_ERROR
    assert_eq!(http2.leaving, Some(6));
}

#[test]
fn a_host_with_capital_letters_needs_one_redirect() {
    let app = App::echo("");
    let certificates = Certificates::new("capitals");
    certificates.issue("example.com", NAMES);
    let config = format!(
        "[[sites]]\nhost = 'Example.com'\nredirect_from = ['www.example.com']\nport = {}\n",
        app.port
    );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut client = proxy.connect();
    client.send(ask("www.example.com"));
    let head = client.head().unwrap();
    let port = proxy.https.unwrap().port();
    let expected = format!("https://example.com:{port}/");
    assert_eq!(header(&head, "location"), Some(expected.as_str()));
}

#[test]
fn a_name_without_a_certificate_gets_none() {
    let app = App::echo("");
    let certificates = Certificates::new("names");
    let first = certificates.issue("example.com", NAMES);
    let config = site(app.port, "")
        + &format!(
            "[[sites]]\nhost = 'shop.example.com'\nport = {}\n",
            app.port
        );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    for name in ["shop.example.com", "example.net", "127.0.0.1"] {
        let error = first.connect(&proxy, name).err().expect(name);
        assert!(error.contains("AccessDenied"), "{name}: {error}");
    }
    // The site without a certificate still has HTTP, and the other has both.
    let request = ask("shop.example.com");
    assert_eq!(proxy.connect().ask(&request).0, 200);
    let mut wire = first.connect(&proxy, "example.com").unwrap();
    assert_eq!(wire.ask(ask("example.com")).0, 200);
}

#[test]
fn a_request_for_another_name_than_the_certificate_is_misdirected() {
    let app = App::echo("");
    let certificates = Certificates::new("misdirected");
    // One certificate for both sites, as an operator may have it.
    let all = ["example.com", "www.example.com", "shop.example.com"];
    let client = certificates.issue("example.com", &all);
    for ending in ["crt", "key"] {
        let file = |site| certificates.path().join(format!("{site}.{ending}"));
        fs::copy(file("example.com"), file("shop.example.com")).unwrap();
    }
    let config = format!(
        "[[sites]]\nhost = 'example.com'\naliases = ['blog.example.com']\n\
         redirect_from = ['www.example.com']\nport = {0}\n\
         [[sites]]\nhost = 'shop.example.com'\nport = {0}\n",
        app.port
    );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    for (name, host, status) in [
        ("example.com", "example.com", 200),
        ("example.com", "EXAMPLE.com.:443", 200),
        // The same site, so one connection is enough.
        ("example.com", "www.example.com", 308),
        ("www.example.com", "example.com", 200),
        ("shop.example.com", "shop.example.com", 200),
        // Another site, also with a certificate that covers both.
        ("example.com", "shop.example.com", 421),
        ("shop.example.com", "example.com", 421),
        // A name of the same site that the certificate does not cover.
        ("example.com", "blog.example.com", 421),
        ("example.com", "example.net", 421),
    ] {
        let mut wire = client.connect(&proxy, name).unwrap();
        assert_eq!(wire.ask(ask(host)).0, status, "{name} asks for {host}");
        if status == 421 {
            wire.assert_closed();
        }
    }
    // Without TLS there is no such name to compare with.
    assert_eq!(proxy.connect().ask(ask("blog.example.com")).0, 200);
    let secured = "GET https://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n";
    assert_eq!(proxy.connect().ask(secured).0, 421);
}

#[test]
fn the_key_exchange_follows_our_own_order_without_p_384() {
    use NamedGroup::{X25519, X25519MLKEM768, secp256r1, secp384r1};
    let app = App::echo("");
    let (proxy, client, _certificates) = secured("groups", app.port);
    for (groups, chosen) in [
        (vec![X25519, secp256r1], Some(X25519)),
        // rustls alone would take P-384, or the first that the client lists.
        (vec![secp384r1, secp256r1, X25519], Some(X25519)),
        (vec![X25519MLKEM768, X25519, secp256r1], Some(X25519)),
        (vec![secp256r1, X25519MLKEM768], Some(X25519MLKEM768)),
        (vec![X25519MLKEM768], Some(X25519MLKEM768)),
        (vec![secp384r1, secp256r1], Some(secp256r1)),
        (vec![secp384r1], None),
    ] {
        let client = Client {
            groups: Some(groups.clone()),
            ..client.clone()
        };
        let wire = client.connect(&proxy, "example.com").ok();
        let found = wire.map(|wire| wire.group());
        assert_eq!(found, chosen, "{groups:?}");
    }
    // TLS 1.2 has no group that is safe against quantum computers.
    let old = Client {
        groups: Some(vec![X25519MLKEM768, secp256r1]),
        versions: vec![&TLS12],
        ..client
    };
    let wire = old.connect(&proxy, "example.com").unwrap();
    assert_eq!(wire.group(), secp256r1);
}

/// RFC 9113, section 9.2.2. Every deployment has this suite with P-256, so that a client
/// and a server always have one in common.
#[test]
fn http2_works_with_the_cipher_suite_that_everybody_has() {
    let app = App::echo("");
    let certificates = Certificates::new("suite");
    let client = certificates.issue_rsa("example.com", NAMES);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let suite = CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256;
    let client = Client {
        versions: vec![&TLS12],
        groups: Some(vec![NamedGroup::secp256r1]),
        suite: Some(suite),
        ..client
    };
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let session = http2.wire.session();
    let chosen = session.negotiated_cipher_suite().unwrap().suite();
    assert_eq!((chosen, http2.wire.group()), (suite, NamedGroup::secp256r1));
}

/// RFC 9113, section 3.3. The preface alone does not start HTTP/2.
#[test]
fn http2_needs_an_agreement_in_the_handshake() {
    let app = App::echo("");
    let (proxy, client, _certificates) = secured("agreement", app.port);
    for protocols in [&[][..], &["http/1.1"]] {
        let client = Client {
            protocols,
            ..client.clone()
        };
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        wire.send("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        wire.assert_closed();
    }
    assert_eq!(app.requests(), [""; 0]);
}

#[test]
fn a_ticket_is_good_on_every_core_and_after_a_reload() {
    let app = App::echo("");
    for (test, version) in [("tickets-12", &TLS12), ("tickets-13", &TLS13)] {
        let (proxy, client, certificates) = secured(test, app.port);
        let client = Client {
            versions: vec![version],
            ..client
        };
        // Its connections share one memory for tickets.
        let config = client.config();
        let address = proxy.https.unwrap();
        let open = || {
            let mut wire = connect(&config, address, "example.com").unwrap();
            // Tickets arrive with the first answer.
            assert_eq!(wire.ask(ask("example.com")).0, 200);
            wire
        };
        let first = open();
        assert!(!first.is_resumed());
        // Each connection stays open, so the next one goes to the other core.
        let second = open();
        assert!(second.is_resumed());
        let cores: Vec<_> = proxy.load.cores.iter().map(|core| core.count()).collect();
        assert_eq!(cores, [1, 1]);

        let file = certificates.path().join("next.toml");
        let ports = site(app.port, "");
        write_config(&file, &ports);
        proxy.live.reload(&file).unwrap();
        assert!(open().is_resumed());

        // A ticket does not open another name.
        let other = connect(&config, address, "www.example.com").unwrap();
        assert!(!other.is_resumed());
    }
}

#[test]
fn a_new_certificate_is_for_new_connections_only() {
    let app = App::echo("");
    let (proxy, old, certificates) = secured("renewal", app.port);
    let mut open = old.connect(&proxy, "example.com").unwrap();
    assert_eq!(open.ask(ask("example.com")).0, 200);

    let new = certificates.issue("example.com", NAMES);
    // Nothing changes before the reload.
    assert!(new.connect(&proxy, "example.com").is_err());
    let file = certificates.path().join("next.toml");
    write_config(&file, &site(app.port, ""));
    let problems = proxy.live.reload(&file).unwrap().problems;
    assert_eq!(problems.len(), 0, "{problems:?}");

    assert!(old.connect(&proxy, "example.com").is_err());
    let mut fresh = new.connect(&proxy, "example.com").unwrap();
    for wire in [&mut open, &mut fresh] {
        assert_eq!(wire.ask(ask("example.com")).0, 200);
    }

    // A mistake with the next one keeps the last one.
    certificates.write("example.com", "nonsense", "nonsense");
    let problems = proxy.live.reload(&file).unwrap().problems;
    let message = problems[0].to_string();
    assert!(message.contains("keeps its last certificate"), "{message}");
    assert!(new.connect(&proxy, "example.com").is_ok());
    assert_eq!(open.ask(ask("example.com")).0, 200);

    // So does one that browsers refuse because of its dates.
    let dates = ["20200101000000Z", "20210101000000Z"];
    let (certificate, key) = issue_between(NAMES, dates);
    certificates.write("example.com", &certificate, &key);
    let problems = proxy.live.reload(&file).unwrap().problems;
    assert!(new.connect(&proxy, "example.com").is_ok(), "{problems:?}");
    let message = problems[0].to_string();
    assert!(message.contains("keeps its last certificate"), "{message}");
    assert!(message.contains("has expired"), "{message}");

    // Also when the site moves to other names.
    let moved = format!(
        "[[sites]]\nid = 'example.com'\nhost = 'www.example.com'\nport = {}\n",
        app.port
    );
    write_config(&file, &moved);
    proxy.live.reload(&file).unwrap();
    let mut wire = new.connect(&proxy, "www.example.com").unwrap();
    assert_eq!(wire.ask(ask("www.example.com")).0, 200);
    assert!(new.connect(&proxy, "example.com").is_err());
    // The old connection cannot reach a name that nobody has any more.
    assert_eq!(open.ask(ask("example.com")).0, 421);
}

#[test]
fn a_name_that_moves_to_another_site_needs_a_new_connection() {
    let (first, second) = (App::echo("first"), App::echo("second"));
    let certificates = Certificates::new("moved");
    let moving = ["blog.example.com", "www.example.com"];
    let all = ["example.com", moving[0], moving[1]];
    let client = certificates.issue("example.com", &all);
    let other = certificates.issue("shop.example.com", &["shop.example.com", moving[0], moving[1]]);
    // Which site has the two names, one that it serves and one that it redirects.
    let config = |names_of_first: bool| {
        let names = "aliases = ['blog.example.com']\nredirect_from = ['www.example.com']\n";
        let (one, two) = if names_of_first { (names, "") } else { ("", names) };
        format!(
            "[[sites]]\nhost = 'example.com'\nport = {}\n{one}\
             [[sites]]\nhost = 'shop.example.com'\nport = {}\n{two}",
            first.port, second.port
        )
    };
    let proxy = Proxy::secured(&config(true), certificates.path(), PATIENCE);
    let path = certificates.path().join("next.toml");
    let reload = |names_of_first| {
        write_config(&path, &config(names_of_first));
        let problems = proxy.live.reload(&path).unwrap().problems;
        assert!(problems.is_empty(), "{problems:?}");
    };

    // Over HTTP/1.1 a refusal closes the connection, so each host has one of its own.
    let hosts = [("example.com", 200), (moving[0], 200), (moving[1], 308)];
    let mut wires = hosts.map(|_| client.connect(&proxy, "example.com").unwrap());
    // Without a memory for fields, so that the client here can read every status.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(1, 0)]);
    let ask_http2 = |http2: &mut Http2, host| {
        let mut fields = fields("GET", "/");
        fields[2].1 = host;
        let stream = http2.get(&fields);
        let answer = http2.answer(stream);
        (answer.status.unwrap(), String::from_utf8(answer.body).unwrap())
    };
    // A reload that changes nothing disturbs nobody.
    for _ in 0..2 {
        for ((host, status), wire) in hosts.into_iter().zip(&mut wires) {
            let body = if status == 200 { "first" } else { "" };
            for (found, text) in [wire.ask(ask(host)), ask_http2(&mut http2, host)] {
                assert_eq!(found, status, "{host}");
                assert!(text.starts_with(body), "{host}: {text}");
            }
        }
        reload(true);
    }

    reload(false);
    for ((host, _), wire) in hosts.into_iter().zip(&mut wires) {
        let expected = if host == "example.com" { 200 } else { 421 };
        assert_eq!(wire.ask(ask(host)).0, expected, "{host}");
        assert_eq!(ask_http2(&mut http2, host).0, expected, "{host} over HTTP/2");
        if expected == 421 {
            wire.assert_closed();
        }
    }
    // A new connection has the certificate of the new site, and works.
    for (host, status, body) in [(moving[0], 200, "second"), (moving[1], 308, "")] {
        assert!(client.connect(&proxy, host).is_err(), "{host}");
        let (found, text) = other.connect(&proxy, host).unwrap().ask(ask(host));
        assert_eq!(found, status, "{host}");
        assert!(text.starts_with(body), "{host}: {text}");
    }

    // The names come back, and the connection that stayed serves them again.
    reload(true);
    assert_eq!(ask_http2(&mut http2, moving[0]), (200, "first".into()));
    assert_eq!(ask_http2(&mut http2, moving[1]).0, 308);
    assert_eq!(http2.leaving, None);
    // No application failed.
    assert_eq!(proxy.log(), [""; 0]);
}

#[test]
fn a_silent_or_slow_handshake_ends_in_time() {
    let certificates = Certificates::new("slow-handshake");
    certificates.issue("example.com", NAMES);
    let config = format!(
        "[server]\nheader_seconds = 1\nidle_seconds = 3\n{}",
        site(free_port(), "")
    );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let open = || TcpStream::connect(proxy.https.unwrap()).unwrap();
    for (first, limit) in [(&b""[..], 3), (&b"\x16\x03\x01\x02"[..], 1)] {
        let start = Instant::now();
        let mut stream = open();
        stream.write_all(first).unwrap();
        Wire::from(stream).assert_closed();
        let elapsed = start.elapsed();
        let expected = Duration::from_secs(limit);
        assert!(
            elapsed + Duration::from_millis(50) >= expected,
            "{elapsed:?}"
        );
        assert!(elapsed < expected + Duration::from_secs(2), "{elapsed:?}");
    }
    // More bytes buy no time.
    let start = Instant::now();
    let mut stream = open();
    let hello = [
        &b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03"[..],
        &[0; 500],
    ]
    .concat();
    for byte in hello.chunks(1) {
        if stream.write_all(byte).is_err() || start.elapsed() > Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(start.elapsed() < Duration::from_secs(4));
    proxy.assert_settles(0);
}

#[test]
fn a_new_limit_for_the_handshake_counts_from_its_first_byte() {
    let certificates = Certificates::new("new-handshake");
    let client = certificates.issue("example.com", NAMES);
    let next = certificates.path().join("next.toml");
    for (old, new) in [(1, 5), (5, 1)] {
        let config = |seconds| {
            let site = site(free_port(), "");
            format!("[server]\nheader_seconds = {seconds}\n{site}")
        };
        let folder = certificates.path();
        let proxy = Proxy::secured_on_cores(1, &config(old), folder, PATIENCE);
        let mut stream = TcpStream::connect(proxy.https.unwrap()).unwrap();
        // A single core takes connections in turn. When it has answered a later one, it
        // waits for the first byte of this one.
        let mut later = client.connect(&proxy, "example.com").unwrap();
        assert_eq!(later.ask(ask("example.com")).0, 502);
        write_config(&next, &config(new));
        proxy.live.reload(&next).unwrap();
        let start = Instant::now();
        stream.write_all(b"\x16\x03\x01\x02").unwrap();
        Wire::from(stream).assert_closed();
        let elapsed = start.elapsed().as_secs_f64();
        assert!((elapsed - f64::from(new)).abs() < 1.5, "{old} {new} {elapsed}");
    }
}

#[test]
fn a_new_certificate_with_fewer_names_leaves_the_others_their_old_one() {
    let app = App::echo("");
    let (proxy, old, certificates) = secured("fewer-names", app.port);
    let new = certificates.issue("example.com", &["example.com"]);
    let next = certificates.path().join("next.toml");
    write_config(&next, &site(app.port, ""));
    let reloaded = proxy.live.reload(&next).unwrap();
    assert_eq!(reloaded.problems.len(), 1, "{:?}", reloaded.problems);
    assert!(new.connect(&proxy, "www.example.com").is_err());
    assert!(old.connect(&proxy, "example.com").is_err());
    // Each connection serves what its own certificate covers.
    let mut www = old.connect(&proxy, "www.example.com").unwrap();
    assert_eq!(www.ask(ask("www.example.com")).0, 308);
    assert_eq!(www.ask(ask("example.com")).0, 200);
    let mut main = new.connect(&proxy, "example.com").unwrap();
    assert_eq!(main.ask(ask("example.com")).0, 200);
    assert_eq!(main.ask(ask("www.example.com")).0, 421);
    // Plain HTTP still leads both to HTTPS.
    for name in ["example.com", "www.example.com"] {
        assert_eq!(proxy.connect().ask(ask(name)).0, 308, "{name}");
    }
}

#[test]
fn plain_http_on_the_tls_port_is_refused_and_costs_nothing() {
    let app = App::echo("");
    let (proxy, client, _certificates) = secured("plain", app.port);
    let mut wire = Wire::from(TcpStream::connect(proxy.https.unwrap()).unwrap());
    wire.send(get("/"));
    // An alert in the words of TLS, and nothing else.
    let mut answer = Vec::new();
    while let Ok(byte) = wire.exactly(1) {
        answer.extend(byte);
    }
    assert!(answer.is_empty() || answer[0] == 0x15, "{answer:?}");
    assert_eq!(app.requests(), [""; 0]);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(wire.ask(ask("example.com")).0, 200);
}

#[test]
fn the_cap_on_connections_counts_both_kinds() {
    let certificates = Certificates::new("cap");
    let client = certificates.issue("example.com", NAMES);
    let app = App::echo("");
    let config = format!("[server]\nmax_connections = 2\n{}", site(app.port, ""));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let plain = proxy.connect();
    let mut secure = client.connect(&proxy, "example.com").unwrap();
    eventually("both are counted", || proxy.load.connections.count() == 2);
    assert!(client.connect(&proxy, "example.com").is_err());
    assert_eq!(proxy.connect().response().unwrap().0, 503);
    // The first of them got no 503, so the line does not say so.
    let full = "No room for another connection or request: max_connections is 2";
    proxy.assert_log(&[full; 2]);
    assert_eq!(secure.ask(ask("example.com")).0, 200);
    drop(plain);
    eventually("one is given back", || proxy.load.connections.count() == 1);
    assert!(client.connect(&proxy, "example.com").is_ok());
}

#[test]
fn stopping_finishes_a_secured_request_and_closes_unused_connections() {
    let app = App::start(|wire, _| {
        std::thread::sleep(Duration::from_millis(500));
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
        true
    });
    let (proxy, client, _certificates) = secured("stop", app.port);
    let mut busy = client.connect(&proxy, "example.com").unwrap();
    let mut unused = client.connect(&proxy, "example.com").unwrap();
    let mut silent = Wire::from(TcpStream::connect(proxy.https.unwrap()).unwrap());
    eventually("all are counted", || proxy.load.connections.count() == 3);
    busy.send(ask("example.com"));
    app.wait_for_request();
    let start = Instant::now();
    let stopped = proxy.stop();
    unused.assert_closed();
    silent.assert_closed();
    assert_eq!(busy.response(), Some((200, "done".into())));
    busy.assert_closed();
    assert_eq!(stopped.join().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_secs(5));
}
