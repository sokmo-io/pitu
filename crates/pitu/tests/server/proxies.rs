//! Visitors behind a proxy, and how much one of them can have open.
//!
//! A test cannot choose the address that it comes from on every system. So the server
//! listens on two, and the site trusts whoever comes over IPv4.

use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::frames::{CANCEL, Http2, RESET, fields, frame};
use crate::secure::{Certificates, Client};
use crate::support::{
    App, CORES, PATIENCE, Proxy, Wire, eventually, file, free_port, header, status, write_config,
};

fn config(server: &str, port: u16, header: &str) -> String {
    format!(
        "[server]\n{server}\n[networks]\nfront = ['127.0.0.1']\n[[sites]]\nhost = 'example.com'\n\
         redirect_from = ['www.example.com']\nport = {port}\n\
         trusted_proxies = {{ from = ['front'], header = '{header}' }}\n\
         [[sites]]\nid = 'open'\nhost = 'open.example.com'\nport = {port}\n"
    )
}

/// The first address is the one of the proxy, and the second one of a stranger.
fn serve(server: &str, port: u16, header: &str) -> (Proxy, Wire) {
    let near = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let far = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let address = far.local_addr().unwrap();
    let config = config(server, port, header);
    let proxy = Proxy::listening(vec![near, far], CORES, &config, PATIENCE);
    (proxy, Wire::open(address))
}

#[test]
fn php_gets_each_visitor_on_one_proxy_connection() {
    use crate::fpm::Fpm;
    use crate::php::{Place, behind};

    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let proxy = Proxy::serve(&behind("127.0.0.1", &place, &fpm.socket, ""), PATIENCE);
    let mut wire = proxy.connect();
    for visitor in ["2001:db8::1", "198.51.100.2"] {
        let request =
            format!("GET / HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: {visitor}\r\n\r\n");
        assert_eq!(wire.ask(request), (200, "page".into()));
        let seen = fpm.seen();
        let names = seen.last().unwrap();
        assert_eq!(names["SERVER_ADDR"], "127.0.0.1");
        assert_eq!(names["REMOTE_ADDR"], visitor);
        assert!(!names.contains_key("REMOTE_PORT"));
    }
}

/// An application that answers with the head it got.
fn mirror() -> App {
    App::start(|wire, head| {
        let length = head.len();
        wire.send(format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{head}"));
        true
    })
}

/// An application that answers `/held` only when the test says so.
fn holding() -> (App, Sender<()>, Receiver<()>) {
    let (release, released) = channel::<()>();
    let (arrived, arrivals) = channel();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /held") {
            arrived.send(()).unwrap();
            let _ = released.lock().unwrap().recv_timeout(PATIENCE);
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    (app, release, arrivals)
}

/// What the application is told about the visitor.
const TOLD: [&str; 5] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-proto",
];

fn told(head: &str) -> Vec<String> {
    let lines = head.lines().map(str::to_ascii_lowercase);
    let mut told: Vec<_> = lines
        .filter(|line| {
            let name = line.split(':').next().unwrap();
            TOLD.contains(&name) || ["cf-", "x-real", "client-ip"].iter().any(|b| name.contains(b))
        })
        .collect();
    told.sort();
    told
}

#[test]
fn an_application_hears_from_the_proxy_who_the_visitor_is() {
    let app = mirror();
    let forged = "Forwarded: for=1.1.1.1\r\nX-Real-Ip: 1.1.1.1\r\nTrue-Client-Ip: 1.1.1.1\r\n\
                  Connection: x-forwarded-for, cf-connecting-ip\r\nX-Forwarded-Host: evil\r\n\
                  X-Forwarded-Port: 1\r\nX-Forwarded-For: 1.1.1.1, 192.0.2.9\r\n\
                  CF-Connecting-IP: 2001:db8::9\r\nX-Forwarded-Proto: https\r\n";
    for (name, plain, long) in [
        ("x-forwarded-for", "192.0.2.9", "192.0.2.9"),
        ("cf-connecting-ip", "2001:db8::9", "[2001:db8::9]"),
    ] {
        let (proxy, mut stranger) = serve("", app.port, name);
        let ask = |host: &str| format!("GET / HTTP/1.1\r\nHost: {host}\r\n{forged}\r\n");
        let expect = |address: &str, long: &str, host: &str, port: u16, scheme: &str| {
            [
                format!("forwarded: for=\"{long}\";host=\"{host}\";proto={scheme}"),
                format!("x-forwarded-for: {address}"),
                format!("x-forwarded-host: {host}"),
                format!("x-forwarded-port: {port}"),
                format!("x-forwarded-proto: {scheme}"),
            ]
        };
        let mut front = proxy.connect();
        let (status, head) = front.ask(ask("example.com"));
        assert_eq!(status, 200);
        assert_eq!(told(&head), expect(plain, long, "example.com", 443, "https"));
        let host = "example.com:8443";
        let head = front.ask(ask(host)).1;
        assert_eq!(told(&head), expect(plain, long, host, 8443, "https"));
        // The other site on the same connection trusts nobody.
        let own = proxy.address.port();
        let head = front.ask(ask("open.example.com")).1;
        let local = "127.0.0.1";
        assert_eq!(told(&head), expect(local, local, "open.example.com", own, "http"));

        // A stranger who sends the same is only a stranger.
        let port = stranger.stream().peer_addr().unwrap().port();
        let head = stranger.ask(ask("example.com")).1;
        assert_eq!(told(&head), expect("::1", "[::1]", "example.com", port, "http"));
    }
}

#[test]
fn a_redirect_follows_the_scheme_that_the_visitor_used() {
    let app = mirror();
    let certificates = Certificates::new("proxies-redirect");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let config = config("", app.port, "x-forwarded-for");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let ask = |host: &str, proto: &str| {
        format!("GET /a?b HTTP/1.1\r\nHost: {host}\r\nX-Forwarded-For: 192.0.2.9\r\n{proto}\r\n")
    };
    let (https, http) = ("X-Forwarded-Proto: https\r\n", "X-Forwarded-Proto: http\r\n");
    for (secure, host, proto, expected) in [
        // This would go around for ever otherwise.
        (false, "example.com", https, None),
        (true, "example.com", https, None),
        (true, "example.com", "", None),
        // Pitu's own port says nothing to a visitor of the proxy.
        (false, "example.com", http, Some("https://example.com/a?b".into())),
        (true, "example.com", http, Some("https://example.com/a?b".into())),
        (false, "www.example.com", http, Some("https://example.com/a?b".into())),
        (false, "www.example.com", https, Some("https://example.com/a?b".into())),
        (false, "example.com", "", Some("https://example.com/a?b".into())),
    ] {
        let request = ask(host, proto);
        let head = if secure {
            let mut wire = client.connect(&proxy, "example.com").unwrap();
            wire.send(request);
            wire.head().unwrap()
        } else {
            let mut wire = proxy.connect();
            wire.send(request);
            wire.head().unwrap()
        };
        let location: Option<String> = header(&head, "location").map(Into::into);
        assert_eq!(location, expected, "{secure} {host} {proto}");
        assert_eq!(status(&head), if expected.is_some() { 308 } else { 200 });
    }
    // Without a proxy, Pitu's own port is the right one.
    let mut open = proxy.connect();
    open.send("GET / HTTP/1.1\r\nHost: open.example.com\r\nX-Forwarded-Proto: https\r\n\r\n");
    assert_eq!(status(&open.head().unwrap()), 200, "it has no certificate");
}

#[test]
fn one_address_has_a_part_of_the_connections_and_a_proxy_has_no_limit() {
    let app = mirror();
    let (proxy, mut stranger) = serve("max_connections_per_ip = 2", app.port, "x-forwarded-for");
    let far = stranger.stream().peer_addr().unwrap();
    let ask = "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";
    assert_eq!(stranger.ask(ask).0, 200);
    let silent = Wire::open(far);
    eventually("both are here", || proxy.load.connections.count() == 2);
    for _ in 0..3 {
        let head = Wire::open(far).head().unwrap();
        assert_eq!(status(&head), 503);
        assert_eq!(stranger.ask(ask).0, 200);
    }
    // More of the proxy than anybody else may have.
    let mut front: Vec<_> = (0..5).map(|_| proxy.connect()).collect();
    for wire in &mut front {
        assert_eq!(wire.ask(ask).0, 200);
    }
    // One leaves, and the next one has its place.
    drop(silent);
    eventually("a place is free", || proxy.load.connections.count() == 6);
    assert_eq!(Wire::open(far).ask(ask).0, 200);
    drop((front, stranger));
    proxy.assert_settles(8);
    assert_eq!(proxy.load.visitors.count(), 0);
    let log = proxy.log_after_the_end();
    let full = "No room for another connection from one address: max_connections_per_ip is 2. If \
                this is a proxy, name it in trusted_proxies";
    assert_eq!(log.iter().filter(|line| *line == full).count(), 3, "{log:?}");
}

#[test]
fn one_visitor_behind_a_proxy_has_a_part_of_the_requests() {
    let (app, release, arrivals) = holding();
    let (proxy, _) = serve("max_requests_per_ip = 2", app.port, "x-forwarded-for");
    let ask = |path: &str, address: &str| {
        format!("GET {path} HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: {address}\r\n\r\n")
    };
    let mut held: Vec<_> = (1..=2)
        .map(|number| {
            let mut wire = proxy.connect();
            wire.send(ask("/held", &format!("2001:db8::{number}")));
            arrivals.recv_timeout(PATIENCE).unwrap();
            wire
        })
        .collect();
    // The third request of one network, also with another address in it.
    let mut wire = proxy.connect();
    wire.send(ask("/", "1.1.1.1, 2001:db8::3"));
    let refused = wire.head().unwrap();
    assert_eq!((status(&refused), header(&refused, "retry-after")), (429, Some("1")));
    // Everybody else behind the proxy goes on.
    for other in ["2001:db8:0:1::1", "192.0.2.9", "192.0.2.10"] {
        assert_eq!(proxy.connect().ask(ask("/", other)).0, 200, "{other}");
    }
    release.send(()).unwrap();
    release.send(()).unwrap();
    for wire in &mut held {
        assert_eq!(wire.response().unwrap().0, 200);
    }
    // The place is free a moment after the visitor has the answer.
    eventually("every place is free", || proxy.load.requests.count() == 0);
    assert_eq!(proxy.connect().ask(ask("/", "2001:db8::3")).0, 200);
    drop((held, wire));
    proxy.assert_settles(8);
    assert_eq!(proxy.load.visitors.count(), 0);
    proxy.assert_log(&[
        "No room for another request of one visitor: max_requests_per_ip is 2 (429)",
    ]);
}

#[test]
fn one_visitor_without_a_proxy_has_a_part_of_the_requests_too() {
    let (app, release, arrivals) = holding();
    let certificates = Certificates::new("proxies-requests");
    let client = Client {
        protocols: &["h2"],
        ..certificates.issue("open", &["open.example.com"])
    };
    let config = config("max_requests_per_ip = 3", app.port, "x-forwarded-for");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let name = "open.example.com";
    let get = |path| {
        let mut fields = fields("GET", path);
        for field in &mut fields {
            if field.0 == ":authority" {
                field.1 = name;
            }
        }
        fields
    };
    let mut first = Http2::on(client.connect(&proxy, name).unwrap(), &[]);
    let held: Vec<_> = (0..3).map(|_| first.get(&get("/held"))).collect();
    for _ in &held {
        arrivals.recv_timeout(PATIENCE).unwrap();
    }
    let above = first.get(&get("/"));
    assert_eq!(first.answer(above).status, Some(429));
    // A second connection does not help.
    let mut second = Http2::on(client.connect(&proxy, name).unwrap(), &[]);
    let above = second.get(&get("/"));
    assert_eq!(second.answer(above).status, Some(429));
    // Nor does one that lets no byte of the answer leave. Nobody else has to wait for that.
    let mut third = Http2::on(client.connect(&proxy, name).unwrap(), &[(4, 0)]);
    let above = third.get(&get("/"));
    assert_eq!(third.first_status(above), Some(429));
    assert_eq!(proxy.load.requests.count(), held.len());
    for _ in &held {
        release.send(()).unwrap();
    }
    for stream in held {
        assert_eq!(first.answer(stream).status, Some(200));
    }
    // The place is free a moment after the visitor has the answer.
    eventually("every place is free", || proxy.load.requests.count() == 0);
    let next = second.get(&get("/"));
    assert_eq!(second.answer(next).status, Some(200));
}

#[test]
fn a_proxy_that_names_nobody_is_one_visitor_and_the_log_says_so() {
    let (app, release, arrivals) = holding();
    let (proxy, _) = serve("max_requests_per_ip = 1", app.port, "cf-connecting-ip");
    let ask = |path: &str, more: &str| {
        format!("GET {path} HTTP/1.1\r\nHost: example.com\r\n{more}\r\n")
    };
    let mut held = proxy.connect();
    held.send(ask("/held", "X-Forwarded-For: 192.0.2.1\r\n"));
    arrivals.recv_timeout(PATIENCE).unwrap();
    for more in ["", "X-Forwarded-For: 192.0.2.2\r\n", "CF-Connecting-IP: a\r\n"] {
        assert_eq!(proxy.connect().ask(ask("/", more)).0, 429, "{more}");
    }
    let named = ask("/", "CF-Connecting-IP: 192.0.2.3\r\n");
    assert_eq!(proxy.connect().ask(named).0, 200);
    release.send(()).unwrap();
    assert_eq!(held.response().unwrap().0, 200);
    let log = proxy.log_after_the_end();
    let line = "Site example.com: a trusted proxy did not say who the visitor is, so the request \
                counts for the proxy. Compare the header in trusted_proxies with what the proxy \
                sends";
    assert_eq!(log.iter().filter(|text| text.starts_with(line)).count(), 1, "{log:?}");
}

#[test]
fn a_redirect_says_too_what_the_proxy_could_do_better() {
    let (proxy, _) = serve("", free_port(), "cf-connecting-ip");
    let ask = "GET / HTTP/1.1\r\nHost: www.example.com\r\n\r\n";
    let mut wire = proxy.connect();
    wire.send(ask);
    assert_eq!(status(&wire.head().unwrap()), 308);
    let log = proxy.log_after_the_end();
    let line = "Site example.com: a trusted proxy did not say who the visitor is";
    assert!(log.len() == 1 && log[0].starts_with(line), "{log:?}");
}

#[test]
fn a_reload_changes_whom_a_site_believes() {
    let app = mirror();
    let (proxy, _) = serve("", app.port, "x-forwarded-for");
    let mut wire = proxy.connect();
    let ask = "GET / HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: 192.0.2.1\r\n\
               CF-Connecting-IP: 192.0.2.2\r\n\r\n";
    let path = file("proxies.toml");
    let with_list = |list: &str| {
        let text = config("", app.port, "x-forwarded-for");
        text.replace("['127.0.0.1']", list)
    };
    for (text, expected) in [
        (with_list("['127.0.0.1']"), "192.0.2.1"),
        (with_list("['10.0.0.0/8']"), "127.0.0.1"),
        (config("", app.port, "cf-connecting-ip"), "192.0.2.2"),
        (with_list("['127.0.0.0/8', '10.0.0.0/8']"), "192.0.2.1"),
    ] {
        write_config(&path, &text);
        proxy.live.reload(&path).unwrap();
        let head = wire.ask(ask).1;
        assert_eq!(header(&head, "x-forwarded-for"), Some(expected));
    }
    // An empty list is refused, and the last one stays.
    write_config(&path, &with_list("[]"));
    assert!(proxy.live.reload(&path).is_err());
    assert_eq!(header(&wire.ask(ask).1, "x-forwarded-for"), Some("192.0.2.1"));
}

/// Each new address is one more entry, and none stays.
#[test]
fn many_visitors_leave_nothing_behind() {
    let app = mirror();
    let (proxy, _) = serve("", app.port, "x-forwarded-for");
    let mut wire = proxy.connect();
    for number in 0..2_000_u32 {
        let address = Ipv4Addr::from(0x0c00_0000 + number);
        let request = format!(
            "GET / HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: {address}\r\n\r\n"
        );
        assert_eq!(wire.ask(request).0, 200);
        // This request can still be on its way out, and the connection is one too.
        assert!(proxy.load.visitors.count() <= 3);
    }
    drop(wire);
    eventually("nobody is left", || proxy.load.visitors.count() == 0);
    proxy.assert_log(&[] as &[&str]);
}

/// A request over HTTP/2 that the proxy passes on for a visitor.
fn of<'a>(visitor: &'a str, method: &'a str, path: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut fields = fields(method, path);
    fields.push(("x-forwarded-for", visitor));
    if method == "POST" {
        fields.push(("content-length", "5"));
    }
    fields
}

#[test]
fn a_visitor_who_drops_requests_leaves_the_others_on_the_same_connection_alone() {
    let (release, released) = channel::<()>();
    let (arrived, arrivals) = channel();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /held") {
            arrived.send(()).unwrap();
            let _ = released.lock().unwrap().recv_timeout(PATIENCE);
        } else if wire.body(head).is_err() {
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let certificates = Certificates::new("proxies-dropped");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = config("", app.port, "x-forwarded-for");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let (quiet, busy, third) = ("192.0.2.1", "192.0.2.2", "192.0.2.3");
    // Without a memory for fields, so that each status can be read.
    let mut shared = Http2::with_settings(&client, &proxy, &[(1, 0)]);
    let held = shared.get(&of(quiet, "GET", "/held"));
    arrivals.recv_timeout(PATIENCE).unwrap();

    // More than a visitor may drop. On a slow machine, time gives back some meanwhile.
    let mut dropped = 0;
    while dropped < 300 || shared.status(&of(busy, "GET", "/")) != Some(429) {
        assert!(dropped < 3_000, "nobody counts them");
        for _ in 0..50 {
            let stream = shared.start(&of(busy, "POST", "/dropped"));
            while proxy.load.requests.count() < 2 && !shared.answers.contains_key(&stream) {
                assert!(shared.is_answered_now(), "the connection ended");
            }
            shared.send(RESET, 0, stream, CANCEL.to_be_bytes());
            eventually("the request is over", || proxy.load.requests.count() == 1);
            dropped += 1;
        }
    }
    assert_eq!(shared.status(&of(third, "GET", "/")), Some(200));

    // The same without a pause. Pitu does not even see some of these.
    let burst = (0..600).flat_map(|_| {
        let stream = shared.start_later(&of(busy, "POST", "/dropped"));
        [stream.1, frame(RESET, 0, stream.0, &CANCEL.to_be_bytes())].concat()
    });
    let burst: Vec<u8> = burst.collect();
    shared.wire.send(burst);
    assert!(shared.is_answered_now(), "the connection ended");
    assert_eq!(shared.status(&of(third, "GET", "/")), Some(200));

    // The one who was there first still waits for an answer, and gets it.
    assert!(shared.answers.get(&held).is_none_or(|answer| answer.reset.is_none()));
    release.send(()).unwrap();
    assert_eq!(shared.answer(held).status, Some(200));
    // After a while, the busy one is welcome again.
    eventually("all is over", || proxy.load.requests.count() == 0);
    let mut waited = 0;
    loop {
        match shared.status(&of(busy, "GET", "/")) {
            Some(200) => break,
            status => assert_eq!(status, Some(429)),
        }
        waited += 1;
        assert!(waited < 300, "still refused");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(shared.is_answered_now());
    drop(shared);
    proxy.assert_settles(100);
    let log = proxy.log_after_the_end();
    let line = "Site example.com: a visitor behind a proxy dropped too many requests";
    assert!(!log.is_empty() && log.iter().all(|text| text.starts_with(line)), "{log:?}");
}

/// Files need no application, and count in the same way.
#[test]
fn a_visitor_who_drops_files_leaves_the_others_on_the_same_connection_alone() {
    let folder = file("dropped-files");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("large.bin"), vec![b'x'; 300_000]).unwrap();
    fs::write(folder.join("empty.txt"), "").unwrap();
    let certificates = Certificates::new("proxies-files");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = format!(
        "[networks]\nfront = ['127.0.0.1']\n[[sites]]\nhost = 'example.com'\nport = {}\n\
         public = '{}'\ntrusted_proxies = {{ from = ['front'], header = 'x-forwarded-for' }}\n",
        free_port(),
        folder.display()
    );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let (busy, other) = ("192.0.2.2", "192.0.2.3");
    // Without a memory for fields, and without room, so that no file is ever complete.
    let mut shared = Http2::with_settings(&client, &proxy, &[(1, 0), (4, 0)]);
    let mut dropped = 0;
    loop {
        let stream = shared.get(&of(busy, "GET", "/large.bin"));
        while !shared.answers.contains_key(&stream) {
            assert!(shared.is_answered_now(), "the connection ended");
        }
        if shared.answers[&stream].status == Some(429) {
            break;
        }
        assert_eq!(shared.answers[&stream].status, Some(200));
        shared.send(RESET, 0, stream, CANCEL.to_be_bytes());
        dropped += 1;
        assert!(dropped < 3_000, "nobody counts them");
    }
    assert!(dropped >= 200, "{dropped}");
    assert_eq!(shared.status(&of(other, "GET", "/empty.txt")), Some(200));
    eventually("the files are closed", || proxy.load.files.count() == 0);
    drop(shared);
    proxy.assert_settles(100);
}

/// Only a visitor who does not go on dropped the request.
#[test]
fn an_application_that_goes_quiet_does_not_count_against_the_visitor() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        wire.assert_closed();
        false
    });
    let certificates = Certificates::new("proxies-quiet");
    let client = certificates.issue("example.com", &["example.com"]);
    let limits = "limits = { stream_idle_seconds = 1 }\nredirect_from";
    let config = config("", app.port, "x-forwarded-for").replace("redirect_from", limits);
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut shared = Http2::with_settings(&client, &proxy, &[(1, 0)]);
    // Each round ends 100 requests, and time makes up for ten in its second.
    let mut round = |visitor: &str, method: &str| -> Vec<Option<u16>> {
        let streams = (0..100).map(|_| match method {
            "POST" => shared.start(&of(visitor, method, "/")),
            _ => shared.get(&of(visitor, method, "/")),
        });
        let streams: Vec<u32> = streams.collect();
        let answers = streams.into_iter().map(|stream| shared.answer(stream));
        let answers = answers.map(|answer| {
            assert!(answer.reset.is_some() || answer.status == Some(429), "{answer:?}");
            answer.status
        });
        answers.collect()
    };
    for number in 0..4 {
        let found = round("192.0.2.1", "GET");
        assert!(found.iter().all(|&status| status == Some(200)), "{number}: {found:?}");
    }
    // This one does not send the uploads that it announced.
    let mut rounds = 0;
    while !round("192.0.2.2", "POST").contains(&Some(429)) {
        rounds += 1;
        assert!(rounds < 10, "nobody counts them");
    }
    assert!(round("192.0.2.1", "GET").iter().all(|&status| status == Some(200)));
    drop(shared);
    proxy.assert_settles(100);
}

/// How Pitu counts dropped requests is decided for a whole connection.
#[test]
fn a_connection_over_http2_ends_gently_when_a_reload_changes_whether_it_is_a_proxy() {
    let (app, release, arrivals) = holding();
    let certificates = Certificates::new("proxies-reload");
    let client = certificates.issue("example.com", &["example.com"]);
    let with_list = |list: &str| {
        let text = config("", app.port, "x-forwarded-for");
        text.replace("['127.0.0.1']", list)
    };
    let (named, others) = ("['127.0.0.1']", "['10.0.0.0/8']");
    let proxy = Proxy::secured(&with_list(named), certificates.path(), PATIENCE);
    let path = file("proxies-reload.toml");
    let reload = |list: &str| {
        write_config(&path, &with_list(list));
        proxy.live.reload(&path).unwrap();
    };
    for (same, changed) in [("['127.0.0.0/8', '10.0.0.0/8']", others), ("['10.0.0.5']", named)] {
        let mut wire = Http2::with_settings(&client, &proxy, &[(1, 0)]);
        let held = wire.get(&of("192.0.2.1", "GET", "/held"));
        arrivals.recv_timeout(PATIENCE).unwrap();
        // It is still a proxy, or still none.
        reload(same);
        for _ in 0..3 {
            assert_eq!(wire.status(&of("192.0.2.1", "GET", "/")), Some(200), "{same}");
            assert!(wire.is_answered_now(), "{same}");
        }
        reload(changed);
        // The visitor could not know that yet, so this one still gets its answer.
        assert_eq!(wire.status(&of("192.0.2.1", "GET", "/")), Some(200), "{changed}");
        while wire.leaving.is_none() {
            wire.frame().unwrap();
        }
        assert_eq!(wire.leaving, Some(0), "{changed}");
        release.send(()).unwrap();
        assert_eq!(wire.answer(held).status, Some(200), "{changed}");
        wire.read_to_end();
    }
    proxy.assert_settles(100);
}
