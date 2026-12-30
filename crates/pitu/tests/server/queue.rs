//! The queue of a PHP site: who is next when every process is busy.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::command::Pitu;
use crate::fpm::{Asked, Fpm, record, socket};
use crate::frames::{CANCEL, Http2, RESET, fields};
use crate::php::{Place, behind, post};
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, Wire, eventually, file, get, header, status, write_config,
};

/// So many wait for each process.
const FOR_EACH: usize = 64;
const BUSY: &str = "Site example.com: the queue for 1 PHP process is full (503)";
const LATE: &str =
    "Site example.com: a request waited 10 seconds in the queue for 1 PHP process (503)";

/// The configuration with a number of processes.
fn with(processes: usize, config: &str) -> String {
    let (before, php) = config.split_once("php = {").unwrap();
    let php = php.replacen("' }", &format!("', processes = {processes} }}"), 1);
    format!("{before}php = {{{php}")
}

/// A site that believes this machine who the visitor is.
pub(super) fn site(place: &Place, fpm: &Fpm, processes: usize) -> String {
    with(processes, &behind("127.0.0.0/8", place, &fpm.socket, ""))
}

fn from(visitor: &str, target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: {visitor}\r\n\r\n")
}

/// Ask for a page and do not wait for it.
pub(super) fn send(proxy: &Proxy, visitor: &str, target: &str) -> Wire {
    let mut wire = proxy.connect();
    wire.send(from(visitor, target));
    wire
}

/// Processes that say what they got, and answer each request only when they are told.
fn held(processes: usize) -> (Fpm, Receiver<String>, Sender<()>) {
    held_on(&socket(), processes)
}

fn held_on(socket: &Path, processes: usize) -> (Fpm, Receiver<String>, Sender<()>) {
    let (began, begins) = channel();
    let (go, wait) = channel::<()>();
    let (began, wait) = (Mutex::new(began), Mutex::new(wait));
    let fpm = Fpm::start_on(socket, processes, move |asked| {
        asked.body();
        let target = asked.names["REQUEST_URI"].clone();
        let _ = began.lock().unwrap().send(target);
        // Without a sender, everybody goes on.
        let _ = wait.lock().unwrap().recv();
        asked.answer("\r\ndone");
    });
    (fpm, begins, go)
}

fn next(begins: &Receiver<String>) -> String {
    begins.recv_timeout(PATIENCE).unwrap()
}

/// Nothing arrives, for as long as that takes when something goes wrong.
#[track_caller]
fn assert_quiet(begins: &Receiver<String>) {
    let next = begins.recv_timeout(Duration::from_millis(150));
    assert!(next.is_err(), "{next:?}");
}

/// Wait until so many requests are open, and a moment more, so that they stand in the queue.
fn all_wait(proxy: &Proxy, open: usize) {
    eventually("all are open", || proxy.load.requests.count() == open);
    thread::sleep(Duration::from_millis(50));
}

/// Counts how many requests are at PHP together.
fn counting(processes: usize, page: Duration) -> (Fpm, Arc<AtomicUsize>) {
    let (now, most) = (AtomicUsize::new(0), Arc::new(AtomicUsize::new(0)));
    let seen = Arc::clone(&most);
    let fpm = Fpm::start(processes, move |asked| {
        let together = now.fetch_add(1, Ordering::SeqCst) + 1;
        seen.fetch_max(together, Ordering::SeqCst);
        asked.body();
        thread::sleep(page);
        now.fetch_sub(1, Ordering::SeqCst);
        asked.answer("\r\ndone");
    });
    (fpm, most)
}

#[test]
fn php_never_has_more_requests_than_processes() {
    let place = Place::new();
    // PHP-FPM itself would take all of them.
    let (fpm, most) = counting(24, Duration::from_millis(20));
    let certificates = Certificates::new("queue");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = with(3, &place.config(&fpm.socket));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let streams: Vec<_> = (0..12).map(|_| http2.get(&fields("GET", "/two"))).collect();
    let mut wires: Vec<_> = (0..12)
        .map(|_| client.connect(&proxy, "example.com").unwrap())
        .collect();
    for wire in &mut wires {
        wire.send(post("Content-Length: 3\r\n", "abc"));
    }
    for wire in &mut wires {
        assert_eq!(wire.response(), Some((200, "done".into())));
    }
    for stream in streams {
        assert_eq!(http2.answer(stream).body, b"done");
    }
    assert_eq!(most.load(Ordering::SeqCst), 3);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
    drop((wires, http2));
    proxy.assert_settles(0);
}

#[test]
fn without_a_number_all_requests_go_to_php_at_once() {
    let place = Place::new();
    let (fpm, begins, go) = held(8);
    let proxy = place.serve(&fpm);
    let mut wires: Vec<_> = (0..8).map(|_| proxy.connect()).collect();
    for wire in &mut wires {
        wire.send(get("/"));
    }
    for _ in 0..8 {
        next(&begins);
    }
    drop(go);
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200);
    }
}

/// A wrong number does no harm but to the order: the rest waits at PHP-FPM, or a process has
/// nothing to do.
#[test]
fn a_wrong_number_of_processes_loses_no_request() {
    for (pool, processes) in [(2, 8), (8, 2)] {
        let place = Place::new();
        let (fpm, most) = counting(pool, Duration::from_millis(5));
        let proxy = Proxy::serve(&with(processes, &place.config(&fpm.socket)), PATIENCE);
        let mut wires: Vec<_> = (0..40).map(|_| proxy.connect()).collect();
        for wire in &mut wires {
            wire.send(get("/"));
        }
        for wire in &mut wires {
            assert_eq!(wire.response(), Some((200, "done".into())), "{processes}");
        }
        assert!(most.load(Ordering::SeqCst) <= 2);
        assert!(proxy.log().is_empty(), "{:?}", proxy.log());
        drop(wires);
        proxy.assert_settles(0);
    }
}

/// A visitor is the same as for the other limits: whoever a named proxy states, and a whole
/// network with IPv6.
#[test]
fn visitors_take_turns_and_a_network_is_one_of_them() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let proxy = Proxy::serve(&site(&place, &fpm, 1), PATIENCE);
    let mut wires = vec![send(&proxy, "192.0.2.1", "/first")];
    assert_eq!(next(&begins), "/first");
    for (visitor, target) in [
        ("2001:db8::1", "/a1"),
        ("2001:db8::2:2", "/a2"),
        ("2001:db8::3", "/a3"),
        ("203.0.113.7", "/b1"),
        ("2001:db8:0:1::1", "/c1"),
        ("::ffff:203.0.113.7", "/b2"),
    ] {
        wires.push(send(&proxy, visitor, target));
        all_wait(&proxy, wires.len());
    }
    let mut order = Vec::new();
    for _ in 1..wires.len() {
        go.send(()).unwrap();
        order.push(next(&begins));
    }
    assert_eq!(order, ["/a1", "/b1", "/c1", "/a2", "/b2", "/a3"]);
    drop(go);
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200);
    }
}

#[test]
fn a_full_queue_refuses_the_newest_of_whoever_has_the_most() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let proxy = Proxy::serve(&site(&place, &fpm, 1), PATIENCE);
    let mut first = send(&proxy, "192.0.2.1", "/first");
    assert_eq!(next(&begins), "/first");
    let mut many = Vec::new();
    for number in 0..FOR_EACH {
        let mut wire = proxy.connect();
        let head = format!(
            "Host: example.com\r\nX-Forwarded-For: 203.0.113.7\r\n{}",
            "Content-Length: 1000"
        );
        wire.send(format!(
            "POST /{number} HTTP/1.1\r\n{head}\r\n\r\n{}",
            "x".repeat(1000)
        ));
        // They count for the memory while they wait. No fixed pause for each of them, or the
        // first one has waited too long on a slow machine.
        eventually("it is here", || {
            proxy.load.for_php.count() == (number + 1) * 1000
        });
        many.push(wire);
    }
    all_wait(&proxy, FOR_EACH + 1);
    let mut other = send(&proxy, "203.0.113.8", "/other");
    let head = many.pop().unwrap().head().unwrap();
    assert_eq!(
        (status(&head), header(&head, "retry-after")),
        (503, Some("10"))
    );
    eventually("its form is gone", || {
        proxy.load.for_php.count() == (FOR_EACH - 1) * 1000
    });
    // The one with the most has no room for another one.
    let mut again = send(&proxy, "203.0.113.7", "/again");
    assert_eq!(again.response().unwrap().0, 503);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/0");
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/other");
    drop(go);
    for wire in many.iter_mut().chain([&mut first, &mut other]) {
        assert_eq!(wire.response(), Some((200, "done".into())));
    }
    let seen = fpm.seen();
    assert_eq!(seen.len(), FOR_EACH + 1);
    let last = format!("/{}", FOR_EACH - 1);
    assert!(
        seen.iter()
            .all(|names| names["REQUEST_URI"] != last && names["REQUEST_URI"] != "/again")
    );
    // One line for all of them, and a count at the end.
    proxy.assert_log(&[BUSY]);
    let lines = proxy.log_after_the_end();
    assert_eq!(
        lines,
        [
            BUSY.into(),
            format!("{BUSY}, and 1 more in the last minute")
        ]
    );
}

#[test]
fn whoever_waits_too_long_hears_when_to_come_back() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let certificates = Certificates::new("queue-late");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = with(1, &place.config(&fpm.socket));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut first = client.connect(&proxy, "example.com").unwrap();
    first.send(get("/first"));
    next(&begins);
    let start = Instant::now();
    let mut late = client.connect(&proxy, "example.com").unwrap();
    late.send(get("/late"));
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/late-too"));
    let head = late.head().unwrap();
    assert_eq!(
        (status(&head), header(&head, "retry-after")),
        (503, Some("10"))
    );
    late.body(&head).unwrap();
    let answer = http2.answer(stream);
    assert_eq!(answer.status, Some(503));
    let took = start.elapsed();
    assert!((10..15).contains(&took.as_secs()), "{took:?}");
    drop(go);
    assert_eq!(first.response().unwrap().0, 200);
    // The connection goes on.
    assert_eq!(late.ask(get("/late")).0, 200);
    assert_eq!(fpm.seen().len(), 2);
    proxy.assert_log(&[LATE]);
}

#[test]
fn one_question_for_up_goes_in_front_and_nothing_else_does() {
    let place = Place::new();
    let (fpm, begins, go) = held(2);
    let proxy = Proxy::serve(&site(&place, &fpm, 1), PATIENCE);
    let mut wires = vec![send(&proxy, "192.0.2.1", "/first")];
    next(&begins);
    let head = "Host: example.com\r\nX-Forwarded-For: 203.0.113.7\r\n";
    let with_body = format!("{head}Content-Length: 1\r\n\r\nx");
    for request in [
        from("203.0.113.7", "/up?a"),
        from("203.0.113.7", "/up/"),
        from("203.0.113.7", "//up"),
        from("203.0.113.7", "/upload"),
        from("203.0.113.7", "/UP"),
        from("203.0.113.7", "/%75p"),
        format!("POST /up HTTP/1.1\r\n{head}Content-Length: 0\r\n\r\n"),
        format!("GET /up HTTP/1.1\r\n{with_body}"),
        format!("DELETE /up HTTP/1.1\r\n{head}\r\n"),
    ] {
        let mut wire = proxy.connect();
        wire.send(request);
        wires.push(wire);
        all_wait(&proxy, wires.len());
    }
    assert_quiet(&begins);
    // PHP has one more than it has processes now, and the second question waits.
    let mut up = proxy.connect();
    up.send(from("203.0.113.8", "/up").replacen("GET", "HEAD", 1));
    assert_eq!(next(&begins), "/up");
    wires.push(send(&proxy, "203.0.113.8", "/up"));
    all_wait(&proxy, wires.len() + 1);
    assert_quiet(&begins);
    drop(go);
    assert_eq!(status(&up.head().unwrap()), 200);
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200);
    }
    // The place is free again, and an idle site needs none.
    assert_eq!(proxy.connect().ask(from("203.0.113.8", "/up")).0, 200);
}

#[test]
fn whoever_leaves_the_queue_never_reaches_php() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let certificates = Certificates::new("queue-leave");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = with(1, &place.config(&fpm.socket));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut first = client.connect(&proxy, "example.com").unwrap();
    first.send(get("/first"));
    next(&begins);
    let mut gone = client.connect(&proxy, "example.com").unwrap();
    gone.send(get("/gone"));
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/reset"));
    all_wait(&proxy, 3);
    let mut last = client.connect(&proxy, "example.com").unwrap();
    last.send(get("/last"));
    all_wait(&proxy, 4);
    drop(gone);
    http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
    all_wait(&proxy, 2);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/last");
    drop(go);
    assert_eq!(first.response().unwrap().0, 200);
    assert_eq!(last.response().unwrap().0, 200);
    assert_eq!(fpm.seen().len(), 2);
}

#[test]
fn a_form_joins_the_queue_when_all_of_it_is_there() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let proxy = Proxy::serve(&with(1, &place.config(&fpm.socket)), PATIENCE);
    let mut slow = proxy.connect();
    slow.send("POST /slow HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2\r\n\r\nx");
    all_wait(&proxy, 1);
    // It holds no process, and it is not in front of anybody.
    let mut first = proxy.connect();
    first.send(get("/first"));
    assert_eq!(next(&begins), "/first");
    let mut second = proxy.connect();
    second.send(get("/second"));
    all_wait(&proxy, 3);
    slow.send("y");
    all_wait(&proxy, 3);
    for expected in ["/second", "/slow"] {
        go.send(()).unwrap();
        assert_eq!(next(&begins), expected);
    }
    drop(go);
    for wire in [&mut slow, &mut first, &mut second] {
        assert_eq!(wire.response().unwrap().0, 200);
    }
}

/// PHP works on when a visitor leaves, so its process is not free.
#[test]
fn a_place_is_free_when_php_is_and_not_when_the_visitor_leaves() {
    let place = Place::new();
    let (began, begins) = channel();
    let (go, wait) = channel::<()>();
    let (began, wait) = (Mutex::new(began), Mutex::new(wait));
    let fpm = Fpm::start(4, move |asked| {
        asked.body();
        let target = asked.names["REQUEST_URI"].clone();
        if target == "/half" {
            asked.say("\r\nhalf");
        }
        began.lock().unwrap().send(target).unwrap();
        let _ = wait.lock().unwrap().recv();
        asked.answer("\r\ndone");
    });
    let certificates = Certificates::new("queue-place");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = with(1, &place.config(&fpm.socket));
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    // Before the answer began, in the middle of it, and over HTTP/2.
    for target in ["/one", "/half", "/two"] {
        if target == "/two" {
            let mut http2 = Http2::open(&client, &proxy);
            let stream = http2.get(&fields("GET", target));
            assert_eq!(next(&begins), target);
            http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
            eventually("it left", || proxy.load.requests.count() == 0);
        } else {
            let mut wire = client.connect(&proxy, "example.com").unwrap();
            wire.send(get(target));
            assert_eq!(next(&begins), target);
            if target == "/half" {
                assert_eq!(status(&wire.head().unwrap()), 200);
            }
        }
        eventually("it left", || proxy.load.requests.count() == 0);
        let mut other = client.connect(&proxy, "example.com").unwrap();
        other.send(get("/other"));
        assert_quiet(&begins);
        go.send(()).unwrap();
        assert_eq!(next(&begins), "/other");
        go.send(()).unwrap();
        assert_eq!(other.response().unwrap().0, 200, "{target}");
    }
    proxy.assert_settles(0);
}

/// A script that hangs keeps its place only for a while.
#[test]
fn a_place_comes_back_when_php_says_nothing_for_too_long() {
    let place = Place::new();
    let (fpm, begins, _go) = held(4);
    let config = with(1, &place.config(&fpm.socket))
        .replace("limits = {", "limits = { response_seconds = 1");
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut late = proxy.connect();
    late.send(get("/late"));
    next(&begins);
    assert_eq!(late.response().unwrap().0, 504);
    let start = Instant::now();
    let mut other = proxy.connect();
    other.send(get("/other"));
    assert_eq!(next(&begins), "/other");
    assert!(
        start.elapsed() > Duration::from_millis(700),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn somebody_who_drops_one_request_after_the_other_leaves_places_for_others() {
    for over_http2 in [false, true] {
        let place = Place::new();
        // Its pages end only when the test does, and the others at once.
        let (go, wait) = channel::<()>();
        let wait = Mutex::new(wait);
        let slow = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&slow);
        let fpm = Fpm::start(4, move |asked: &mut Asked| {
            asked.body();
            if asked.names["REQUEST_URI"] == "/slow" {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = wait.lock().unwrap().recv();
            }
            asked.answer("\r\ndone");
        });
        let certificates = Certificates::new("queue-drops");
        let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
        let proxy = Proxy::secured(&site(&place, &fpm, 4), certificates.path(), PATIENCE);
        for number in 0..20 {
            if over_http2 {
                let mut http2 = Http2::open(&client, &proxy);
                let mut request = fields("GET", "/slow");
                request.push(("x-forwarded-for", "203.0.113.7"));
                let stream = http2.get(&request);
                let expected = (number + 1).min(2);
                eventually("it is there", || slow.load(Ordering::SeqCst) == expected);
                all_wait(&proxy, 1);
                http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
            } else {
                let mut wire = client.connect(&proxy, "example.com").unwrap();
                wire.send(from("203.0.113.7", "/slow"));
                let expected = (number + 1).min(2);
                eventually("it is there", || slow.load(Ordering::SeqCst) == expected);
                all_wait(&proxy, 1);
                drop(wire);
            }
            eventually("it left", || proxy.load.requests.count() == 0);
            let start = Instant::now();
            let answer = client
                .connect(&proxy, "example.com")
                .unwrap()
                .ask(from("203.0.113.8", "/page"));
            assert_eq!(answer, (200, "done".into()));
            assert!(start.elapsed() < Duration::from_secs(2), "{number}");
        }
        assert_eq!(slow.load(Ordering::SeqCst), 2, "half of the processes");
        drop(go);
        proxy.assert_settles(0);
        // Nothing is held against that visitor afterwards.
        assert_eq!(
            client
                .connect(&proxy, "example.com")
                .unwrap()
                .ask(from("203.0.113.7", "/page"))
                .0,
            200
        );
    }
}

fn reload(proxy: &Proxy, config: &str) {
    let next = file("queue.toml");
    write_config(&next, config);
    proxy.live.reload(&next).unwrap();
}

#[test]
fn a_reload_keeps_the_line_and_its_new_number_counts_at_once() {
    let place = Place::new();
    let (fpm, begins, go) = held(4);
    let proxy = Proxy::serve(&site(&place, &fpm, 1), PATIENCE);
    let mut wires = vec![send(&proxy, "192.0.2.1", "/1")];
    next(&begins);
    for number in 2..6 {
        wires.push(send(&proxy, "192.0.2.1", &format!("/{number}")));
        all_wait(&proxy, wires.len());
    }
    reload(&proxy, &site(&place, &fpm, 1));
    assert_quiet(&begins);
    reload(&proxy, &site(&place, &fpm, 3));
    let two = [next(&begins), next(&begins)];
    assert!(
        two.contains(&"/2".into()) && two.contains(&"/3".into()),
        "{two:?}"
    );
    assert_quiet(&begins);
    // With fewer, the ones that are there go on, and nobody takes their place.
    reload(&proxy, &site(&place, &fpm, 1));
    for _ in 0..2 {
        go.send(()).unwrap();
    }
    assert_quiet(&begins);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/4");
    drop(go);
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200);
    }
}

#[test]
fn a_request_whose_socket_is_gone_joins_the_queue_of_the_new_one() {
    let place = Place::new();
    let (old, begins, go) = held(1);
    let proxy = Proxy::serve(&site(&place, &old, 1), PATIENCE);
    let mut first = send(&proxy, "192.0.2.1", "/first");
    next(&begins);
    let mut second = send(&proxy, "192.0.2.1", "/second");
    all_wait(&proxy, 2);
    let (new, new_begins, new_go) = held(4);
    reload(&proxy, &site(&place, &new, 1));
    let mut third = send(&proxy, "192.0.2.1", "/third");
    assert_eq!(next(&new_begins), "/third");
    std::fs::remove_file(&old.socket).unwrap();
    drop(go);
    assert_eq!(first.response().unwrap().0, 200);
    // The new queue has one process too, and that is busy.
    assert_quiet(&new_begins);
    new_go.send(()).unwrap();
    assert_eq!(next(&new_begins), "/second");
    drop(new_go);
    assert_eq!(second.response().unwrap().0, 200);
    assert_eq!(third.response().unwrap().0, 200);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

/// The old socket belongs to somebody else now, and the turn there with it.
#[test]
fn a_turn_at_the_socket_of_another_site_is_none_at_the_own_one() {
    let place = Place::new();
    let (old, begins, go) = held(1);
    let proxy = Proxy::serve(&site(&place, &old, 1), PATIENCE);
    let mut first = send(&proxy, "192.0.2.1", "/first");
    next(&begins);
    let mut second = send(&proxy, "192.0.2.1", "/second");
    all_wait(&proxy, 2);
    let (new, new_begins, new_go) = held(4);
    reload(&proxy, &(site(&place, &new, 1) + &elsewhere(&place, &old)));
    assert_eq!(next(&new_begins), "/second");
    let mut third = send(&proxy, "192.0.2.1", "/third");
    go.send(()).unwrap();
    assert_eq!(first.response().unwrap().0, 200);
    // Neither the old PHP-FPM gets it, nor the new one beside its only process.
    assert_quiet(&new_begins);
    assert_quiet(&begins);
    new_go.send(()).unwrap();
    assert_eq!(next(&new_begins), "/third");
    drop(new_go);
    assert_eq!(second.response().unwrap().0, 200);
    assert_eq!(third.response().unwrap().0, 200);
    drop((first, second, third));
    proxy.assert_settles(0);
}

#[test]
fn a_restart_of_php_fpm_loses_nobody_who_waits() {
    let place = Place::new();
    let path = socket();
    let with_socket = with(2, &crate::php::config(&place.0.join("public"), &path, ""));
    let proxy = Proxy::serve(&with_socket, PATIENCE);
    let mut wires: Vec<_> = (0..20).map(|_| proxy.connect()).collect();
    for wire in &mut wires {
        wire.send(post("Content-Length: 3\r\n", "abc"));
    }
    // Nobody holds a place for a PHP-FPM that is away, so all of them wait for it.
    eventually("all wait", || proxy.load.waiting.count() == 20);
    let _fpm = Fpm::start_on(&path, 2, |asked| {
        asked.body();
        asked.answer("\r\ndone");
    });
    for wire in &mut wires {
        assert_eq!(wire.response(), Some((200, "done".into())));
    }
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
    drop(wires);
    proxy.assert_settles(0);
}

#[test]
fn a_stop_still_serves_the_queue() {
    let place = Place::new();
    let (fpm, begins, go) = held(1);
    let proxy = Proxy::serve(&with(1, &place.config(&fpm.socket)), PATIENCE);
    let mut wires: Vec<_> = (0..4).map(|_| proxy.connect()).collect();
    for wire in &mut wires {
        wire.send(get("/"));
    }
    next(&begins);
    all_wait(&proxy, 4);
    let stopped = proxy.stop();
    thread::sleep(Duration::from_millis(50));
    drop(go);
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200);
    }
    assert_eq!(stopped.join().unwrap(), 0);
}

/// Two sites can have one pool, and its processes are not there twice.
#[test]
fn two_sites_with_one_socket_share_its_processes() {
    let place = Place::new();
    let (fpm, begins, go) = held(4);
    let first = with(1, &place.config(&fpm.socket));
    let second = first
        .replace("host = 'example.com'", "host = 'blog.example.com'")
        .replace("aliases = ['shop.example.com']\n", "");
    let proxy = Proxy::serve(&(first + &second), PATIENCE);
    let mut one = proxy.connect();
    one.send(get("/one"));
    next(&begins);
    let mut two = proxy.connect();
    two.send(get("/two").replace("example.com", "blog.example.com"));
    assert_quiet(&begins);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/two");
    drop(go);
    assert_eq!(one.response().unwrap().0, 200);
    assert_eq!(two.response().unwrap().0, 200);
}

/// Nobody should send a large file only to hear that there is nothing for it.
#[test]
fn a_site_without_a_program_says_so_before_the_upload() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    std::fs::remove_file(place.0.join("public/index.php")).unwrap();
    let proxy = place.serve(&fpm);
    let mut wire = proxy.connect();
    wire.send(post(
        "Content-Length: 50000000\r\nExpect: 100-continue\r\n",
        "",
    ));
    let head = wire.head().unwrap();
    assert_eq!(status(&head), 502, "{head}");
    assert_eq!(proxy.uploads.used(), 0);
    assert_eq!(fpm.connections(), 0);
}

/// The visitor heard that it failed, or left. PHP must not get the rest of the form then.
#[test]
fn a_form_that_failed_is_never_sent_to_its_end() {
    let certificates = Certificates::new("queue-form");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let mut targets = vec!["/late", "/leaves", "/half", "/reset", "/whole"];
    if cfg!(target_os = "macos") {
        // Its last record is ready and waits for the socket. The one of Linux has room for it.
        targets.push("/whole?last");
    }
    for target in targets {
        let has_answer = target.starts_with("/whole");
        let place = Place::new();
        let (began, begins) = channel();
        let (go, wait) = channel::<()>();
        let (ended, ends) = channel();
        let (began, wait) = (Mutex::new(began), Mutex::new(wait));
        let ended = Mutex::new(ended);
        let fpm = Fpm::start(2, move |asked| {
            let _ = asked.part();
            let target = asked.names["REQUEST_URI"].clone();
            if target == "/half" {
                asked.say("\r\nhalf");
            }
            if target.starts_with("/whole") {
                // The engine of the visitor can have one part of it, and never all.
                asked.say("Content-Length: 100000\r\n\r\n");
                asked.say(vec![b'x'; 100_000]);
            }
            began.lock().unwrap().send(target).unwrap();
            let _ = wait.lock().unwrap().recv();
            let _ = ended.lock().unwrap().send(asked.body().1);
            asked.answer("\r\ndone");
        });
        let config = with(1, &place.config(&fpm.socket));
        // A script that has answered may work on for this long.
        let idle = if has_answer { 60 } else { 1 };
        let idle = format!("limits = {{ stream_idle_seconds = {idle}");
        let config = config.replace("limits = {", &idle);
        let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
        let size = if target == "/whole?last" { 100_000 } else { 4 << 20 };
        let body = "x".repeat(size);
        let length = body.len().to_string();
        if has_answer || target == "/reset" {
            // This visitor takes nothing of an answer.
            let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 0)]);
            let mut request = fields("POST", target);
            request.push(("content-length", &length));
            let stream = http2.start(&request);
            http2.upload(stream, body.as_bytes());
            http2.last_part(stream, b"");
            assert_eq!(next(&begins), target);
            if has_answer {
                let load = &proxy.load;
                let has_all = || load.passing.count() + load.for_php.count() >= 100_000;
                eventually("Pitu has the answer", has_all);
                thread::sleep(Duration::from_millis(50));
            }
            http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
            eventually("it left", || proxy.load.requests.count() == 0);
        } else {
            let mut wire = client.connect(&proxy, "example.com").unwrap();
            let head = format!("Host: example.com\r\nContent-Length: {length}\r\n\r\n");
            wire.send(format!("POST {target} HTTP/1.1\r\n{head}{body}"));
            assert_eq!(next(&begins), target);
            if target != "/leaves" {
                let expected = if target == "/late" { 504 } else { 200 };
                assert_eq!(status(&wire.head().unwrap()), expected);
            }
        }
        eventually("it left", || proxy.load.requests.count() == 0);
        // The disk has it no more, and PHP still counts as busy.
        eventually("the form is gone", || proxy.uploads.used() == 0);
        let mut other = client.connect(&proxy, "example.com").unwrap();
        other.send(get("/other"));
        assert_quiet(&begins);
        go.send(()).unwrap();
        assert_eq!(
            ends.recv_timeout(PATIENCE),
            Ok(false),
            "{target}: all of it came"
        );
        assert_eq!(next(&begins), "/other");
        drop(go);
        assert_eq!(other.response().unwrap().0, 200);
        drop(other);
        proxy.assert_settles(0);
    }
}

/// The long time is for a script whose answer was taken, and not for a visitor who left.
#[test]
fn a_script_with_half_a_form_and_no_visitor_has_only_the_time_of_an_answer() {
    let certificates = Certificates::new("queue-half");
    let client = certificates.issue("example.com", &["example.com"]);
    let place = Place::new();
    let (go, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    let fpm = Fpm::start(2, move |asked| {
        if asked.names["REQUEST_URI"] == "/other" {
            asked.answer("\r\nok");
            return;
        }
        let _ = asked.part();
        asked.say("Content-Length: 100000\r\n\r\n");
        asked.say(vec![b'x'; 100_000]);
        let _ = wait.lock().unwrap().recv();
    });
    let config = with(1, &place.config(&fpm.socket));
    let limits = "limits = { response_seconds = 1, stream_idle_seconds = 600";
    let config = config.replace("limits = {", limits);
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    // This visitor takes nothing of an answer.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 0)]);
    let mut request = fields("POST", "/form");
    request.push(("content-length", "4194304"));
    let stream = http2.start(&request);
    http2.upload(stream, &vec![b'x'; 4 << 20]);
    http2.last_part(stream, b"");
    let load = &proxy.load;
    let has_all = || load.passing.count() + load.for_php.count() >= 100_000;
    eventually("Pitu has the answer", has_all);
    http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
    let mut other = client.connect(&proxy, "example.com").unwrap();
    other.send(get("/other"));
    assert_eq!(other.response(), Some((200, "ok".into())));
    drop((go, other, http2));
    proxy.assert_settles(0);
}

/// The way back to the last release, while a request still runs there.
#[test]
fn a_socket_that_comes_back_has_the_same_queue() {
    let place = Place::new();
    let (first, begins, go) = held(4);
    let second = Fpm::page(1, "second");
    let proxy = Proxy::serve(&site(&place, &first, 1), PATIENCE);
    let mut slow = send(&proxy, "192.0.2.1", "/slow");
    assert_eq!(next(&begins), "/slow");
    reload(&proxy, &site(&place, &second, 1));
    assert_eq!(proxy.connect().ask(get("/")), (200, "second".into()));
    reload(&proxy, &site(&place, &first, 1));
    let mut other = send(&proxy, "192.0.2.2", "/other");
    assert_quiet(&begins);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/other");
    drop(go);
    assert_eq!(slow.response().unwrap().0, 200);
    assert_eq!(other.response().unwrap().0, 200);
}

/// The number of a pool that is not in use says nothing about the one that is.
#[test]
fn a_release_that_cannot_be_used_leaves_the_last_number() {
    for processes in [", processes = 8", ""] {
        let place = Place::new();
        let (last, begins, go) = held(4);
        let proxy = Proxy::serve(&site(&place, &last, 1), PATIENCE);
        // There is no index.php in it.
        place.write("next/public/a.css", "");
        let next_socket = socket();
        let broken = crate::php::config(&place.0.join("next/public"), &next_socket, "");
        let broken = broken.replacen("' }", &format!("'{processes} }}"), 1);
        reload(&proxy, &broken);
        let mut wires: Vec<_> = (0..=FOR_EACH).map(|_| proxy.connect()).collect();
        for wire in &mut wires {
            wire.send(get("/"));
        }
        next(&begins);
        assert_quiet(&begins);
        all_wait(&proxy, 1 + FOR_EACH);
        // The log has the number that counts, and not the one of the file.
        assert_eq!(proxy.connect().ask(get("/")).0, 503);
        proxy.assert_log(&[BUSY]);
        drop(go);
        for wire in &mut wires {
            assert_eq!(wire.response().unwrap().0, 200);
        }
    }
}

/// The new pool of the site has no number, and the turn is one of the old pool.
#[test]
fn no_turn_goes_along_to_a_pool_without_a_queue() {
    let place = Place::new();
    let (old, begins, go) = held(1);
    let proxy = Proxy::serve(&site(&place, &old, 1), PATIENCE);
    let mut first = send(&proxy, "192.0.2.1", "/first");
    next(&begins);
    let mut second = send(&proxy, "192.0.2.1", "/second");
    all_wait(&proxy, 2);
    let (new, new_begins, new_go) = held(4);
    let own = behind("127.0.0.0/8", &place, &new.socket, "");
    reload(&proxy, &(own + &elsewhere(&place, &old)));
    go.send(()).unwrap();
    assert_eq!(first.response().unwrap().0, 200);
    assert_eq!(next(&new_begins), "/second");
    // The only process of the old one is free for its new site.
    let mut other = proxy.connect();
    other.send(get("/other").replace("example.com", "blog.example.com"));
    assert_eq!(next(&begins), "/other");
    drop((go, new_go));
    assert_eq!(other.response().unwrap().0, 200);
    assert_eq!(second.response().unwrap().0, 200);
}

/// Another site that has this socket now.
fn elsewhere(place: &Place, fpm: &Fpm) -> String {
    with(1, &place.config(&fpm.socket))
        .replace("'example.com'", "'blog.example.com'")
        .replace("aliases = ['shop.example.com']\n", "")
}

#[test]
fn nobody_waits_on_at_a_socket_that_another_site_has_now() {
    for processes in [1, 0] {
        let place = Place::new();
        let (old, begins, go) = held(1);
        let proxy = Proxy::serve(&site(&place, &old, 1), PATIENCE);
        let mut first = send(&proxy, "192.0.2.1", "/first");
        next(&begins);
        let mut second = send(&proxy, "192.0.2.1", "/second");
        all_wait(&proxy, 2);
        let new = Fpm::page(1, "new");
        let own = match processes {
            0 => behind("127.0.0.0/8", &place, &new.socket, ""),
            _ => site(&place, &new, 1),
        };
        let start = Instant::now();
        reload(&proxy, &(own + &elsewhere(&place, &old)));
        // The old process is busy all the time.
        assert_eq!(second.response(), Some((200, "new".into())));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        drop(go);
        assert_eq!(first.response().unwrap().0, 200);
    }
}

/// PHP works on for nobody, and each such connection is an open file.
#[test]
fn only_so_many_connections_stay_for_php_as_there_are_files_for() {
    let place = Place::new();
    let (old, begins, go) = held(4);
    let proxy = Proxy::serve(&site(&place, &old, 4), PATIENCE);
    let load = &proxy.load;
    for number in 1..=4 {
        let wire = send(&proxy, &format!("192.0.2.{number}"), "/left");
        next(&begins);
        drop(wire);
        eventually("it stays", || load.kept.count() == number);
    }
    // They push out no unused connection of another site.
    assert_eq!((load.upstreams.count(), load.applications()), (4, 0));
    // One for the process, and one for the request that may go in front.
    reload(&proxy, &site(&place, &old, 1));
    eventually("two are closed", || load.upstreams.count() == 2);
    assert_eq!(load.kept.count(), 2);
    let (new, new_begins, new_go) = held(4);
    reload(&proxy, &site(&place, &new, 1));
    for number in 5..=7 {
        // Each of them has the only turn, so the one before gave it back.
        let wire = send(&proxy, &format!("192.0.2.{number}"), "/left");
        next(&new_begins);
        drop(wire);
        eventually("it is closed", || load.upstreams.count() == 2);
        assert_eq!(load.kept.count(), 2);
    }
    drop((go, new_go));
    proxy.assert_settles(0);
    eventually("nothing is kept", || load.kept.count() == 0);
}

/// A script can answer first and read the form then, and nobody dropped anything.
#[test]
fn a_form_goes_on_after_a_visitor_took_the_whole_answer() {
    let place = Place::new();
    let (go, wait) = channel::<()>();
    let (ended, ends) = channel();
    let (wait, ended) = (Mutex::new(wait), Mutex::new(ended));
    let fpm = Fpm::start(1, move |asked| {
        let _ = asked.part();
        asked.say("Content-Length: 4\r\n\r\ndone");
        let _ = wait.lock().unwrap().recv();
        ended.lock().unwrap().send(asked.body().1).unwrap();
    });
    let proxy = Proxy::serve(&with(1, &place.config(&fpm.socket)), PATIENCE);
    let body = "x".repeat(4 << 20);
    let length = format!("Content-Length: {}\r\n", body.len());
    let mut wire = proxy.connect();
    wire.send(post(&length, &body));
    assert_eq!(wire.response(), Some((200, "done".into())));
    drop(wire);
    thread::sleep(Duration::from_millis(50));
    go.send(()).unwrap();
    assert_eq!(ends.recv_timeout(PATIENCE), Ok(true));
    proxy.assert_settles(0);
}

/// A script that works on after its answer has a file too, and no reload cuts it off.
#[test]
fn a_script_that_has_answered_is_not_one_too_many() {
    let place = Place::new();
    let (go, wait) = channel::<()>();
    let (wait, (ended, ends)) = (Mutex::new(wait), channel());
    let ended = Mutex::new(ended);
    let fpm = Fpm::start(4, move |asked| {
        asked.body();
        asked.say("Content-Length: 4\r\n\r\ndone");
        let _ = wait.lock().unwrap().recv();
        // Only an open connection takes both, and a line for the log is no part of the answer.
        let is_open = asked.raw(record(7, b"one")) && asked.raw(record(7, b"two"));
        ended.lock().unwrap().send(is_open).unwrap();
    });
    let proxy = Proxy::serve(&site(&place, &fpm, 4), PATIENCE);
    for number in 1..=4 {
        let mut wire = send(&proxy, &format!("192.0.2.{number}"), "/");
        assert_eq!(wire.response(), Some((200, "done".into())));
        eventually("it works on", || proxy.load.kept.count() == number);
    }
    reload(&proxy, &site(&place, &fpm, 1));
    thread::sleep(Duration::from_millis(50));
    assert_eq!(proxy.load.upstreams.count(), 4);
    drop(go);
    for _ in 0..4 {
        assert_eq!(ends.recv_timeout(PATIENCE), Ok(true));
    }
    proxy.assert_settles(0);
}

/// The files of the other site are there, however many visitors left before PHP was done.
#[test]
fn a_busy_pool_takes_no_files_from_another_site() {
    const PROCESSES: usize = 150;
    // The processes of the test need as many.
    assert!(pitu::open_files::raise().unwrap() > 1_024);
    let place = Place::new();
    // The real program trusts no socket in a folder where others can write, such as `/tmp`.
    let mut folder = std::env::temp_dir();
    if fs::metadata(&folder).unwrap().mode() & 0o022 != 0 {
        folder = env!("CARGO_TARGET_TMPDIR").into();
    }
    let socket = folder.join(format!("busy-{}.sock", std::process::id()));
    let (fpm, begins, go) = held_on(&socket, PROCESSES);
    let together = Arc::new(Mutex::new(None::<Arc<Barrier>>));
    let seen = Arc::clone(&together);
    let app = App::start(move |wire, _| {
        let all = seen.lock().unwrap().clone().unwrap();
        all.wait();
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let other = format!("[[sites]]\nhost = 'app.example.com'\nport = {}\n", app.port);
    let config = file("busy-pool.toml");
    write_config(&config, &(site(&place, &fpm, PROCESSES) + &other));
    let mut command = Pitu::with_few_files(&config);
    command.arg("--uploads").arg(place.0.join("uploads"));
    let pitu = Pitu::launch(&mut command, config);
    let lowered = pitu.notes.iter().find_map(|note| {
        let note = note.strip_prefix("max_connections lowered to ")?;
        note.split(':').next()?.parse().ok()
    });
    let count: usize = lowered.unwrap();
    for number in 1..=PROCESSES {
        let mut wire = Wire::open(pitu.address);
        wire.send(from(&format!("192.0.2.{number}"), "/left"));
        let begun = begins.recv_timeout(Duration::from_secs(5));
        assert!(
            begun.is_ok(),
            "{number}: {:?}, {:?}",
            wire.response(),
            pitu.notes
        );
        drop(wire);
        // Its place among the few connections is free then.
        thread::sleep(Duration::from_millis(5));
    }
    // Each of these needs a connection of its own, because none is answered before the last.
    *together.lock().unwrap() = Some(Arc::new(Barrier::new(count)));
    let mut wires: Vec<_> = (0..count).map(|_| Wire::open(pitu.address)).collect();
    for wire in &mut wires {
        wire.send(get("/").replace("example.com", "app.example.com"));
    }
    for wire in &mut wires {
        assert_eq!(wire.response().unwrap().0, 200, "of {count}");
    }
    assert!((5..30).contains(&count), "{count}");
    drop(go);
}

/// The site has a pool with eight processes now, and nobody asked those for anything.
#[test]
fn the_log_has_the_number_of_the_queue_that_refused() {
    let place = Place::new();
    let other = Fpm::page(8, "other");
    waits_in_vain(&place, &site(&place, &other, 8));
}

/// A reload took the site away while a request waited, and its number with it.
#[test]
fn the_log_has_the_number_of_a_site_that_is_gone() {
    let place = Place::new();
    let other = Fpm::page(1, "other");
    waits_in_vain(&place, &elsewhere(&place, &other));
}

/// A request waits at the only process of a pool until the end, and a reload with `config`
/// comes meanwhile.
fn waits_in_vain(place: &Place, config: &str) {
    let (fpm, begins, go) = held(1);
    let proxy = Proxy::serve(&site(place, &fpm, 1), PATIENCE);
    let mut first = send(&proxy, "192.0.2.1", "/first");
    next(&begins);
    let mut late = send(&proxy, "192.0.2.1", "/late");
    all_wait(&proxy, 2);
    reload(&proxy, config);
    assert_eq!(late.response().unwrap().0, 503);
    proxy.assert_log(&[LATE]);
    drop(go);
    assert_eq!(first.response().unwrap().0, 200);
}

/// They all ran before one of them was dropped, so nothing could hold them back.
#[test]
fn requests_that_are_dropped_together_hold_back_only_the_next_ones() {
    let place = Place::new();
    let (fpm, begins, go) = held(4);
    let proxy = Proxy::serve(&site(&place, &fpm, 4), PATIENCE);
    let wires: Vec<_> = (0..4)
        .map(|_| send(&proxy, "203.0.113.7", "/slow"))
        .collect();
    for _ in 0..4 {
        assert_eq!(next(&begins), "/slow");
    }
    drop(wires);
    eventually("they left", || proxy.load.requests.count() == 0);
    let mut again = send(&proxy, "203.0.113.7", "/again");
    all_wait(&proxy, 1);
    let mut other = send(&proxy, "203.0.113.8", "/other");
    assert_quiet(&begins);
    go.send(()).unwrap();
    assert_eq!(next(&begins), "/other");
    drop(go);
    assert_eq!(other.response().unwrap().0, 200);
    assert_eq!(again.response().unwrap().0, 200);
}
