//! Stopping lets open requests finish.

use std::net::TcpStream;
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::support::{App, PATIENCE, Proxy, get};

/// An application that answers only when told to.
fn held() -> (App, Sender<()>) {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        let _ = released.lock().unwrap().recv_timeout(PATIENCE);
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
        true
    });
    (app, release)
}

#[test]
fn open_requests_finish_and_new_connections_are_refused() {
    let (app, release) = held();
    let proxy = Proxy::start(app.port);
    let address = proxy.address;
    let mut client = proxy.connect();
    client.send(get("/"));
    app.wait_for_request();

    let stopping = proxy.stop();
    // A forgotten listener would accept many more before its queue is full.
    let accepted = (0..20).take_while(|_| {
        sleep(Duration::from_millis(20));
        TcpStream::connect(address).is_ok()
    });
    assert!(accepted.count() < 20, "still accepting");
    release.send(()).unwrap();
    assert_eq!(client.response(), Some((200, "done".into())));
    client.assert_closed();
    assert_eq!(stopping.join().unwrap(), 0);
}

#[test]
fn unused_connections_do_not_hold_up_the_stop() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut idle = proxy.connect();
    assert_eq!(idle.ask(get("/")).0, 200);
    // Nobody knows the length of this upload before its last chunk.
    let mut chunked = proxy.connect();
    let upload = "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n\
                  5\r\nhello\r\n0\r\n\r\n";
    assert_eq!(chunked.ask(upload), (200, "hello".into()));
    let mut fresh = proxy.connect();
    // Answered after the server accepted the connection above.
    assert_eq!(proxy.connect().ask(get("/")).0, 200);

    let start = Instant::now();
    assert_eq!(proxy.stop().join().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_secs(2));
    idle.assert_closed();
    chunked.assert_closed();
    fresh.assert_closed();
}

#[test]
fn a_request_that_never_ends_is_cut_off_and_counted() {
    let (app, _release) = held();
    let proxy = Proxy::with_drain(app.port, Duration::from_millis(1500));
    let mut client = proxy.connect();
    client.send(get("/"));
    app.wait_for_request();
    assert_eq!(proxy.stop().join().unwrap(), 1);
    client.assert_closed();
}
