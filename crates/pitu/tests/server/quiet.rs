//! Connections that wait after an answer without the memory of the engine, and
//! TLS records that arrive in any shape.

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use rustls::ClientConnection;
use rustls::version::{TLS12, TLS13};

use crate::secure::{Certificates, Client, Tls};
use crate::support::{App, PATIENCE, Proxy, Wire, eventually, get, site};

const SECOND: Duration = Duration::from_secs(1);
/// Longer than a connection waits before it gives its memory back.
const QUIET: Duration = Duration::from_millis(1_300);
/// Longer than it takes to hand over bytes on one machine.
const PAUSE: Duration = Duration::from_millis(60);

/// `example.com` with a certificate, and `plain.example.com` without one, because
/// the first does not answer plain requests.
fn serve(test: &str, port: u16, server: &str) -> (Proxy, Client, Certificates) {
    let certificates = Certificates::new(test);
    let client = certificates.issue("example.com", &["example.com"]);
    let plain = site(port, "").replace("example.com", "plain.example.com");
    let config = format!("[server]\n{server}\n{}{plain}", site(port, ""));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    (proxy, client, certificates)
}

fn get_plain() -> String {
    get("/").replace("example.com", "plain.example.com")
}

/// The records in which a client sends `text`.
fn sealed(wire: &mut Wire<Tls>, text: &[u8]) -> Vec<u8> {
    let session = &mut wire.socket_mut().conn;
    session.writer().write_all(text).unwrap();
    let mut records = Vec::new();
    while session.wants_write() {
        session.write_tls(&mut records).unwrap();
    }
    records
}

/// Send bytes in parts that arrive one after the other.
fn in_parts(mut socket: &TcpStream, bytes: &[u8], cuts: &[usize]) {
    let mut start = 0;
    for &end in cuts.iter().chain([&bytes.len()]) {
        socket.write_all(&bytes[start..end]).unwrap();
        sleep(PAUSE);
        start = end;
    }
}

#[test]
fn a_request_in_parts_wakes_a_quiet_connection() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-parts", app.port, "");
    let post = b"POST /a HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhello";
    let post_plain = String::from_utf8(post.to_vec()).unwrap();
    let post_plain = post_plain.replace("example.com", "plain.example.com");
    let post_plain = post_plain.as_bytes();
    let expected = (200, "hello".to_owned());

    let mut plain = proxy.connect();
    let mut secure: Vec<_> = [&TLS12, &TLS13]
        .map(|version| {
            let client = Client {
                versions: vec![version],
                ..client.clone()
            };
            client.connect(&proxy, "example.com").unwrap()
        })
        .into();
    for _ in 0..2 {
        sleep(QUIET);
        in_parts(plain.stream(), post_plain, &[1, 20, post_plain.len() - 2]);
        assert_eq!(plain.response(), Some(expected.clone()));
        for wire in &mut secure {
            // The first record ends inside the head. The cuts are inside the
            // header of a record, inside its text, and between the two.
            let mut records = sealed(wire, &post[..30]);
            let first = records.len();
            records.extend(sealed(wire, &post[30..]));
            in_parts(
                wire.stream(),
                &records,
                &[1, 4, 9, first, first + 3, records.len() - 1],
            );
            assert_eq!(wire.response(), Some(expected.clone()));
        }
    }
    drop((plain, secure));
    proxy.assert_settles(3);
}

#[test]
fn the_start_of_the_next_request_survives_the_pause() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-ahead", app.port, "");
    let both = "POST /a HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhello\
                GET /b HTTP/1.1\r\nHost: example.com\r\n\r\n";
    let both_plain = both.replace("example.com", "plain.example.com");
    let cut = |text: &str| text.find("/b").unwrap();
    let mut plain = proxy.connect();
    let mut secure = client.connect(&proxy, "example.com").unwrap();
    let (first, second) = both.split_at(cut(both));
    let (first_plain, second_plain) = both_plain.split_at(cut(&both_plain));
    assert_eq!(plain.ask(first_plain), (200, "hello".into()));
    assert_eq!(secure.ask(first), (200, "hello".into()));
    sleep(QUIET);
    assert_eq!(plain.ask(second_plain).0, 200);
    assert_eq!(secure.ask(second).0, 200);
    let mut requests = app.requests();
    requests.sort();
    assert_eq!(requests, ["GET /b", "GET /b", "POST /a", "POST /a"]);
}

#[test]
fn a_client_that_leaves_while_quiet_gives_everything_back() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-leaves", app.port, "");
    let mut plain = proxy.connect();
    assert_eq!(plain.ask(get_plain()).0, 200);
    let mut secure = [(); 3].map(|()| client.connect(&proxy, "example.com").unwrap());
    for wire in &mut secure {
        assert_eq!(wire.ask(get("/")).0, 200);
    }
    sleep(QUIET);
    assert_eq!(proxy.load.connections.count(), 4);
    let [mut polite, sudden, half] = secure;
    // With a goodbye, without one, and in the middle of a record.
    polite.socket_mut().conn.send_close_notify();
    polite.socket_mut().flush().unwrap();
    polite.assert_closed();
    sudden.stream().shutdown(Shutdown::Both).unwrap();
    half.stream().write_all(&[0x17, 3, 3]).unwrap();
    half.stream().shutdown(Shutdown::Write).unwrap();
    drop(plain);
    eventually("all are gone", || proxy.load.connections.count() == 0);
    proxy.assert_settles(4);
}

#[test]
fn the_time_limits_hold_for_a_quiet_connection() {
    let app = App::echo("");
    let limits = "idle_seconds = 3\nheader_seconds = 1";
    let (proxy, client, _certificates) = serve("quiet-limits", app.port, limits);
    let mut plain = proxy.connect();
    let mut secure = client.connect(&proxy, "example.com").unwrap();
    let mut slow = client.connect(&proxy, "example.com").unwrap();
    let start = Instant::now();
    for wire in [&mut secure, &mut slow] {
        assert_eq!(wire.ask(get("/")).0, 200);
    }
    assert_eq!(plain.ask(get_plain()).0, 200);
    sleep(QUIET);
    // Part of a record is not a request, so it buys no time.
    secure.stream().write_all(&[0x17, 3]).unwrap();
    // Part of a head has to be followed by the rest.
    slow.send("GET / HT");
    slow.assert_closed();
    let elapsed = start.elapsed();
    assert!((SECOND * 2..SECOND * 3).contains(&elapsed), "{elapsed:?}");
    plain.assert_closed();
    secure.assert_closed();
    let elapsed = start.elapsed();
    assert!((SECOND * 3..SECOND * 5).contains(&elapsed), "{elapsed:?}");
    proxy.assert_settles(3);
}

#[test]
fn a_quiet_connection_follows_a_reload() {
    let (old, new) = (App::echo(""), App::echo(""));
    let (proxy, client, certificates) = serve("quiet-reload", old.port, "");
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(wire.ask(get("/old")).0, 200);
    sleep(QUIET);
    let file = certificates.path().join("next.toml");
    let next = format!("[server]\nheader_kib = 8\n{}", site(new.port, ""));
    fs::write(&file, next).unwrap();
    proxy.live.reload(&file).unwrap();
    assert_eq!(wire.ask(get("/new")).0, 200);
    assert_eq!(old.requests(), ["GET /old"]);
    assert_eq!(new.requests(), ["GET /new"]);
    // The limit on the size of a head is the new one too.
    let long = "a".repeat(9 << 10);
    let head = format!("GET / HTTP/1.1\r\nHost: example.com\r\nX-Long: {long}\r\n\r\n");
    assert_eq!(wire.ask(head).0, 431);
}

#[test]
fn stopping_says_goodbye_to_quiet_connections() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-stop", app.port, "");
    let mut plain = proxy.connect();
    assert_eq!(plain.ask(get_plain()).0, 200);
    let mut secure = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(secure.ask(get("/")).0, 200);
    sleep(QUIET);
    let start = Instant::now();
    assert_eq!(proxy.stop().join().unwrap(), 0);
    assert!(start.elapsed() < SECOND, "{:?}", start.elapsed());
    plain.assert_closed();
    // Without the goodbye of TLS this is an error.
    assert_eq!(secure.socket_mut().read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_handshake_in_parts_works_with_a_request_right_behind_it() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-handshake", app.port, "");
    for version in [&TLS12, &TLS13] {
        let client = Client {
            versions: vec![version],
            ..client.clone()
        };
        // The first message needs several records, and no record arrives whole.
        let mut config = Arc::unwrap_or_clone(client.config());
        config.max_fragment_size = Some(64);
        let name = "example.com".try_into().unwrap();
        let mut session = ClientConnection::new(Arc::new(config), name).unwrap();
        let mut socket = TcpStream::connect(proxy.https.unwrap()).unwrap();
        socket.set_nodelay(true).unwrap();
        loop {
            let finished = !session.is_handshaking();
            if finished {
                session.writer().write_all(get("/").as_bytes()).unwrap();
            }
            let mut bytes = Vec::new();
            while session.wants_write() {
                session.write_tls(&mut bytes).unwrap();
            }
            for part in bytes.chunks(50) {
                socket.write_all(part).unwrap();
                sleep(Duration::from_millis(2));
            }
            if finished {
                break;
            }
            session.read_tls(&mut socket).unwrap();
            session.process_new_packets().unwrap();
        }
        let mut wire = Wire::new(Tls::new(session, socket));
        assert_eq!(wire.response().unwrap().0, 200);
    }
}

#[test]
fn records_that_are_wrong_end_the_connection() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-wrong", app.port, "");
    for quiet in [false, true] {
        for wrong in [
            // Text that was not encrypted, and records that nobody can open.
            &b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"[..],
            &[&[0x17, 3, 3, 0, 40][..], &[0; 40]].concat(),
            &[0x17, 3, 3, 0xff, 0xff],
            &[0x16, 3, 3, 0, 4, 0, 0, 0, 0],
        ] {
            let mut wire = client.connect(&proxy, "example.com").unwrap();
            if quiet {
                sleep(QUIET);
            }
            wire.stream().write_all(wrong).unwrap();
            // An alert, which rustls reports as an error, or the end.
            let mut answer = [0; 100];
            let answered = wire.socket_mut().read(&mut answer);
            assert!(!matches!(answered, Ok(1..)), "{answered:?}");
        }
    }
    assert_eq!(app.requests(), [""; 0]);
    proxy.assert_settles(0);
}

#[test]
fn new_keys_in_the_middle_of_a_connection_are_used() {
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-keys", app.port, "");
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    for quiet in [false, true, false] {
        if quiet {
            sleep(QUIET);
        }
        // More than one, and Pitu has to answer with new keys of its own.
        for _ in 0..3 {
            wire.socket_mut().conn.refresh_traffic_keys().unwrap();
        }
        assert_eq!(wire.ask(get("/")).0, 200);
        assert_eq!(wire.ask(get("/")).0, 200);
    }
}

/// The connections of a core share their buffers, so this mixes what arrives.
#[test]
fn text_of_one_client_never_reaches_another() {
    const CLIENTS: u8 = 12;
    const PARTS: usize = 5;
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-mix", app.port, "");
    let mut wires: Vec<_> = (0..CLIENTS)
        .map(|_| client.connect(&proxy, "example.com").unwrap())
        .collect();
    for round in 0..4 {
        let mut bodies = Vec::new();
        let mut requests = Vec::new();
        for (number, wire) in (0..CLIENTS).zip(&mut wires) {
            let length = 300 + 1_501 * round * usize::from(number);
            let body = vec![b'a' + number; length];
            let head =
                format!("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n");
            requests.push(sealed(wire, &[head.as_bytes(), &body].concat()));
            bodies.push(body);
        }
        // A part of every request, and then the next part of every request.
        for part in 0..PARTS {
            for (wire, records) in wires.iter().zip(&requests) {
                let cut = |part| records.len() * part / PARTS;
                let bytes = &records[cut(part)..cut(part + 1)];
                wire.stream().write_all(bytes).unwrap();
            }
            sleep(Duration::from_millis(5));
        }
        for (wire, body) in wires.iter_mut().zip(&bodies) {
            let head = wire.head().unwrap();
            assert!(wire.body(&head).unwrap() == *body);
        }
    }
}

#[test]
fn large_bodies_pass_through_tls_unchanged() {
    // 251 is prime, so a lost or repeated block changes what follows.
    let body: Vec<u8> = (0..=250).cycle().take(8 << 20).collect();
    let app = App::echo("");
    let (proxy, client, _certificates) = serve("quiet-large", app.port, "");
    for version in [&TLS12, &TLS13] {
        let client = Client {
            versions: vec![version],
            ..client.clone()
        };
        let mut wire = client.connect(&proxy, "example.com").unwrap();
        let length = body.len();
        wire.send(format!(
            "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n"
        ));
        wire.send(&body);
        // Long enough for every buffer on the way back to fill up.
        sleep(PAUSE * 5);
        let head = wire.head().unwrap();
        assert!(wire.body(&head).unwrap() == body);
        assert_eq!(wire.ask(get("/")).0, 200);
    }
}
