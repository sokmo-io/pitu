//! Several cores behave as one server.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::support::{
    App, PATIENCE, Proxy, Stop, Wire, eventually, file, get, header, site, status, write_config,
};

const CORES: usize = 4;

fn on_cores(server: &str, sites: &str) -> Proxy {
    Proxy::on_cores(CORES, &format!("[server]\n{server}\n{sites}"), PATIENCE)
}

fn counts(proxy: &Proxy) -> Vec<usize> {
    proxy.load.cores.iter().map(|core| core.count()).collect()
}

/// Open connections that are used once, so that each has its core.
fn open(proxy: &Proxy, count: usize) -> Vec<Wire> {
    let clients = (0..count).map(|_| {
        let mut client = proxy.connect();
        assert_eq!(client.ask(get("/")).0, 200);
        client
    });
    clients.collect()
}

#[test]
fn an_open_request_breaks_a_tie_between_connections() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n");
        wire.assert_closed();
        false
    });
    for number in [2, 4] {
        let proxy = Proxy::on_cores(number, &site(app.port, ""), PATIENCE);
        let mut busy = proxy.connect();
        busy.send(get("/events"));
        assert_eq!(status(&busy.head().unwrap()), 200);
        let _quiet: Vec<_> = (1..number).map(|_| proxy.connect()).collect();
        eventually("one on each core", || counts(&proxy) == vec![1; number]);
        let _next = proxy.connect();
        eventually("the next connection went to a quiet core", || {
            let open = counts(&proxy);
            open[0] == 1 && open.iter().sum::<usize>() == number + 1
        });
    }
}

#[test]
fn long_connections_are_spread_evenly() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n");
        wire.assert_closed();
        false
    });
    // Below 128: macOS resets connections that arrive while so many wait for the application.
    for count in [8, 100] {
        let proxy = on_cores("", &site(app.port, ""));
        // Streams that never end, all opened at once.
        let mut clients: Vec<_> = (0..count).map(|_| proxy.connect()).collect();
        for client in &mut clients {
            client.send(get("/events"));
        }
        for client in &mut clients {
            assert_eq!(status(&client.head().unwrap()), 200);
        }
        assert_eq!(counts(&proxy), [count / CORES; CORES]);

        // Connections that come and go fill the gaps that others leave.
        clients.truncate(count / 2);
        eventually("half of them left", || {
            proxy.load.connections.count() == count / 2
        });
        for _ in clients.len()..count {
            let mut client = proxy.connect();
            client.send(get("/events"));
            client.head().unwrap();
            clients.push(client);
        }
        assert_eq!(counts(&proxy), [count / CORES; CORES]);
    }
}

#[test]
fn the_cap_on_connections_holds_for_all_cores_together() {
    const CAP: usize = 10;
    let app = App::echo("");
    let proxy = on_cores(&format!("max_connections = {CAP}"), &site(app.port, ""));
    // Not a multiple of the cores, so a share for each could not give it.
    let clients = open(&proxy, CAP);
    let highest = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..25 {
                    let head = proxy.connect().head().unwrap();
                    assert_eq!(status(&head), 503);
                    highest.fetch_max(proxy.load.connections.count(), Ordering::Relaxed);
                }
            });
        }
    });
    assert_eq!(highest.into_inner(), CAP);
    assert_eq!(counts(&proxy).iter().sum::<usize>(), CAP);
    drop(clients);
    proxy.assert_settles(CAP);
    // Every place is free again.
    drop(open(&proxy, CAP));
}

#[test]
fn the_cap_on_requests_holds_for_all_cores_together() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /held ") {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let proxy = on_cores("max_connections = 9", &site(app.port, ""));
    let mut clients = open(&proxy, 9);
    // A lower cap does not close connections, so only their requests count.
    let path = file("requests.toml");
    let lower = format!("[server]\nmax_connections = 5\n{}", site(app.port, ""));
    write_config(&path, &lower);
    proxy.live.reload(&path).unwrap();
    let (held, others) = clients.split_at_mut(5);
    for client in &mut *held {
        client.send(get("/held"));
    }
    eventually("five are open", || proxy.load.requests.count() == 5);
    for client in others {
        assert_eq!(client.ask(get("/")).0, 503);
    }
    for _ in &*held {
        release.send(()).unwrap();
    }
    for client in held {
        assert_eq!(client.response().unwrap().0, 200);
    }
}

#[test]
fn unused_connections_of_another_core_make_room() {
    // Each site has its own application, so nothing can be used again.
    let apps: Vec<_> = (0..12).map(|_| App::echo("")).collect();
    let sites = apps.iter().enumerate().map(|(index, app)| {
        let port = app.port;
        format!("[[sites]]\nhost = 'site{index}'\nport = {port}\n")
    });
    let proxy = on_cores("max_connections = 4", &sites.collect::<String>());
    let mut clients: Vec<_> = (0..CORES).map(|_| proxy.connect()).collect();
    eventually("one on each core", || counts(&proxy) == [1; CORES]);
    for round in 0..36 {
        let host = round % apps.len();
        let request = format!("GET / HTTP/1.1\r\nHost: site{host}\r\n\r\n");
        // The first core leaves them behind, and the others need the room.
        let client = if round < 12 { 0 } else { round % CORES };
        assert_eq!(clients[client].ask(request).0, 200);
        eventually("the oldest is closed", || proxy.load.upstreams.count() <= 4);
    }
}

/// Every request needs room that only another core can make, and all cores ask all the time.
#[test]
fn making_room_never_touches_a_connection_in_use() {
    const CLIENTS: usize = 3 * CORES;
    let apps: Vec<_> = (0..9).map(|_| App::echo("")).collect();
    let sites = apps.iter().enumerate().map(|(index, app)| {
        let port = app.port;
        format!("[[sites]]\nhost = 'site{index}'\nport = {port}\n")
    });
    let server = format!("max_connections = {CLIENTS}");
    let proxy = on_cores(&server, &sites.collect::<String>());
    let start = Instant::now();
    thread::scope(|scope| {
        for number in 0..CLIENTS {
            let proxy = &proxy;
            scope.spawn(move || {
                let mut client = proxy.connect();
                for round in 0..50 {
                    let host = (number * 5 + round * 7) % 9;
                    // Nobody repeats a POST, so a connection that is cut gives 502.
                    let request = format!(
                        "POST / HTTP/1.1\r\nHost: site{host}\r\nContent-Length: 4\r\n\r\n{round:04}"
                    );
                    let (status, body) = client.ask(request);
                    assert_eq!(status, 200, "{number} {round}");
                    assert!(body.ends_with(&format!("{round:04}")), "{body}");
                }
            });
        }
    });
    let after = start.elapsed();
    assert!(after < PATIENCE, "{after:?}");
    eventually("the oldest are closed", || proxy.load.upstreams.count() <= CLIENTS);
    proxy.assert_settles(CLIENTS);
}

#[test]
fn a_reload_reaches_every_core_and_no_request_mixes_two_revisions() {
    const RELOADS: usize = 60;
    // Only the second revision allows this body, and only for its own port.
    let (small, large) = (App::echo("small"), App::echo("large"));
    let files = [(small.port, 1), (large.port, 2)].map(|(port, mib)| {
        let path = file(&format!("mixed-{mib}.toml"));
        write_config(&path, &site(port, &format!("body_mib = {mib}")));
        path
    });
    let proxy = on_cores("", &site(small.port, "body_mib = 1"));
    let mut probes = open(&proxy, 2 * CORES);
    assert_eq!(counts(&proxy), [2; CORES]);
    let done = AtomicBool::new(false);
    let answers = [AtomicUsize::new(0), AtomicUsize::new(0)];
    thread::scope(|scope| {
        let _stop = Stop(&done);
        for _ in 0..CORES {
            scope.spawn(|| {
                let body = "a".repeat((1 << 20) + 1);
                while !done.load(Ordering::Relaxed) {
                    let mut client = proxy.connect();
                    client.send(format!(
                        "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    ));
                    client.send(&body);
                    let (status, text) = client.response().unwrap();
                    let kind = usize::from(status == 200);
                    assert!(status == 413 || text.starts_with("large"), "{status}");
                    answers[kind].fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        for round in 0..RELOADS {
            let next = (round + 1) % 2;
            proxy.live.reload(&files[next]).unwrap();
            // From here on, no core may use the old one.
            for probe in &mut probes {
                assert_eq!(probe.ask(get("/")).1, ["small", "large"][next]);
            }
            sleep(Duration::from_millis(10));
        }
        eventually("both answers were seen", || {
            answers
                .iter()
                .all(|count| count.load(Ordering::Relaxed) > 0)
        });
        done.store(true, Ordering::Relaxed);
    });
    assert!(small.heads().iter().all(|head| head.starts_with("GET")));
}

#[test]
fn a_stop_waits_for_every_core_and_only_as_long_as_it_may() {
    // The application answers `/1` first, then `/2` and so on.
    let turn = Arc::new(AtomicUsize::new(0));
    let current = Arc::clone(&turn);
    let app = App::start(move |wire, head| {
        let path = head.split(' ').nth(1).unwrap();
        let Ok(number) = path[1..].parse::<usize>() else {
            wire.assert_closed();
            return false;
        };
        eventually("its turn", || current.load(Ordering::Relaxed) >= number);
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
        true
    });
    let ask = |proxy: &Proxy, path: fn(usize) -> String| {
        let mut clients: Vec<_> = (0..CORES).map(|_| proxy.connect()).collect();
        for (index, client) in clients.iter_mut().enumerate() {
            client.send(get(&path(index + 1)));
        }
        eventually("each core has a request", || {
            counts(proxy) == [1; CORES] && proxy.load.upstreams.count() == CORES
        });
        clients
    };

    let proxy = on_cores("", &site(app.port, ""));
    let mut clients = ask(&proxy, |number| format!("/{number}"));
    let stopping = proxy.stop();
    for client in &mut clients {
        sleep(Duration::from_millis(100));
        assert!(!stopping.is_finished());
        turn.fetch_add(1, Ordering::Relaxed);
        assert_eq!(client.response(), Some((200, "done".into())));
        client.assert_closed();
    }
    assert_eq!(stopping.join().unwrap(), 0);

    let limit = Duration::from_secs(1);
    let proxy = Proxy::on_cores(CORES, &site(app.port, ""), limit);
    let mut clients = ask(&proxy, |_| "/never".into());
    let load = proxy.load.clone();
    let start = Instant::now();
    assert_eq!(proxy.stop().join().unwrap(), CORES);
    // All cores drain at the same time.
    let elapsed = start.elapsed();
    assert!((limit..limit * 3).contains(&elapsed), "{elapsed:?}");
    clients.iter_mut().for_each(Wire::assert_closed);
    assert_eq!(load.connections.count() + load.requests.count(), 0);
    assert_eq!(load.upstreams.count(), 0);
}

#[test]
fn every_address_reaches_every_core() {
    let app = App::echo("");
    let listeners = vec![
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap(),
    ];
    let addresses: Vec<SocketAddr> = listeners
        .iter()
        .map(|listener| listener.local_addr().unwrap())
        .collect();
    let proxy = Proxy::listening(listeners, CORES, &site(app.port, ""), PATIENCE);
    let mut clients = Vec::new();
    for (round, address) in addresses.iter().enumerate() {
        for _ in 0..CORES {
            let mut client = Wire::open(*address);
            assert_eq!(client.ask(get("/")).0, 200);
            let head = app.heads().pop().unwrap();
            let (address, port) = (address.ip().to_string(), address.port().to_string());
            assert_eq!(header(&head, "x-forwarded-for"), Some(address.as_str()));
            assert_eq!(header(&head, "x-forwarded-port"), Some(port.as_str()));
            clients.push(client);
        }
        assert_eq!(counts(&proxy), [round + 1; CORES]);
    }
    // They share one cap and one stop.
    assert_eq!(proxy.load.connections.count(), 3 * CORES);
    assert_eq!(proxy.stop().join().unwrap(), 0);
    clients.iter_mut().for_each(Wire::assert_closed);
}
