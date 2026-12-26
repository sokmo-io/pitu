//! Large bodies for PHP, which wait on the disk until all of them is there.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use crate::command::{BINARY, Pitu};
use crate::fpm::{Asked, Fpm, socket};
use crate::frames::{CANCEL, Http2, RESET, fields};
use crate::php::{Place, behind, config, echo, post};
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, Wire, eventually, file, get, header, status};

/// More than fits into the memory for one body.
const LARGE: usize = 300_000;
/// What always stays free on the disk.
const KEPT: u64 = 1 << 30;
const FULL: &str = "Site example.com: the disk has no room for a large body. All of them may take \
                    half of what is free, one visitor a quarter, and about 1 GiB stays free (503)";
const OF_VISITOR: &str = "Site example.com: one visitor has several large bodies on the disk, and \
                          all of them may take a quarter of what is free (503)";
const NOT_SAVED: &str = "Site example.com: Pitu could not keep a large body on the disk, or not in \
                         time. If a line of the last start or reload names the folder for uploads, \
                         it says why (503)";

/// A text in which no part looks like another one.
fn text(size: usize) -> String {
    let numbers = (0_usize..).map(|number| format!("{number:07} "));
    let mut text: String = numbers.take(size / 8 + 1).collect();
    text.truncate(size);
    text
}

/// A difference in a long text would fill the screen.
#[track_caller]
fn assert_echo((status, text): (u16, String), body: &str) {
    assert_eq!((status, text.len()), (200, body.len()));
    let is_same = text == body;
    assert!(is_same);
}

/// What is there of all bodies, on the disk and in memory.
fn in_all(proxy: &Proxy) -> usize {
    proxy.uploads.used() + proxy.load.for_php.count()
}

/// Say whether the body is a whole [`text`], in an answer that fits into any window.
fn check(asked: &mut Asked) {
    let (body, is_whole) = asked.body();
    let is_right = is_whole && body == text(body.len()).as_bytes();
    asked.answer(format!("\r\n{is_right} {}", body.len()));
}

fn announced(size: usize) -> String {
    format!("Content-Length: {size}\r\n")
}

#[test]
fn a_large_body_arrives_whole_and_with_its_length() {
    let place = Place::new();
    let fpm = Fpm::start(2, check);
    let certificates = Certificates::new("saved");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certificates.path(), PATIENCE);
    let mut http1 = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    // Around the limit of the memory and of a part, and something larger than any window.
    for size in [65_535, 65_536, 65_537, 131_072, 131_073, 196_608, 3_000_001] {
        let body = text(size);
        let mut chunks = String::new();
        for part in body.as_bytes().chunks(50_000) {
            let part = std::str::from_utf8(part).unwrap();
            chunks.extend([&format!("{:x}\r\n", part.len()), part, "\r\n"]);
        }
        let chunked = post("Transfer-Encoding: chunked\r\n", &(chunks + "0\r\n\r\n"));
        for request in [post(&announced(size), &body), chunked] {
            assert_eq!(http1.ask(request), (200, format!("true {size}")));
            let names = fpm.seen().pop().unwrap();
            assert_eq!(names["CONTENT_LENGTH"], size.to_string());
        }
        for knows_length in [true, false] {
            let length = size.to_string();
            let mut request = fields("POST", "/form");
            if knows_length {
                request.push(("content-length", &length));
            }
            let stream = http2.start(&request);
            http2.upload(stream, &body.as_bytes()[..size - 1]);
            http2.last_part(stream, &body.as_bytes()[size - 1..]);
            let answer = http2.answer(stream);
            assert_eq!(answer.status, Some(200), "{size}");
            assert_eq!(answer.body, format!("true {size}").as_bytes());
            assert_eq!(fpm.seen().pop().unwrap()["CONTENT_LENGTH"], length);
        }
    }
    drop((http1, http2));
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

#[test]
fn a_slow_upload_holds_no_process() {
    let place = Place::new();
    let fpm = Fpm::start(1, check);
    let certificates = Certificates::new("slow-upload");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certificates.path(), PATIENCE);
    let body = text(LARGE);
    let connect = || client.connect(&proxy, "example.com").unwrap();
    let mut slow: Vec<_> = (0..5).map(|_| connect()).collect();
    for visitor in &mut slow {
        visitor.send(post(&announced(LARGE), &body[..100_000]));
    }
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.start(&fields("POST", "/form"));
    http2.upload(stream, &body.as_bytes()[..100_000]);
    // The disk has most of it, and the memory only what is no full part yet.
    eventually("the disk has them", || {
        proxy.uploads.used() >= 6 * 65_536 && in_all(&proxy) == 600_000
    });
    assert_eq!(fpm.connections(), 0);
    let mut other = connect();
    for _ in 0..20 {
        assert_eq!(other.ask(post(&announced(3), "000")), (200, "true 3".into()));
    }
    assert_eq!(fpm.connections(), 20);
    for visitor in &mut slow {
        visitor.send(&body[100_000..]);
        assert_eq!(visitor.response(), Some((200, format!("true {LARGE}"))));
    }
    http2.last_part(stream, &body.as_bytes()[100_000..110_000]);
    assert_eq!(http2.answer(stream).body, b"true 110000");
    drop((slow, http2, other));
    proxy.assert_settles(0);
}

#[test]
fn an_upload_that_breaks_off_never_starts_the_script() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let certificates = Certificates::new("breaks-off");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = config(&place.0.join("public"), &fpm.socket, "body_mib = 1");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let body = text(LARGE);
    let connect = || client.connect(&proxy, "example.com").unwrap();
    let there = |bytes: usize| eventually("it is there", || in_all(&proxy) == bytes);
    // The last byte is missing, or the end of the chunks.
    for request in [
        post(&announced(LARGE + 1), &body),
        post("Transfer-Encoding: chunked\r\n", &format!("{LARGE:x}\r\n{body}\r\n")),
    ] {
        let mut visitor = connect();
        visitor.send(request);
        there(LARGE);
        drop(visitor);
        proxy.assert_settles(0);
    }
    for cancels in [true, false] {
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.start(&fields("POST", "/form"));
        http2.upload(stream, body.as_bytes());
        there(LARGE);
        if cancels {
            http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
            eventually("the space is free", || proxy.uploads.used() == 0);
        }
        drop(http2);
        proxy.assert_settles(0);
    }
    // More than the site allows, which no length said before.
    let size = (1 << 20) + 1;
    let long = format!("{size:x}\r\n{}\r\n0\r\n\r\n", text(size));
    let mut visitor = connect();
    let _ = visitor.try_send(post("Transfer-Encoding: chunked\r\n", &long));
    assert_eq!(visitor.response().unwrap().0, 413);
    drop(visitor);
    proxy.assert_settles(0);
    assert_eq!(fpm.connections(), 0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

/// With a length, all bytes can be there before the visitor ends the request. One byte more
/// would make it malformed, and a request like that never goes on (RFC 9113, section 8.1.1).
#[test]
fn php_waits_for_the_end_of_a_request_and_not_only_for_its_bytes() {
    let place = Place::new();
    let fpm = Fpm::start(1, check);
    let certificates = Certificates::new("end-of-request");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certificates.path(), PATIENCE);
    let mut served = 0;
    for size in [5, 65_536, LARGE] {
        let (body, length) = (text(size), size.to_string());
        for end in ["end", "reset", "leave", "more"] {
            let mut http2 = Http2::open(&client, &proxy);
            let mut request = fields("POST", "/form");
            request.push(("content-length", &length));
            let stream = http2.start(&request);
            http2.upload(stream, body.as_bytes());
            eventually("all bytes are there", || in_all(&proxy) == size);
            thread::sleep(Duration::from_millis(50));
            assert_eq!(fpm.connections(), served, "{size} {end}");
            match end {
                "end" => {
                    http2.last_part(stream, b"");
                    assert_eq!(http2.answer(stream).body, format!("true {size}").as_bytes());
                    served += 1;
                }
                "reset" => http2.send(RESET, 0, stream, CANCEL.to_be_bytes()),
                "more" => http2.last_part(stream, b"x"),
                _ => {}
            }
            if end != "leave" {
                eventually("nothing stays", || in_all(&proxy) == 0);
            }
            drop(http2);
            proxy.assert_settles(0);
            assert_eq!(fpm.connections(), served, "{size} {end}");
        }
    }
}

/// The same body must not work or fail by the way in which its bytes arrive.
#[test]
fn a_body_above_the_limit_of_the_memory_always_needs_the_disk() {
    let place = Place::new();
    let fpm = Fpm::start(1, check);
    let proxy = place.serve(&fpm);
    proxy.uploads.pretend_space(KEPT);
    let body = text(65_537);
    for first in [65_537, 65_536, 1] {
        let mut visitor = proxy.connect();
        visitor.send(post(&announced(body.len()), &body[..first]));
        if first < body.len() {
            eventually("a part is there", || proxy.load.for_php.count() == first);
            visitor.send(&body[first..]);
        }
        assert_eq!(visitor.response().unwrap().0, 503, "{first}");
    }
    assert_eq!(fpm.connections(), 0);
    let mut visitor = proxy.connect();
    let answer = visitor.ask(post(&announced(65_536), &body[..65_536]));
    assert_eq!(answer, (200, "true 65536".into()));
}

/// Like a file for a visitor, it counts before Pitu looks whether there is room.
#[test]
fn a_large_body_and_unused_connections_to_applications_share_the_room() {
    let place = Place::new();
    let fpm = Fpm::start(1, check);
    let app = App::echo("");
    let config = format!(
        "[server]\nmax_connections = 1\n{}[[sites]]\nhost = 'app.example.com'\nport = {}\n",
        place.config(&fpm.socket),
        app.port
    );
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut visitor = proxy.connect();
    visitor.send("GET / HTTP/1.1\r\nHost: app.example.com\r\n\r\n");
    assert_eq!(visitor.response().unwrap().0, 200);
    eventually("it is kept", || {
        proxy.load.upstreams.count() == 1 && proxy.load.requests.count() == 0
    });
    let body = text(LARGE);
    visitor.send(post(&announced(LARGE), &body[..100_000]));
    eventually("the upload has a file", || proxy.load.files.count() == 1);
    eventually("the unused one made room", || proxy.load.upstreams.count() == 0);
    visitor.send(&body[100_000..]);
    assert_eq!(visitor.response(), Some((200, format!("true {LARGE}"))));
}

#[test]
fn a_full_disk_stops_only_large_bodies() {
    let place = Place::new();
    place.write("public/logo.txt", "logo");
    let fpm = Fpm::start(1, echo);
    let proxy = place.serve(&fpm);
    let body = text(LARGE);
    let refused = |request: String| {
        let mut visitor = proxy.connect();
        let _ = visitor.try_send(request);
        visitor.response().unwrap().0
    };
    // No room at all, none for the second part, and none for the last one.
    for space in [KEPT, KEPT + 200_000, KEPT + 590_000] {
        proxy.uploads.pretend_space(space);
        assert_eq!(refused(post(&announced(LARGE), &body)), 503, "{space}");
        let chunked = format!("{LARGE:x}\r\n{body}\r\n0\r\n\r\n");
        assert_eq!(refused(post("Transfer-Encoding: chunked\r\n", &chunked)), 503, "{space}");
        let lines = proxy.log();
        assert!(lines.iter().all(|line| line == FULL) && !lines.is_empty(), "{lines:?}");
        eventually("nothing stays", || proxy.uploads.used() == 0);
        // Everything else goes on.
        let mut other = proxy.connect();
        assert_eq!(other.ask(post(&announced(3), "abc")), (200, "abc".into()));
        assert_eq!(other.ask(get("/logo.txt")), (200, "logo".into()));
    }
    // The rest of a body that has no room is not waited for.
    proxy.uploads.pretend_space(KEPT + 500_000);
    assert_eq!(refused(post(&announced(LARGE), &body[..100_000])), 503);
    assert_eq!(fpm.connections(), 3);
    // It works again as soon as there is room.
    proxy.uploads.pretend_space(KEPT + 4 * LARGE as u64);
    assert_echo(proxy.connect().ask(post(&announced(LARGE), &body)), &body);
    proxy.assert_settles(0);
}

#[test]
fn one_visitor_leaves_room_for_the_others() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let proxy = Proxy::serve(&behind("127.0.0.1", &place, &fpm.socket, ""), PATIENCE);
    // For one visitor 200,000 bytes.
    proxy.uploads.pretend_space(KEPT + 400_000);
    let body = text(150_000);
    let send = |address: &str, sent: &str| {
        let from = format!("X-Forwarded-For: {address}\r\n{}", announced(body.len()));
        let mut visitor = proxy.connect();
        let _ = visitor.try_send(post(&from, sent));
        visitor
    };
    let greedy = send("192.0.2.1", &body[..140_000]);
    eventually("it is there", || in_all(&proxy) == 140_000);
    let more = send("192.0.2.1", &body).response();
    assert_eq!(more.unwrap().0, 503);
    proxy.assert_log(&[OF_VISITOR]);
    assert_echo(send("192.0.2.2", &body).response().unwrap(), &body);
    drop(greedy);
    eventually("the space is free", || proxy.uploads.used() == 0);
    assert_echo(send("192.0.2.1", &body).response().unwrap(), &body);
    proxy.assert_settles(0);
}

/// Keep every thread for this disk busy until the result is dropped.
fn hang(proxy: &Proxy) -> Sender<()> {
    let (open, gate) = channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    let (began, begins) = channel();
    for _ in 0..4 {
        let (began, gate) = (began.clone(), Arc::clone(&gate));
        let work = proxy.uploads.disk().go_on(move || {
            began.send(()).unwrap();
            let _ = gate.lock().unwrap().recv();
        });
        // Whoever waits for it is still there, or it would not begin.
        std::mem::forget(work.unwrap());
        begins.recv_timeout(PATIENCE).unwrap();
    }
    open
}

#[test]
fn a_disk_that_hangs_holds_up_only_large_bodies() {
    let place = Place::new();
    place.write("public/logo.txt", "logo");
    let fpm = Fpm::start(1, echo);
    let config = config(&place.0.join("public"), &fpm.socket, "stream_idle_seconds = 1");
    let proxy = Proxy::serve(&config, PATIENCE);
    let open = hang(&proxy);
    let body = text(LARGE);
    let mut large = proxy.connect();
    let start = Instant::now();
    large.send(post(&announced(LARGE), &body));
    let mut other = proxy.connect();
    assert_eq!(other.ask(post(&announced(3), "abc")), (200, "abc".into()));
    assert_eq!(other.ask(get("/logo.txt")), (200, "logo".into()));
    assert_eq!(large.response().unwrap().0, 503);
    assert!(start.elapsed() >= Duration::from_secs(1));
    proxy.assert_log(&[NOT_SAVED]);
    drop(open);
    assert_echo(proxy.connect().ask(post(&announced(LARGE), &body)), &body);
    drop((large, other));
    proxy.assert_settles(0);
}

/// PHP may answer before it has all of a body. The visitor has news all the time then, so only
/// the disk can have a limit for this.
#[test]
fn a_disk_that_hangs_after_php_began_its_answer_ends_it() {
    let place = Place::new();
    let (began, begins) = channel();
    let (go, wait) = channel::<()>();
    let (began, wait) = (Mutex::new(began), Mutex::new(wait));
    let (ended, ends) = channel();
    let ended = Mutex::new(ended);
    let fpm = Fpm::start(1, move |asked| {
        asked.part().unwrap();
        asked.say("\r\nfirst");
        began.lock().unwrap().send(()).unwrap();
        wait.lock().unwrap().recv().unwrap();
        let mut other = asked.other();
        let news = thread::spawn(move || {
            while other.say(".") {
                thread::sleep(Duration::from_millis(50));
            }
        });
        ended.lock().unwrap().send(asked.body().1).unwrap();
        news.join().unwrap();
    });
    let config = config(&place.0.join("public"), &fpm.socket, "stream_idle_seconds = 1");
    let proxy = Proxy::serve(&config, PATIENCE);
    // More than the sockets of both ends hold.
    let size = 24 << 20;
    let mut visitor = proxy.connect();
    visitor.send(post(&announced(size), &text(size)));
    assert_eq!(status(&visitor.head().unwrap()), 200);
    begins.recv_timeout(PATIENCE).unwrap();
    let open = hang(&proxy);
    go.send(()).unwrap();
    let is_whole = ends.recv_timeout(Duration::from_secs(10));
    assert_eq!(is_whole, Ok(false));
    proxy.assert_log(&[NOT_SAVED]);
    drop((open, visitor));
    proxy.assert_settles(0);
    proxy.assert_log(&[NOT_SAVED]);
}

#[test]
fn a_folder_that_cannot_be_used_is_tried_again() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let proxy = place.serve(&fpm);
    let folder = file("uploads");
    let body = text(LARGE);
    let ask = || {
        let mut visitor = proxy.connect();
        let _ = visitor.try_send(post(&announced(LARGE), &body));
        visitor.response().unwrap()
    };
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
    assert_eq!(ask().0, 503);
    proxy.assert_log(&[NOT_SAVED]);
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    assert_echo(ask(), &body);
    // Somebody cleans up too much.
    fs::remove_dir_all(&folder).unwrap();
    assert_echo(ask(), &body);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// It is sent again only while nothing of it left, and then all of it.
#[test]
fn a_large_body_waits_whole_while_php_starts_again() {
    let place = Place::new();
    let socket = socket();
    let proxy = Proxy::serve(&config(&place.0.join("public"), &socket, ""), PATIENCE);
    let body = text(LARGE);
    let mut visitor = proxy.connect();
    visitor.send(post(&announced(LARGE), &body));
    eventually("it waits", || proxy.load.waiting.count() == 1);
    assert_eq!(proxy.uploads.used(), LARGE);
    let fpm = Fpm::start_on(&socket, 1, echo);
    assert_echo(visitor.response().unwrap(), &body);
    assert_eq!(fpm.connections(), 1);
    drop(visitor);
    proxy.assert_settles(0);
}

#[test]
fn the_space_is_free_as_soon_as_php_has_the_body() {
    let place = Place::new();
    let (go, wait) = channel();
    let wait = Mutex::new(wait);
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        wait.lock().unwrap().recv().unwrap();
        asked.answer("\r\ndone");
    });
    let proxy = place.serve(&fpm);
    let mut visitor = proxy.connect();
    visitor.send(post(&announced(LARGE), &text(LARGE)));
    eventually("PHP is at work", || fpm.connections() == 1);
    eventually("PHP has it", || {
        proxy.uploads.used() + proxy.load.files.count() + proxy.load.for_php.count() == 0
    });
    go.send(()).unwrap();
    assert_eq!(visitor.response(), Some((200, "done".into())));
}

#[test]
fn a_stop_ends_an_upload_and_php_hears_nothing_of_it() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let config = place.config(&fpm.socket);
    let body = text(LARGE);
    for is_in_time in [true, false] {
        let drain = if is_in_time { PATIENCE } else { Duration::from_millis(200) };
        let proxy = Proxy::serve(&config, drain);
        let mut visitor = proxy.connect();
        visitor.send(post(&announced(LARGE), &body[..200_000]));
        eventually("a part is there", || in_all(&proxy) == 200_000);
        let stopped = proxy.stop();
        if is_in_time {
            thread::sleep(Duration::from_millis(50));
            visitor.send(&body[200_000..]);
            assert_echo(visitor.response().unwrap(), &body);
        }
        assert_eq!(stopped.join().unwrap(), usize::from(!is_in_time));
        assert_eq!(fpm.connections(), 1);
    }
}

fn launch(place: &Place, socket: &Path, uploads: &Path) -> Pitu {
    let path = place.0.join("pitu.toml");
    fs::write(&path, place.config(socket)).unwrap();
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&path).arg("--uploads").arg(uploads);
    command.args(["--listen", "127.0.0.1:0"]);
    Pitu::launch(&mut command, path)
}

/// Reload the same file. Returns what the log says until then.
fn reloaded(pitu: &mut Pitu) -> Vec<String> {
    pitu.signal("-HUP");
    let mut lines = vec![pitu.message()];
    while !lines.last().unwrap().ends_with(": reloaded") {
        lines.push(pitu.message());
    }
    lines
}

#[test]
fn a_kill_leaves_nothing_behind() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let uploads = place.0.join("uploads");
    // What a power cut can leave, and something that is not of Pitu.
    fs::create_dir(&uploads).unwrap();
    fs::set_permissions(&uploads, Permissions::from_mode(0o700)).unwrap();
    for name in ["body-1-2", "notes"] {
        fs::write(uploads.join(name), "x").unwrap();
    }
    let names = || {
        let names = fs::read_dir(&uploads).unwrap();
        names.map(|entry| entry.unwrap().file_name()).collect::<Vec<_>>()
    };
    let pitu = launch(&place, &fpm.socket, &uploads);
    assert_eq!(names(), ["notes"]);
    // More than the sockets of both ends hold, so the disk has some of it.
    let body = text(24 << 20);
    let mut visitor = Wire::open(pitu.address);
    visitor.send(post(&announced(body.len() + 1), &body));
    pitu.signal("-KILL");
    pitu.wait();
    assert_eq!(names(), ["notes"]);
}

#[test]
fn a_start_and_a_reload_say_why_no_large_body_is_taken() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let uploads = place.0.join("uploads");
    fs::create_dir(&uploads).unwrap();
    fs::set_permissions(&uploads, Permissions::from_mode(0o770)).unwrap();
    let mut pitu = launch(&place, &fpm.socket, &uploads);
    let line = format!(
        "The folder for uploads {} is not used: other users can use it. Set the mode to 0700. PHP \
         sites answer larger bodies with 503 until this is solved",
        uploads.display()
    );
    let has_line = |text: &String| text.ends_with(&line);
    assert!(pitu.notes.iter().any(has_line), "{:?}", pitu.notes);
    let lines = reloaded(&mut pitu);
    assert!(lines.iter().any(has_line), "{lines:?}");
    let body = text(LARGE);
    let ask = || {
        let mut visitor = Wire::open(pitu.address);
        let _ = visitor.try_send(post(&announced(LARGE), &body));
        visitor.response().unwrap().0
    };
    assert_eq!(ask(), 503);
    fs::set_permissions(&uploads, Permissions::from_mode(0o700)).unwrap();
    let lines = reloaded(&mut pitu);
    assert!(lines[0].ends_with(NOT_SAVED), "{lines:?}");
    assert!(!lines.iter().any(has_line), "{lines:?}");
    // The disk takes it now. The socket is below a folder where everybody may write, which only
    // the server inside of a test accepts.
    let mut visitor = Wire::open(pitu.address);
    visitor.send(post(&announced(LARGE), &body));
    assert_eq!(visitor.response().unwrap().0, 502);
}

/// Whoever waits for this word sends the body only after it, however large it is.
#[test]
fn a_visitor_who_waits_for_a_word_gets_it() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let proxy = place.serve(&fpm);
    let body = text(LARGE);
    let mut visitor = proxy.connect();
    visitor.send(post(&(announced(LARGE) + "Expect: 100-continue\r\n"), ""));
    assert_eq!(status(&visitor.head().unwrap()), 100);
    visitor.send(&body);
    let head = visitor.head().unwrap();
    assert_eq!((status(&head), header(&head, "content-length")), (200, None));
    let echoed = String::from_utf8(visitor.body(&head).unwrap()).unwrap();
    assert_echo((200, echoed), &body);
}
