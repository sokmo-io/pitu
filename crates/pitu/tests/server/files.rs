//! Files from the public folder: which requests they answer, and what stays with the
//! application.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use crate::frames::{Http2, fields};
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, Socket, Wire, eventually, file, free_port, get, header, site, status,
    write_config,
};

/// More than the sockets of both ends hold, on any system.
const LARGE: usize = 24 << 20;

/// The folder of one site, which is empty when a test begins.
struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        let place = file("site");
        let _ = fs::remove_dir_all(&place);
        fs::create_dir_all(place.join("public")).unwrap();
        Self(place)
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self, port: u16) -> String {
        site(port, "") + &key("public", &self.0.join("public"))
    }
}

/// A setting with a folder.
fn key(name: &str, folder: &Path) -> String {
    format!("{name} = '{}'\n", folder.display())
}

/// A text in which no two places look the same.
fn text(length: usize) -> Vec<u8> {
    let numbers = (0_u32..).flat_map(u32::to_be_bytes);
    numbers.take(length).collect()
}

fn request(line: &str, headers: &str) -> String {
    format!("{line} HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n")
}

fn ask<S: Socket>(wire: &mut Wire<S>, line: &str, headers: &str) -> (String, Vec<u8>) {
    wire.send(request(line, headers));
    let head = wire.head().unwrap();
    let is_empty = line.starts_with("HEAD") || status(&head) == 304;
    let body = if is_empty {
        Vec::new()
    } else {
        wire.body(&head).unwrap()
    };
    (head, body)
}

#[test]
fn files_are_served_while_the_application_is_stopped() {
    let place = Place::new();
    let large = text(300_000);
    place.write("public/app.css", "body {}");
    place.write("public/empty.txt", "");
    place.write("public/build/assets/app-BkX3f9aZ.js", &large);
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut client = proxy.connect();

    let (head, body) = ask(&mut client, "GET /app.css?v=1", "");
    assert_eq!((status(&head), &*body), (200, &b"body {}"[..]));
    assert_eq!(
        header(&head, "content-type"),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(header(&head, "content-length"), Some("7"));
    assert_eq!(header(&head, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header(&head, "cache-control"), None);
    assert!(header(&head, "date").is_some(), "{head}");
    let tag = header(&head, "etag").unwrap().to_owned();
    let date = header(&head, "last-modified").unwrap().to_owned();

    let (head, body) = ask(&mut client, "GET /empty.txt", "");
    assert_eq!((status(&head), body.len()), (200, 0));
    let (head, body) = ask(&mut client, "GET /build/assets/app-BkX3f9aZ.js", "");
    assert_eq!(status(&head), 200);
    assert!(body == large);
    let kept = header(&head, "cache-control").unwrap();
    assert!(kept.contains("immutable"), "{head}");

    // All of them on the same connection, so nothing is left over after any.
    for name in ["/app.css", "/build/assets/app-BkX3f9aZ.js"] {
        let length = if name == "/app.css" { "7" } else { "300000" };
        let (head, _) = ask(&mut client, &format!("HEAD {name}"), "");
        assert_eq!(status(&head), 200);
        assert_eq!(header(&head, "content-length"), Some(length));
    }
    for headers in [
        format!("If-None-Match: {tag}\r\n"),
        format!("If-Modified-Since: {date}\r\n"),
    ] {
        let (head, _) = ask(&mut client, "GET /app.css", &headers);
        assert_eq!(status(&head), 304, "{headers}");
        assert_eq!(header(&head, "etag"), Some(&*tag));
        assert_eq!(header(&head, "content-type"), None);
    }
    for (range, start, end) in [
        ("bytes=0-0", 0, 1),
        ("bytes=65530-65545", 65_530, 65_546),
        ("bytes=70000-", 70_000, 300_000),
        ("bytes=-200000", 100_000, 300_000),
    ] {
        let line = "GET /build/assets/app-BkX3f9aZ.js";
        let (head, body) = ask(&mut client, line, &format!("Range: {range}\r\n"));
        assert_eq!(status(&head), 206, "{range}");
        let expected = format!("bytes {start}-{}/300000", end - 1);
        assert_eq!(header(&head, "content-range"), Some(&*expected));
        assert!(body == large[start..end], "{range}");
    }
    let (head, _) = ask(&mut client, "GET /app.css", "Range: bytes=7-\r\n");
    assert_eq!(status(&head), 416);
    assert_eq!(header(&head, "content-range"), Some("bytes */7"));
    let (head, _) = ask(&mut client, "GET /app.css", "If-Match: \"other\"\r\n");
    assert_eq!(status(&head), 412);
    assert_eq!(ask(&mut client, "GET /app.css", "").1, b"body {}");
    drop(client);
    proxy.assert_settles(0);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

// Even with the list off, the file on disk must never answer a PHP request.
fn forwarding_php_paths(config: String) -> Proxy {
    Proxy::serve(&(config + "sensitive_paths = false\n"), PATIENCE)
}

/// An application can make such files itself, and then it knows what a condition means.
#[test]
fn the_application_gets_a_request_without_a_file_as_if_pitu_had_no_folder() {
    let place = Place::new();
    place.write("public/index.php", "<?php secret();");
    // With `.env`, the whole folder would be refused.
    place.write("public/.hidden.txt", "SECRET=1");
    place.write("public/robots.txt", "all");
    place.write("secret.txt", "secret");
    place.write("outside/a.txt", "secret");
    fs::create_dir(place.0.join("public/folder.d")).unwrap();
    symlink("../secret.txt", place.0.join("public/link.txt")).unwrap();
    symlink("../outside", place.0.join("public/storage")).unwrap();
    let app = App::start(|wire, head| {
        let Ok(body) = wire.body(head) else {
            return false;
        };
        if header(head, "if-none-match").is_some() {
            wire.send("HTTP/1.1 304 Not Modified\r\nETag: \"app\"\r\n\r\n");
        } else if header(head, "range").is_some() {
            wire.send(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/9\r\n\
                 Content-Length: 4\r\n\r\npart",
            );
        } else if head.starts_with("HEAD") {
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n");
        } else {
            let length = 3 + body.len();
            wire.send(format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\napp"
            ));
            wire.send(body);
        }
        true
    });
    let [with, without] = [place.config(app.port), site(app.port, "")].map(forwarding_php_paths);
    // Otherwise this test would compare the application with itself.
    assert_eq!(with.connect().ask(get("/robots.txt")).1, "all");
    let conditions = "Range: bytes=0-3\r\nIf-Range: \"app\"\r\nAccept-Encoding: br, gzip\r\n";
    let copy = "If-None-Match: W/\"app\", \"old\"\r\nIf-Modified-Since: yesterday\r\n\
                Range: bytes=0-3,5-6\r\n";
    let mut asked = 0;
    for (line, headers) in [
        ("GET /", ""),
        ("GET /sitemap.xml", ""),
        ("GET /sitemap.xml?page=2&a=%2F", conditions),
        ("GET /sitemap.xml", copy),
        ("GET /invoices/12.pdf", conditions),
        ("GET /invoices/12.pdf", copy),
        ("HEAD /invoices/12.pdf", ""),
        ("GET /index.php", ""),
        ("GET /index%2ephp", conditions),
        ("GET /.hidden.txt", ""),
        ("GET /%2ehidden.txt", ""),
        ("GET /link.txt", ""),
        ("GET /storage/a.txt", copy),
        ("GET /folder.d", ""),
        ("GET /folder.d/", ""),
        ("GET //robots.txt", ""),
        ("GET /robots.txt/", ""),
        // Nothing can be below a file.
        ("GET /robots.txt/x", ""),
        ("GET /robots.txt/a.css", copy),
        ("GET /a/../robots.txt", ""),
        ("GET /%2e%2e/secret.txt", ""),
        ("GET /..%2fsecret.txt", ""),
        ("GET /robots.txt%00", ""),
        ("GET /robots.txt%", ""),
        // There is a file, but this is not a question for it.
        ("POST /robots.txt", "Content-Length: 0\r\n"),
        ("DELETE /robots.txt", ""),
        ("OPTIONS /robots.txt", ""),
    ] {
        let answers = [&with, &without].map(|proxy| {
            let (head, body) = ask(&mut proxy.connect(), line, headers);
            let port = proxy.address.port().to_string();
            asked += 1;
            let heads = app.heads();
            assert_eq!(heads.len(), asked, "{line} did not reach the application");
            let seen = heads[asked - 1].replace(&port, "PORT");
            let head = head.lines().filter(|line| !line.starts_with("date:"));
            (seen, head.collect::<Vec<_>>().join("\n"), body)
        });
        assert_eq!(answers[0], answers[1], "{line}");
        assert!(answers[0].0.starts_with(line), "{line}: {}", answers[0].0);
        for header in headers.lines() {
            let name = header.split(':').next().unwrap().to_lowercase();
            let seen = answers[0].0.to_lowercase();
            assert!(seen.contains(&header.to_lowercase()), "{name}: {seen}");
        }
    }
    // A body belongs to somebody who reads it.
    let upload = "Content-Length: 4\r\n\r\nbody";
    let mut client = with.connect();
    client.send(format!(
        "GET /robots.txt HTTP/1.1\r\nHost: example.com\r\n{upload}"
    ));
    assert_eq!(client.response(), Some((200, "appbody".into())));
    assert_eq!(client.ask(get("/robots.txt")), (200, "all".into()));
    assert!(with.log().is_empty(), "{:?}", with.log());
}

#[test]
fn the_first_page_always_comes_from_the_application() {
    let place = Place::new();
    for name in ["index.html", "index.php", "a.txt"] {
        place.write(&format!("public/{name}"), "file");
    }
    let app = App::echo("app");
    let proxy = Proxy::serve(&place.config(app.port), PATIENCE);
    let mut client = proxy.connect();
    for path in ["/", "/?page=2", "/?file=/a.txt", "//", "/%2f"] {
        assert_eq!(client.ask(get(path)), (200, "app".into()), "{path}");
    }
    assert_eq!(client.ask(get("/a.txt")), (200, "file".into()));
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

#[test]
fn an_ordinary_refusal_or_redirect_precedes_file_conditions() {
    let place = Place::new();
    place.write("public/private/app.css", "body {}");
    let config = place.config(free_port()) + "[[sites.paths]]\nprefix='/private'\nblock=true\n";
    let proxy = Proxy::serve(&config, PATIENCE);
    for (host, expected) in [("example.com", 404), ("www.example.com", 308)] {
        for condition in ["If-None-Match: *", "If-Match: \"other\""] {
            let mut client = proxy.connect();
            client.send(format!(
                "GET /private/app.css HTTP/1.1\r\nHost: {host}\r\n{condition}\r\nRange: bytes=8-\r\n\r\n"
            ));
            let head = client.head().unwrap();
            assert_eq!(status(&head), expected);
            assert_eq!(header(&head, "etag"), None);
            assert_eq!(header(&head, "content-range"), None);
        }
    }
}

#[test]
fn a_file_range_keeps_the_metadata_of_a_full_get() {
    let place = Place::new();
    let path = "/build/assets/app-BkX3f9aZ.css";
    let data = text(512);
    place.write(&format!("public{path}"), &data);
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut client = proxy.connect();
    let line = format!("GET {path}");
    let (whole, body) = ask(&mut client, &line, "");
    assert_eq!(status(&whole), 200);
    assert_eq!(body, data);
    let tag = header(&whole, "etag").unwrap();
    for condition in [String::new(), format!("If-Range: {tag}\r\n")] {
        let fields = format!("Accept-Encoding: gzip\r\nRange: bytes=511-\r\n{condition}");
        let (part, body) = ask(&mut client, &line, &fields);
        assert_eq!(status(&part), 206);
        assert_eq!(body, data[511..]);
        assert_eq!(header(&part, "content-length"), Some("1"));
        assert_eq!(header(&part, "content-range"), Some("bytes 511-511/512"));
        assert_eq!(header(&part, "content-encoding"), None);
        assert!(header(&part, "date").is_some());
        for name in [
            "etag",
            "last-modified",
            "cache-control",
            "content-type",
            "vary",
        ] {
            assert_eq!(
                header(&part, name),
                Some(header(&whole, name).unwrap()),
                "{name}"
            );
        }
    }
}

/// Pitu reads up to 64 KiB at once, and 16 KiB for the first part over HTTP/2.
#[test]
fn a_range_has_all_its_bytes_where_two_reads_meet() {
    const PART: usize = 64 << 10;
    let place = Place::new();
    let film = text(3 * PART + 5);
    place.write("public/film.mp4", &film);
    let certificates = Certificates::new("ranges");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(&place.config(free_port()), certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1 << 30)]);
    http2.allow(0, 1 << 30);
    for start in [0, 1, PART - 1, PART] {
        for size in [
            1,
            PART / 4,
            PART / 4 + 1,
            PART - 1,
            PART,
            PART + 1,
            2 * PART,
            2 * PART + 1,
        ] {
            let range = format!("bytes={start}-{}", start + size - 1);
            let expected = &film[start..start + size];
            wire.send(request("GET /film.mp4", &format!("Range: {range}\r\n")));
            let head = wire.head().unwrap();
            assert_eq!(status(&head), 206, "{range}");
            assert_eq!(header(&head, "content-length"), Some(&*size.to_string()));
            assert!(wire.body(&head).unwrap() == expected, "{range}");

            let mut asked = fields("GET", "/film.mp4");
            asked.push(("range", &range));
            let stream = http2.get(&asked);
            let answer = http2.answer(stream);
            assert_eq!((answer.status, answer.ended), (Some(206), true), "{range}");
            assert!(answer.body == expected, "{range}");
        }
    }
    drop((wire, http2));
    proxy.assert_settles(0);
}

#[test]
fn a_visitor_who_takes_a_file_in_small_pieces_gets_all_of_it() {
    const STEP: u32 = 10_007;
    let place = Place::new();
    let film = text(LARGE);
    let short = &film[..300_000];
    place.write("public/film.mp4", &film);
    place.write("public/short.mp4", short);
    let certificates = Certificates::new("pieces");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(&place.config(free_port()), certificates.path(), PATIENCE);

    // The sockets are full long before the end, so many writes take only a part.
    let mut plain = client.connect(&proxy, "example.com").unwrap();
    plain.send(get("/film.mp4"));
    let head = plain.head().unwrap();
    let mut taken = Vec::new();
    while taken.len() < film.len() {
        if taken.len() < 50 * 70_001 {
            std::thread::sleep(Duration::from_millis(5));
        }
        taken.extend(plain.exactly(70_001.min(film.len() - taken.len())).unwrap());
    }
    assert_eq!(header(&head, "content-length"), Some(&*LARGE.to_string()));
    assert!(taken == film);

    // Over HTTP/2, the visitor says how much comes next.
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/short.mp4"));
    let mut allowed = 65_535;
    loop {
        let wanted = short.len().min(allowed);
        while http2
            .answers
            .get(&stream)
            .map_or(0, |answer| answer.body.len())
            < wanted
        {
            http2.frame().unwrap();
        }
        if wanted == short.len() {
            break;
        }
        http2.allow(stream, STEP);
        http2.allow(0, STEP);
        allowed += usize::try_from(STEP).unwrap();
    }
    let answer = http2.answer(stream);
    assert_eq!((answer.status, answer.ended), (Some(200), true));
    assert!(answer.body == short);
    drop((plain, http2));
    proxy.assert_settles(0);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

#[test]
fn uploads_come_from_the_storage_folder_and_not_through_the_link() {
    let place = Place::new();
    place.write("files/photo", "photo");
    place.write("files/page.html", "<script>");
    place.write("elsewhere/photo", "secret");
    symlink("../elsewhere", place.0.join("public/storage")).unwrap();
    let storage = key("storage", &place.0.join("files"));
    let app = App::echo("app");
    let proxy = Proxy::serve(&(place.config(app.port) + &storage), PATIENCE);
    let mut client = proxy.connect();
    let (head, body) = ask(&mut client, "GET /storage/photo", "");
    assert_eq!(body, b"photo");
    // Nobody knows what it is, so no browser may guess.
    let kind = header(&head, "content-type");
    assert_eq!(kind, Some("application/octet-stream"));
    assert_eq!(header(&head, "x-content-type-options"), Some("nosniff"));
    assert_eq!(client.ask(get("/storage/page.html")).1, "<script>");
    for path in ["/storage/none.png", "/storage", "/storage/"] {
        assert_eq!(client.ask(get(path)).1, "app", "{path}");
    }
}

#[test]
fn without_a_storage_folder_the_application_gets_every_request_for_uploads() {
    let place = Place::new();
    // A folder, and not the link that Laravel makes.
    place.write("public/storage/photo.jpg", "file");
    place.write("public/storage/photo", "file");
    place.write("public/storages/photo.jpg", "file");
    let app = App::echo("app");
    let proxy = Proxy::serve(&place.config(app.port), PATIENCE);
    let mut client = proxy.connect();
    for path in [
        "/storage/photo.jpg",
        "/%73torage/photo.jpg",
        "/storage/photo",
        "/storage/",
    ] {
        assert_eq!(client.ask(get(path)), (200, "app".into()), "{path}");
    }
    assert_eq!(client.ask(get("/storages/photo.jpg")).1, "file");
}

/// The application answers as if nobody had asked for a WebSocket, so both clients can ask it.
#[test]
fn a_websocket_goes_to_the_application_also_where_a_file_has_its_name() {
    let place = Place::new();
    place.write("public/live.json", "{}");
    let app = App::echo("app");
    let proxy = Proxy::serve(&place.config(app.port), PATIENCE);
    let handshake = "Connection: keep-alive, Upgrade\r\nUpgrade: websocket\r\n\
                     Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    let mut client = proxy.connect();
    client.send(request("GET /live.json", handshake));
    assert_eq!(client.response(), Some((200, "app".into())));
    let heads = app.heads();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].starts_with("GET /live.json "), "{}", heads[0]);
    // An offer that nobody has to take is no WebSocket.
    let offer = "Connection: Upgrade\r\nUpgrade: h2c\r\n";
    let (_, body) = ask(&mut proxy.connect(), "GET /live.json", offer);
    assert_eq!(body, b"{}");
}

/// Both engines have to decide in the same way before the end of the stream is there.
#[test]
fn a_request_that_says_that_it_is_empty_gets_a_file_before_its_end() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    let app = App::echo("app");
    let certificates = Certificates::new("empty");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(&place.config(app.port), certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let mut asked = fields("GET", "/app.css");
    // Without its length, a body can still come.
    let open = http2.start(&asked);
    asked.push(("content-length", "0"));
    let empty = http2.start(&asked);
    assert_eq!(http2.answer(empty).body, b"body {}");
    http2.send(0, 1, open, []);
    assert_eq!(http2.answer(open).body, b"app");
    // The connection still works.
    let stream = http2.get(&fields("GET", "/app.css"));
    assert_eq!(http2.answer(stream).body, b"body {}");
}

#[test]
fn an_answer_to_head_never_has_a_body() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    let certificates = Certificates::new("head");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(&place.config(free_port()), certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    let mut http2 = Http2::open(&client, &proxy);
    for (name, value, expected, length) in [
        ("if-match", "\"old\"", 412, "24"),
        // A range is for GET only.
        ("range", "bytes=100-", 200, "7"),
        ("accept", "*/*", 200, "7"),
    ] {
        // What GET says is the same, and shows that there is something to leave out.
        let headers = format!("{name}: {value}\r\n");
        let (head, _) = ask(&mut wire, "HEAD /app.css", &headers);
        assert_eq!(status(&head), expected, "{name}");
        assert_eq!(header(&head, "content-length"), Some(length), "{name}");
        let mut asked = fields("HEAD", "/app.css");
        asked.push((name, value));
        let stream = http2.get(&asked);
        let answer = http2.answer(stream);
        assert_eq!(
            (answer.status, answer.ended),
            (Some(expected), true),
            "{name}"
        );
        assert_eq!(answer.body, b"", "{name}");
    }
    // The next answer begins where the last one ended.
    assert_eq!(ask(&mut wire, "GET /app.css", "").1, b"body {}");

    // Every answer of Pitu itself, and not only one about a file.
    let stream = http2.get(&fields("HEAD", "/orders"));
    let answer = http2.answer(stream);
    assert_eq!((answer.status, answer.body.len()), (Some(502), 0));
}

/// Two releases, and a link to the first of them.
fn releases(place: &Place, content: &[u8]) -> PathBuf {
    place.write("releases/1/public/film.mp4", content);
    place.write("releases/1/public/version.txt", "one");
    place.write("releases/2/public/film.mp4", "short");
    place.write("releases/2/public/version.txt", "two");
    let current = place.0.join("current");
    symlink("releases/1", &current).unwrap();
    current
}

fn point(current: &Path, release: &str) {
    let next = current.with_extension("next");
    symlink(release, &next).unwrap();
    fs::rename(next, current).unwrap();
}

#[test]
fn an_open_connection_gets_the_page_and_files_of_the_same_release() {
    let place = Place::new();
    let current = releases(&place, b"");
    let old = App::echo("old page");
    let new = App::echo("new page");
    let config = |port| site(port, "") + &key("public", &current.join("public"));
    let proxy = Proxy::serve(&config(old.port), PATIENCE);
    let mut client = proxy.connect();
    let mut check = |page: &str, version: &str| {
        assert_eq!(client.ask(get("/")), (200, page.into()));
        assert_eq!(client.ask(get("/version.txt")), (200, version.into()));
    };
    check("old page", "one");

    point(&current, "missing");
    let path = file("release.toml");
    write_config(&path, &config(new.port));
    proxy.live.reload(&path).unwrap();
    check("old page", "one");
    point(&current, "releases/2");
    check("old page", "one");
    proxy.live.reload(&path).unwrap();
    check("new page", "two");
}

#[test]
fn an_answer_that_began_before_a_reload_comes_from_the_old_release_to_the_end() {
    let place = Place::new();
    let film = text(LARGE);
    let current = releases(&place, &film);
    let app = App::echo("app");
    let config = site(app.port, "") + &key("public", &current.join("public"));
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut slow = proxy.connect();
    slow.send(get("/film.mp4"));
    let head = slow.head().unwrap();
    assert_eq!(header(&head, "content-length"), Some(&*LARGE.to_string()));
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/version.txt")).1, "one");

    // Only the reload is the switch.
    point(&current, "releases/2");
    assert_eq!(client.ask(get("/version.txt")).1, "one");
    let path = file("next.toml");
    write_config(&path, &config);
    proxy.live.reload(&path).unwrap();
    assert_eq!(client.ask(get("/version.txt")).1, "two");
    assert_eq!(client.ask(get("/film.mp4")).1, "short");
    fs::remove_dir_all(place.0.join("releases/1")).unwrap();

    // Most of it was not even read then.
    assert_eq!(proxy.load.files.count(), 1);
    assert!(slow.body(&head).unwrap() == film);
    drop((slow, client));
    proxy.assert_settles(2);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

#[test]
fn a_release_that_is_gone_leaves_everything_to_the_application() {
    let place = Place::new();
    let current = releases(&place, b"");
    let app = App::echo("app");
    let config = site(app.port, "") + &key("public", &current.join("public"));
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/version.txt")).1, "one");
    // A deploy that forgot to reload Pitu.
    point(&current, "releases/2");
    fs::remove_dir_all(place.0.join("releases/1")).unwrap();
    assert_eq!(client.ask(get("/version.txt")).1, "app");
}

#[test]
fn a_file_that_becomes_shorter_never_looks_complete() {
    let place = Place::new();
    place.write("public/film.mp4", text(LARGE));
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/film.mp4"));
    let head = client.head().unwrap();
    assert_eq!(status(&head), 200);
    let path = place.0.join("public/film.mp4");
    let film = File::options().write(true).open(path).unwrap();
    film.set_len(1_000_000).unwrap();
    let error = client.body(&head).unwrap_err();
    let is_cut = [
        io::ErrorKind::UnexpectedEof,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::BrokenPipe,
    ];
    assert!(is_cut.contains(&error.kind()), "{error}");
    proxy.assert_log(&[
        "Site example.com: a file of the public folder changed or could not be read any more \
         while it was sent",
    ]);
    proxy.assert_settles(0);
}

/// The storage of Laravel writes into the same file.
#[test]
fn a_file_that_is_written_over_never_looks_complete() {
    let place = Place::new();
    let film = text(LARGE);
    place.write("public/film.mp4", &film);
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/film.mp4"));
    let head = client.head().unwrap();
    assert_eq!(status(&head), 200);
    let other: Vec<_> = film.iter().map(|byte| !byte).collect();
    place.write("public/film.mp4", &other);
    assert!(client.body(&head).is_err());
    proxy.assert_log(&[
        "Site example.com: a file of the public folder changed or could not be read any more \
         while it was sent",
    ]);
    assert!(ask(&mut proxy.connect(), "GET /film.mp4", "").1 == other);
}

#[test]
fn a_visitor_who_leaves_gives_the_file_back() {
    let place = Place::new();
    place.write("public/film.mp4", text(LARGE));
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut clients: Vec<_> = (0..5).map(|_| proxy.connect()).collect();
    for client in &mut clients {
        client.send(get("/film.mp4"));
        assert_eq!(status(&client.head().unwrap()), 200);
    }
    assert_eq!(proxy.load.files.count(), 5);
    drop(clients);
    proxy.assert_settles(0);
    assert!(proxy.log().is_empty(), "{:?}", proxy.log());
}

#[test]
fn files_and_unused_connections_to_applications_share_the_room() {
    let place = Place::new();
    place.write("public/film.mp4", text(LARGE));
    let (release, released) = channel();
    let released = Mutex::new(released);
    let app = App::start(move |wire, _| {
        // All three at the same time, so that each needs a connection of its own.
        if released.lock().unwrap().recv_timeout(PATIENCE).is_err() {
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    let config = format!("[server]\nmax_connections = 3\n{}", place.config(app.port));
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut clients: Vec<_> = (0..3).map(|_| proxy.connect()).collect();
    for client in &mut clients {
        client.send(get("/orders"));
    }
    eventually("all three requests reached the application", || {
        app.heads().len() == 3
    });
    assert_eq!(app.connections(), 3);
    for _ in &clients {
        release.send(()).unwrap();
    }
    for client in &mut clients {
        assert_eq!(client.response().unwrap().0, 200);
    }
    assert_eq!(proxy.load.upstreams.count(), 3);
    for (index, client) in clients.iter_mut().enumerate() {
        client.send(get("/film.mp4"));
        assert_eq!(status(&client.head().unwrap()), 200);
        assert_eq!(proxy.load.files.count(), index + 1);
        eventually("an unused connection makes room", || {
            proxy.load.upstreams.count() + proxy.load.files.count() <= 3
        });
    }
}

/// Keep every thread for the disk busy until the result is dropped.
fn hang(proxy: &Proxy) -> Sender<()> {
    let (release, released) = channel::<()>();
    let released = std::sync::Arc::new(std::sync::Mutex::new(released));
    let (began, begins) = channel();
    for _ in 0..4 {
        let (began, released) = (began.clone(), std::sync::Arc::clone(&released));
        let held = proxy.disk.go_on(move || {
            began.send(()).unwrap();
            let _ = released.lock().unwrap().recv();
        });
        // Whoever waits for it is still there, or it would not begin.
        std::mem::forget(held.unwrap());
        begins.recv_timeout(PATIENCE).unwrap();
    }
    release
}

#[test]
fn a_disk_that_hangs_holds_up_no_request_for_the_application() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    let app = App::echo("app");
    let proxy = Proxy::serve(&place.config(app.port), PATIENCE);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/app.css")).1, "body {}");
    let release = hang(&proxy);

    let mut waits = proxy.connect();
    let start = Instant::now();
    waits.send(get("/app.css"));
    // On both cores, while the other request waits.
    let mut others = [client, proxy.connect(), proxy.connect()];
    for number in 0..300 {
        let answer = others[number % 3].ask(get("/orders/5"));
        assert_eq!(answer, (200, "app".into()));
    }
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    // Nobody waits for the disk for ever.
    assert_eq!(waits.response(), Some((200, "app".into())));
    assert!(start.elapsed() >= Duration::from_secs(4));
    let expected = format!(
        "Site example.com: the disk did not find a file of the public folder in time, so the \
         application on port {} got the request",
        app.port
    );
    proxy.assert_log(&[expected]);

    // The end waits for neither of them.
    drop((waits, others));
    let start = Instant::now();
    assert_eq!(proxy.stop().join().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_secs(5));
    drop(release);
}

#[test]
fn a_visitor_who_leaves_gives_everything_back_while_the_disk_hangs() {
    let place = Place::new();
    place.write("public/film.mp4", text(LARGE));
    place.write("public/app.css", "body {}");
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let mut slow = proxy.connect();
    slow.send(get("/film.mp4"));
    assert_eq!(status(&slow.head().unwrap()), 200);
    let release = hang(&proxy);
    let mut waits = proxy.connect();
    waits.send(get("/app.css"));
    // The disk can stop before another part of the film reaches the visitor.
    eventually("both requests hold a file place", || {
        proxy.load.files.count() == 2 && proxy.load.requests.count() == 2
    });
    drop((slow, waits));
    proxy.assert_settles(0);
    drop(release);
}

#[test]
fn a_disk_that_comes_back_serves_files_again() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    let proxy = Proxy::serve(&place.config(free_port()), PATIENCE);
    let release = hang(&proxy);
    let mut client = proxy.connect();
    client.send(get("/app.css"));
    eventually("the request waits", || proxy.load.files.count() == 1);
    drop(release);
    assert_eq!(client.response(), Some((200, "body {}".into())));
}

#[test]
fn a_file_without_the_right_to_read_it_goes_to_the_application_and_into_the_log() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    place.write("public/a.txt", "a");
    let path = place.0.join("public/a.txt");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // The administrator may read everything.
    if File::open(&path).is_ok() {
        return;
    }
    let app = App::echo("app");
    let proxy = Proxy::serve(&place.config(app.port), PATIENCE);
    assert_eq!(proxy.connect().ask(get("/a.txt")).1, "app");
    let expected = format!(
        "Site example.com: Pitu has no right to read a file of the public folder, so the \
         application on port {} got the request",
        app.port
    );
    proxy.assert_log(&[expected]);
}

#[test]
fn many_files_come_at_once_over_http2() {
    let place = Place::new();
    let large = text(500_000);
    for number in 0..20 {
        place.write(&format!("public/{number}.bin"), &large[number..]);
        place.write(&format!("public/{number}.txt"), number.to_string());
    }
    let certificates = Certificates::new("files");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let config = place.config(free_port());
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    // Room for everything at once, for each answer and for all of them.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 1 << 30)]);
    http2.allow(0, 1 << 30);
    let asked: Vec<_> = (0..20)
        .map(|number| {
            let large = http2.get(&fields("GET", &format!("/{number}.bin")));
            (
                number,
                large,
                http2.get(&fields("GET", &format!("/{number}.txt"))),
            )
        })
        .collect();
    for (number, of_large, of_small) in asked {
        let answer = http2.answer(of_small);
        assert_eq!(answer.status, Some(200));
        assert_eq!(answer.body, number.to_string().as_bytes());
        let answer = http2.answer(of_large);
        assert_eq!((answer.status, answer.ended), (Some(200), true));
        assert!(answer.body == large[number..], "{number}");
    }
    let mut head = fields("HEAD", "/1.bin");
    head.push(("range", "bytes=0-1"));
    let stream = http2.get(&head);
    let answer = http2.answer(stream);
    assert_eq!((answer.status, answer.body.len()), (Some(200), 0));
    let mut part = fields("GET", "/1.bin");
    part.push(("range", "bytes=100000-299999"));
    let stream = http2.get(&part);
    let answer = http2.answer(stream);
    assert_eq!(answer.status, Some(206));
    assert!(answer.body == large[100_001..300_001]);
    drop(http2);
    proxy.assert_settles(0);
}

#[test]
fn a_precompressed_build_file_keeps_the_original_cache_policy_on_both_protocols() {
    let place = Place::new();
    let path = "/build/assets/app-BkX3f9aZ.css";
    let data = text(40_000);
    place.write(&format!("public{path}"), text(100_000));
    place.write(&format!("public{path}.br"), &data);
    // Pitu leaves a copy alone until two seconds after its last change.
    std::thread::sleep(Duration::from_millis(2_100));
    let certificates = Certificates::new("siblings");
    let client = certificates.issue("example.com", &["example.com", "www.example.com"]);
    let proxy = Proxy::secured(&place.config(free_port()), certificates.path(), PATIENCE);
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    let line = format!("GET {path}");
    let accept = "Accept-Encoding: br\r\n";
    let (head, body) = ask(&mut wire, &line, accept);
    assert_eq!(status(&head), 200);
    assert_eq!(header(&head, "content-encoding"), Some("br"));
    assert_eq!(header(&head, "content-length"), Some("40000"));
    assert_eq!(header(&head, "vary"), Some("Accept-Encoding"));
    assert!(
        header(&head, "cache-control")
            .unwrap()
            .contains("immutable")
    );
    assert!(body == data);
    let tag = header(&head, "etag").unwrap();
    let condition = format!("{accept}If-None-Match: {tag}\r\n");
    let (cached, _) = ask(&mut wire, &line, &condition);
    assert_eq!(status(&cached), 304);
    assert_eq!(header(&cached, "etag"), Some(tag));
    assert!(
        header(&cached, "cache-control")
            .unwrap()
            .contains("immutable")
    );

    let mut h2 = Http2::open(&client, &proxy);
    let mut request = fields("GET", path);
    request.push(("accept-encoding", "br"));
    let stream = h2.get(&request);
    let answer = h2.answer(stream);
    assert!(answer.ended && answer.reset.is_none());
    assert!(answer.body == data);
    request.push(("if-none-match", tag));
    assert_eq!(h2.status(&request), Some(304));
}
