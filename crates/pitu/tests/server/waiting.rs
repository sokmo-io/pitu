//! Requests that wait while their application restarts.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::support::{
    App, Bystander, PATIENCE, Proxy, Wire, eventually, file, free_port, get, is_own_visitor, site, write_config,
};

const SECOND: Duration = Duration::from_secs(1);

/// `example.com` with an application that is down, and `other` with one that
/// works, so that a bystander can use it.
fn beside(other: &App, port: u16, limits: &str) -> String {
    let second = format!("[[sites]]\nhost = 'other'\nport = {}\n", other.port);
    site(port, limits) + &second
}

fn wait_for(proxy: &Proxy, count: usize) {
    eventually("the requests wait", || proxy.load.waiting.count() == count);
}

#[test]
fn a_restart_within_the_waiting_time_loses_no_request() {
    let working = App::echo("");
    let tests = [SECOND / 2, SECOND * 9].map(|pause| {
        let port = free_port();
        let proxy = Proxy::serve(&beside(&working, port, ""), PATIENCE);
        (pause, port, proxy)
    });
    thread::scope(|scope| {
        for (pause, port, proxy) in &tests {
            scope.spawn(move || {
                let bystander = Bystander::asking(proxy, "other");
                let mut clients: Vec<_> = (0..20).map(|_| proxy.connect()).collect();
                let start = Instant::now();
                for (number, client) in clients.iter_mut().enumerate() {
                    // Waiting is safe for every method.
                    client.send(format!(
                        "POST /{number} HTTP/1.1\r\nHost: example.com\r\n\
                         Content-Length: 4\r\n\r\nbody"
                    ));
                }
                wait_for(proxy, clients.len());
                sleep(pause.saturating_sub(start.elapsed()));
                let app = App::echo_on(*port, "back ");
                for client in &mut clients {
                    assert_eq!(client.response(), Some((200, "back body".into())));
                }
                assert!(start.elapsed() >= *pause);
                // Each request arrived once.
                let mut requests = app.requests();
                requests.sort_unstable();
                requests.dedup();
                assert_eq!(requests.len(), clients.len());
                assert_eq!(app.requests().len(), clients.len());
                assert_eq!(proxy.load.waiting.count(), 0);
                bystander.assert_served();
                drop(clients);
                proxy.assert_settles(21);
            });
        }
    });
}

#[test]
fn an_application_that_stays_away_gives_502_after_the_waiting_time() {
    let working = App::echo("");
    let config = beside(&working, free_port(), "restart_wait_seconds = 1");
    let proxy = Proxy::serve(&config, PATIENCE);
    let bystander = Bystander::asking(&proxy, "other");
    let mut client = proxy.connect();
    let start = Instant::now();
    assert_eq!(client.ask(get("/")).0, 502);
    let elapsed = start.elapsed();
    assert!((SECOND..SECOND * 10).contains(&elapsed), "{elapsed:?}");
    bystander.assert_served();
    drop(client);
    proxy.assert_settles(1);
}

#[test]
fn a_full_queue_refuses_at_once_and_the_queue_is_served_later() {
    const PLACES: usize = 1_000;
    // Each client needs a socket on both sides, all in this process.
    assert!(pitu::open_files::raise().unwrap() > 4 * 1_024);
    let working = App::echo("");
    let port = free_port();
    let config = beside(&working, port, "restart_wait_seconds = 60");
    // All clients come from one address, and one of the requests comes on top.
    let server = "[server]\nmax_connections_per_ip = 2000\nmax_requests_per_ip = 2000\n";
    let proxy = Proxy::serve(&(server.to_owned() + &config), PATIENCE);
    let bystander = Bystander::asking(&proxy, "other");
    let mut clients: Vec<_> = (0..PLACES)
        .map(|_| {
            let mut client = proxy.connect();
            client.send(get("/"));
            client.patient(SECOND * 60)
        })
        .collect();
    wait_for(&proxy, PLACES);
    for _ in 0..10 {
        let start = Instant::now();
        assert_eq!(proxy.connect().ask(get("/")).0, 502);
        assert!(start.elapsed() < SECOND * 5, "{:?}", start.elapsed());
    }
    assert_eq!(proxy.load.waiting.count(), PLACES);

    // Clients that leave make room for others.
    clients.truncate(PLACES - 100);
    wait_for(&proxy, PLACES - 100);
    let mut late = proxy.connect().patient(SECOND * 60);
    late.send(get("/late"));
    wait_for(&proxy, PLACES - 99);

    let app = App::echo_on(port, "back");
    for client in clients.iter_mut().chain([&mut late]) {
        let response = client.response();
        let back = response == Some((200, "back".into()));
        // The answer can reach the client before the writer has its reason.
        assert!(back, "{response:?}\n{}", proxy.log_after_the_end().join("\n"));
    }
    assert_eq!(app.requests().len(), PLACES - 99);
    bystander.assert_served();
    drop((clients, late));
    proxy.assert_settles(PLACES);
}

#[test]
fn a_reload_does_not_disturb_requests_that_wait() {
    let new = App::echo("new");
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 60");
    let mut waiting = proxy.connect();
    waiting.send(get("/"));
    wait_for(&proxy, 1);

    let path = file("waiting.toml");
    write_config(&path, &site(new.port, "restart_wait_seconds = 0"));
    proxy.live.reload(&path).unwrap();
    // New requests use the new revision, and the old one keeps its port.
    let mut other = proxy.connect();
    assert_eq!(other.ask(get("/")), (200, "new".into()));
    assert_eq!(proxy.load.waiting.count(), 1);
    let _old = App::echo_on(port, "old");
    assert_eq!(waiting.response(), Some((200, "old".into())));
    assert_eq!(waiting.ask(get("/")), (200, "new".into()));
    drop((waiting, other));
    proxy.assert_settles(2);
}

#[test]
fn stopping_lets_requests_wait_until_the_drain_ends() {
    // The application comes back in time.
    let port = free_port();
    let proxy = Proxy::with_limits(port, "restart_wait_seconds = 60");
    let mut client = proxy.connect();
    client.send(get("/"));
    wait_for(&proxy, 1);
    let load = proxy.load.clone();
    let stopping = proxy.stop();
    sleep(SECOND / 2);
    let _app = App::echo_on(port, "back");
    assert_eq!(client.response(), Some((200, "back".into())));
    client.assert_closed();
    assert_eq!(stopping.join().unwrap(), 0);
    assert_eq!(load.waiting.count() + load.connections.count(), 0);

    // It does not, and the request is cut off with everything it holds.
    let config = site(free_port(), "restart_wait_seconds = 60");
    let proxy = Proxy::serve(&config, SECOND);
    let mut client = proxy.connect();
    client.send(get("/"));
    wait_for(&proxy, 1);
    let load = proxy.load.clone();
    assert_eq!(proxy.stop().join().unwrap(), 1);
    client.assert_closed();
    assert_eq!(load.waiting.count() + load.requests.count(), 0);
    assert_eq!(load.connections.count(), 0);
}

#[test]
fn only_a_refused_connection_is_tried_again() {
    // This application accepts every connection and drops it.
    let app = App::start(|_, _| false);
    let proxy = Proxy::with_limits(app.port, "restart_wait_seconds = 60");
    let start = Instant::now();
    assert_eq!(proxy.connect().ask(get("/")).0, 502);
    assert!(start.elapsed() < SECOND * 5);
    assert_eq!(app.requests(), ["GET /"]);
    assert_eq!(app.connections(), 1);
    proxy.assert_settles(0);
}

#[test]
fn an_application_that_does_not_take_connections_gives_502_after_the_connect_time() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        socket.listen(1).unwrap()
    });
    // Nobody accepts, so the system lets new connections hang when its queue
    // is full.
    let address: SocketAddr = listener.local_addr().unwrap();
    let mut queue = Vec::new();
    loop {
        match TcpStream::connect_timeout(&address, SECOND / 2) {
            Ok(stream) => queue.push(stream),
            Err(error) if error.kind() == ErrorKind::TimedOut => break,
            Err(error) => panic!("{error}"),
        }
        assert!(queue.len() < 1000, "the queue is never full");
    }

    let working = App::echo("");
    let limits = "connect_seconds = 1, restart_wait_seconds = 10";
    let config = beside(&working, address.port(), limits);
    let proxy = Proxy::serve(&config, PATIENCE);
    let bystander = Bystander::asking(&proxy, "other");
    let start = Instant::now();
    assert_eq!(proxy.connect().ask(get("/")).0, 502);
    // Only a refused connection is tried again.
    let elapsed = start.elapsed();
    assert!(elapsed >= SECOND && elapsed < SECOND * 5, "{elapsed:?}");
    proxy.assert_log(&[format!(
        "Site example.com: the application on port {} did not take the connection in time (502)",
        address.port()
    )]);
    bystander.assert_served();
    proxy.assert_settles(1);
}

#[test]
fn a_client_that_leaves_with_a_body_gives_its_place_back() {
    let working = App::echo("");
    let config = beside(&working, free_port(), "restart_wait_seconds = 3");
    let proxy = Proxy::serve(&config, PATIENCE);
    let bystander = Bystander::asking(&proxy, "other");
    // With hyper, Pitu does not read the rest of a body before the application is back.
    // The end of the connection is behind it, so Pitu sees it after the wait.
    for (length, at_once) in [(4, true), (9, is_own_visitor())] {
        let mut client: Wire = proxy.connect();
        let start = Instant::now();
        client.send(format!(
            "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\nbody"
        ));
        wait_for(&proxy, 1);
        drop(client);
        wait_for(&proxy, 0);
        assert_eq!(start.elapsed() < SECOND * 3, at_once, "{length} bytes");
    }
    bystander.assert_served();
    proxy.assert_settles(1);
}
