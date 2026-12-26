//! Sites of PHP-FPM: what PHP gets, how long a process is held, and what happens when
//! something breaks.

use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use crate::fpm::{Asked, Fpm, socket};
use crate::frames::{CANCEL, Http2, RESET, WINDOW, fields};
use crate::secure::Certificates;
use crate::support::{
    CORES, PATIENCE, Proxy, Wire, eventually, file, get, header, status, write_config,
};

/// More than the sockets of both ends hold, on any system.
const LARGE: usize = 24 << 20;

/// A site with a public folder that has an `index.php`.
struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        Self::at(&file("php"))
    }

    /// With a path that leaves room for the name of a socket.
    fn short() -> Self {
        Self::at(&socket().with_extension("d"))
    }

    fn at(place: &Path) -> Self {
        let _ = fs::remove_dir_all(place);
        fs::create_dir_all(place.join("public")).unwrap();
        // The way to it can have a link, and PHP must not see that.
        let place = Self(place.canonicalize().unwrap());
        place.write("public/index.php", "<?php");
        place
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self, socket: &Path) -> String {
        config(&self.0.join("public"), socket, "")
    }

    fn serve(&self, fpm: &Fpm) -> Proxy {
        Proxy::serve(&self.config(&fpm.socket), PATIENCE)
    }
}

fn config(public: &Path, socket: &Path, limits: &str) -> String {
    format!(
        "[[sites]]\nhost = 'example.com'\naliases = ['shop.example.com']\npublic = '{}'\n\
         php = {{ socket = '{}' }}\nlimits = {{ {limits} }}\n",
        public.display(),
        socket.display()
    )
}

/// The same for a site that trusts a proxy at the address `front`.
fn behind(front: &str, place: &Place, socket: &Path, limits: &str) -> String {
    let trusts = "trusted_proxies = { from = ['front'], header = 'x-forwarded-for' }\nlimits =";
    let site = config(&place.0.join("public"), socket, limits).replace("limits =", trusts);
    format!("[networks]\nfront = ['{front}']\n{site}")
}

fn post(headers: &str, body: &str) -> String {
    format!("POST /form HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n{body}")
}

/// A page whose text is the whole body that came.
fn echo(asked: &mut Asked) {
    let (body, is_whole) = asked.body();
    assert!(is_whole);
    asked.say("Content-Type: text/plain\r\n\r\n");
    asked.say(body);
    asked.end();
}

/// A page that no socket holds.
fn large(asked: &mut Asked) {
    asked.body();
    asked.say(format!("Content-Length: {LARGE}\r\n\r\n"));
    let part = vec![b'x'; 1 << 16];
    for _ in 0..LARGE / part.len() {
        asked.say(&part);
    }
    asked.end();
}

#[test]
fn php_gets_the_facts_about_a_request() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    client.send(
        "GET /orders/7/index.php?page=2&q=a%20b HTTP/1.1\r\nHost: Shop.example.com:8080\r\n\
         Accept: text/html\r\nX-Real-IP: 9.9.9.9\r\nX-Forwarded-For: 9.9.9.9\r\n\r\n",
    );
    let head = client.head().unwrap();
    assert_eq!(status(&head), 200);
    assert_eq!(header(&head, "content-type"), Some("text/plain"));
    assert_eq!(header(&head, "content-length"), Some("4"));
    assert!(header(&head, "date").is_some());
    assert_eq!(client.body(&head).unwrap(), b"page");

    let names = &fpm.seen()[0];
    let public = place.0.join("public");
    let public = public.to_str().unwrap();
    let port = client.stream().local_addr().unwrap().port().to_string();
    let listens = proxy.address.port().to_string();
    let program = format!("{public}/index.php");
    for (name, value) in [
        ("SCRIPT_FILENAME", &*program),
        ("DOCUMENT_ROOT", public),
        ("SCRIPT_NAME", "/index.php"),
        ("DOCUMENT_URI", "/index.php"),
        ("REQUEST_URI", "/orders/7/index.php?page=2&q=a%20b"),
        ("QUERY_STRING", "page=2&q=a%20b"),
        ("REQUEST_METHOD", "GET"),
        ("REQUEST_SCHEME", "http"),
        ("SERVER_PROTOCOL", "HTTP/1.1"),
        ("SERVER_SOFTWARE", "Pitu"),
        ("SERVER_NAME", "shop.example.com"),
        ("SERVER_ADDR", "127.0.0.1"),
        ("SERVER_PORT", &listens),
        ("REMOTE_ADDR", "127.0.0.1"),
        ("REMOTE_PORT", &port),
        ("GATEWAY_INTERFACE", "CGI/1.1"),
        ("HTTP_HOST", "shop.example.com:8080"),
        ("HTTP_ACCEPT", "text/html"),
        ("HTTP_X_FORWARDED_FOR", "127.0.0.1"),
        ("HTTP_X_FORWARDED_PROTO", "http"),
    ] {
        assert_eq!(names.get(name).map(String::as_str), Some(value), "{name}");
    }
    // PHP would guess from the first, and the visitor made the last one up.
    for name in ["PATH_INFO", "HTTPS", "CONTENT_LENGTH", "CONTENT_TYPE", "HTTP_X_REAL_IP"] {
        assert_eq!(names.get(name), None, "{name}");
    }
}

#[test]
fn php_hears_of_https_and_of_the_version() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let certificates = Certificates::new("php");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = place.config(&fpm.socket);
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    let stream = http2.get(&fields("GET", "/?a"));
    let answer = http2.answer(stream);
    assert_eq!((answer.status, &*answer.body), (Some(200), &b"page"[..]));
    let mut wire = client.connect(&proxy, "example.com").unwrap();
    assert_eq!(wire.ask(get("/")), (200, "page".into()));
    for (names, version) in fpm.seen().iter().zip(["HTTP/2.0", "HTTP/1.1"]) {
        assert_eq!(names["SERVER_PROTOCOL"], version);
        assert_eq!((&*names["HTTPS"], &*names["REQUEST_SCHEME"]), ("on", "https"));
        assert_eq!(names["HTTP_X_FORWARDED_PROTO"], "https");
        assert_eq!(names["HTTP_HOST"], "example.com");
        let port = proxy.https.unwrap().port().to_string();
        assert_eq!(names["SERVER_PORT"], port);
    }
}

/// A test cannot choose the address that it comes from. So the site trusts whoever comes over
/// IPv4, and whoever comes over IPv6 is a stranger.
#[test]
fn php_believes_a_named_proxy_and_no_stranger() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let near = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let far = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
    let stranger = far.local_addr().unwrap();
    let config = behind("127.0.0.1", &place, &fpm.socket, "");
    let proxy = Proxy::listening(vec![near, far], CORES, &config, PATIENCE);
    let more = "Forwarded: for=1.1.1.1\r\nX-Real-IP: 1.1.1.1\r\nCF-Connecting-IP: 1.1.1.1\r\n\
                X-Forwarded-Host: evil\r\nX-Forwarded-Port: 1\r\nHttps: on\r\n\
                Remote-Addr: 1.1.1.1\r\nRemote-Port: 1\r\nServer-Port: 1\r\n";
    let stated = "X-Forwarded-For: 1.1.1.1, 192.0.2.9\r\nX-Forwarded-Proto: https\r\n";
    let (own, foreign) = (proxy.address.port().to_string(), stranger.port().to_string());
    let (near, far) = ("127.0.0.1", "::1");
    // The address, the scheme and the port that PHP hears.
    for (from, host, headers, expected) in [
        (proxy.address, "example.com", stated, ("192.0.2.9", "https", "443")),
        (proxy.address, "example.com:8443", stated, ("192.0.2.9", "https", "8443")),
        // It says nothing about the visitor, or only half of it.
        (proxy.address, "example.com", "", (near, "http", &*own)),
        (proxy.address, "example.com", "X-Forwarded-Proto: https\r\n", (near, "https", "443")),
        (stranger, "example.com", stated, (far, "http", &*foreign)),
    ] {
        let mut wire = Wire::open(from);
        let port = wire.stream().local_addr().unwrap().port().to_string();
        let ask = format!("GET / HTTP/1.1\r\nHost: {host}\r\n{more}{headers}\r\n");
        assert_eq!(wire.ask(ask), (200, "page".into()));
        let seen = fpm.seen();
        let names = seen.last().unwrap();
        let what = format!("{from} {host} {headers}");
        let value = |name: &str| names.get(name).map(String::as_str);
        let (address, scheme, at) = expected;
        for (name, expected) in [
            ("REMOTE_ADDR", address),
            ("REQUEST_SCHEME", scheme),
            ("SERVER_PORT", at),
            ("HTTP_X_FORWARDED_FOR", address),
            ("HTTP_X_FORWARDED_PROTO", scheme),
            ("HTTP_X_FORWARDED_PORT", at),
            ("HTTP_X_FORWARDED_HOST", host),
        ] {
            assert_eq!(value(name), Some(expected), "{name}: {what}");
        }
        assert_eq!(value("HTTPS"), (scheme == "https").then_some("on"), "{what}");
        // The connection of the proxy has a port, and that is not the one of the visitor.
        let is_stated = address == "192.0.2.9";
        assert_eq!(value("REMOTE_PORT"), (!is_stated).then_some(&*port), "{what}");
        assert!(!names["HTTP_FORWARDED"].contains("1.1.1.1"), "{what}");
        for name in ["X_REAL_IP", "CF_CONNECTING_IP", "HTTPS", "REMOTE_ADDR", "SERVER_PORT"] {
            assert_eq!(value(&format!("HTTP_{name}")), None, "{name}: {what}");
        }
    }
}

/// `is_named` says whether the connection comes from a proxy that the site trusts.
fn drop_answers_of_php(is_named: bool) {
    let place = Place::new();
    let fpm = Fpm::start(8, |asked| {
        asked.say("\r\nx");
        if asked.names["REQUEST_URI"] == "/open" {
            asked.wait_for_close();
        }
        asked.end();
    });
    let certificates = Certificates::new(if is_named { "php-proxy" } else { "php-stranger" });
    let client = certificates.issue("example.com", &["example.com"]);
    let front = if is_named { "127.0.0.1" } else { "10.0.0.5" };
    let config = behind(front, &place, &fpm.socket, "");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let of = |visitor: &'static str, path: &'static str| {
        let mut fields = fields("GET", path);
        fields.push(("x-forwarded-for", visitor));
        fields
    };
    // Without a memory for fields, so that each status can be read.
    let mut shared = Http2::with_settings(&client, &proxy, &[(1, 0)]);
    let mut dropped = 0;
    while shared.is_answered_now() {
        let stream = shared.get(&of("192.0.2.2", "/open"));
        // Without a `PING` in each turn: a thousand of them end the connection too.
        while !shared.answers.contains_key(&stream) && shared.frame().is_ok() {}
        let status = shared.answers.get(&stream).and_then(|answer| answer.status);
        if status != Some(200) {
            // The last request of a stranger is refused without a status, or lost.
            assert_eq!(status, is_named.then_some(429), "after {dropped}");
            break;
        }
        if shared.try_send(RESET, 0, stream, CANCEL.to_be_bytes()).is_err() {
            break;
        }
        dropped += 1;
        assert!(dropped < 3_000, "nobody counts them");
    }
    assert!(dropped >= 200, "{dropped}");
    // Everybody else behind the proxy goes on, and a stranger lost only that connection.
    let mut other = if is_named {
        shared
    } else {
        // With hyper, the connection ends a moment after it refused a request.
        eventually("the connection ends", || !shared.is_answered_now());
        Http2::with_settings(&client, &proxy, &[(1, 0)])
    };
    assert_eq!(other.status(&of("192.0.2.3", "/")), Some(200));
    drop(other);
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

#[test]
fn a_visitor_behind_a_proxy_who_drops_answers_of_php_waits_alone() {
    drop_answers_of_php(true);
}

#[test]
fn a_stranger_who_drops_answers_of_php_loses_the_connection() {
    drop_answers_of_php(false);
}

/// It says nothing at all, or stops in the middle.
#[test]
fn a_slow_php_costs_its_visitor_nothing() {
    let place = Place::new();
    let fpm = Fpm::start(100, |asked| {
        if asked.names["REQUEST_URI"] == "/half" {
            asked.say("\r\nx");
        }
        asked.wait_for_close();
    });
    let certificates = Certificates::new("php-slow");
    let client = certificates.issue("example.com", &["example.com"]);
    let limits = "response_seconds = 1, stream_idle_seconds = 1";
    for front in ["127.0.0.1", "10.0.0.5"] {
        let config = behind(front, &place, &fpm.socket, limits);
        let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
        let mut shared = Http2::with_settings(&client, &proxy, &[(1, 0)]);
        // More than a visitor may drop, also with what time makes up for.
        for (path, expected) in [("/half", 200), ("/silent", 504)].repeat(3) {
            let mut fields = fields("GET", path);
            fields.push(("x-forwarded-for", "192.0.2.1"));
            let streams: Vec<u32> = (0..100).map(|_| shared.get(&fields)).collect();
            for stream in streams {
                let answer = shared.answer(stream);
                assert_eq!(answer.status, Some(expected), "{front} {path}");
                assert_eq!(answer.reset.is_some(), expected == 200, "{front} {path}");
            }
            assert!(shared.is_answered_now(), "{front} {path}");
        }
        drop(shared);
        proxy.assert_settles(0);
    }
}

#[test]
fn no_header_becomes_a_setting_of_php_or_of_the_request() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let (short, long) = ("s".repeat(127), "l".repeat(128));
    let headers = format!(
        "Proxy: http://evil.example\r\nPHP_VALUE: auto_prepend_file=/etc/passwd\r\n\
         Php-Admin-Value: open_basedir=/\r\nScript-Filename: /etc/passwd\r\n\
         Script_Filename: /etc/passwd\r\nX_Forwarded_For: 9.9.9.9\r\nHttps: off\r\n\
         Accept: \t a \t\r\nAccept:b\r\nCookie:  a=1\t\r\nCookie: b=2\r\n\
         X-Short: {short}\r\nX-Long: {long}\r\nX-{short}: 1\r\nX-{long}: 1\r\n"
    );
    let request = get("/").replace("\r\n\r\n", &format!("\r\n{headers}\r\n"));
    assert_eq!(proxy.connect().ask(request).0, 200);
    let names = &fpm.seen()[0];
    for name in ["HTTP_PROXY", "PHP_VALUE", "PHP_ADMIN_VALUE", "HTTP_PHP_VALUE", "HTTPS"] {
        assert_eq!(names.get(name), None, "{name}");
    }
    let public = place.0.join("public/index.php");
    assert_eq!(names["SCRIPT_FILENAME"], public.to_str().unwrap());
    let from_outside = |name: &&String| name.starts_with("HTTP_PHP") || name.contains("SCRIPT_F");
    let found: Vec<_> = names.keys().filter(from_outside).collect();
    let expected = ["HTTP_PHP_ADMIN_VALUE", "HTTP_SCRIPT_FILENAME", "SCRIPT_FILENAME"];
    assert_eq!(found, expected);
    assert_eq!(names["HTTP_X_FORWARDED_FOR"], "127.0.0.1");
    assert_eq!(names["HTTP_ACCEPT"], "a, b");
    assert_eq!(names["HTTP_COOKIE"], "a=1; b=2");
    assert_eq!((&names["HTTP_X_SHORT"], &names["HTTP_X_LONG"]), (&short, &long));
    assert_eq!(names[&format!("HTTP_X_{}", short.to_uppercase())], "1");
    assert_eq!(names[&format!("HTTP_X_{}", long.to_uppercase())], "1");
}

#[test]
fn many_large_headers_arrive_and_one_without_room_in_a_record_is_refused() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let config = "[server]\nheader_kib = 256\n".to_owned() + &place.config(&fpm.socket);
    let proxy = Proxy::serve(&config, PATIENCE);
    let ask = |headers: &str| {
        let request = get("/").replace("\r\n\r\n", &format!("\r\n{headers}\r\n"));
        proxy.connect().ask(request).0
    };
    // They fill two records, and a pair that crossed them would end the process here.
    let large = "v".repeat(30_000);
    let headers: Vec<_> = (0..4).map(|n| format!("X-{n}: {large}\r\n")).collect();
    assert_eq!(ask(&headers.concat()), 200);
    for number in 0..4 {
        assert_eq!(fpm.seen()[0][&format!("HTTP_X_{number}")], large);
    }
    assert_eq!(ask(&format!("X-A: {}\r\n", "v".repeat(65_535 - 1 - 4 - 8))), 200);
    let too_large = format!("X-A: {}\r\n", "v".repeat(65_535 - 4 - 8));
    assert_eq!(ask(&too_large), 431);
    // No process was asked for it, so it does not matter whether there is one.
    assert_eq!(fpm.connections(), 2);
    drop(fpm);
    assert_eq!(ask(&too_large), 431);
}

#[test]
fn only_what_is_no_file_reaches_php() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    place.write("public/other.php", "<?php secret");
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/app.css")).1, "body {}");
    assert_eq!(fpm.connections(), 0);
    for path in ["/", "/index.php", "/missing.css"] {
        assert_eq!(client.ask(get(path)), (200, "page".into()), "{path}");
    }
    assert_eq!(fpm.connections(), 3);
}

/// PHP runs what `SCRIPT_FILENAME` says, so no address may have a part in it.
#[test]
fn nothing_but_index_php_of_the_open_folder_runs() {
    let place = Place::new();
    place.write("public/other.php", "<?php secret");
    place.write("public/admin/index.php", "<?php secret");
    place.write("secret.php", "<?php secret");
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let program = place.0.join("public/index.php");
    let mut client = proxy.connect();
    for path in [
        "/other.php",
        "/other.php/index.php",
        "/index.php/something",
        "/index.php/../other.php",
        "/index.php/%2e%2e/other.php",
        "/index.php%2fother.php",
        "/index%2ephp",
        "/%69ndex.php/x",
        "/admin/",
        "/admin/index.php",
        "/../secret.php",
        "/..//..//secret.php",
        "/%2e%2e/secret.php",
        "/%2e%2e%2fsecret.php",
        "/..%5csecret.php",
        "//other.php",
        "//index.php//x",
        "/./other.php",
        "/other.php%00",
        "/other.php%00index.php",
        "/index.php%00.css",
        "/a.php%0aindex.php",
        "/?SCRIPT_FILENAME=/etc/passwd",
        "/other.php?/index.php",
    ] {
        assert_eq!(client.ask(get(path)), (200, "page".into()), "{path}");
        let names = fpm.seen().pop().unwrap();
        assert_eq!(names["SCRIPT_FILENAME"], program.to_str().unwrap(), "{path}");
        assert_eq!(names["SCRIPT_NAME"], "/index.php", "{path}");
        assert_eq!(names["DOCUMENT_URI"], "/index.php", "{path}");
        assert_eq!(names["REQUEST_URI"], path);
        for name in ["PATH_INFO", "PATH_TRANSLATED", "ORIG_SCRIPT_FILENAME"] {
            assert_eq!(names.get(name), None, "{path}");
        }
    }
    // The byte itself is no address at all.
    let connections = fpm.connections();
    for path in ["/other.php\0", "/other.php\0.css", "/index.php\0/x"] {
        assert_eq!(proxy.connect().ask(get(path)).0, 400, "{path:?}");
    }
    assert_eq!(fpm.connections(), connections);
}

#[test]
fn a_body_that_is_too_large_never_reaches_php() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let config = config(&place.0.join("public"), &fpm.socket, "body_mib = 1");
    let proxy = Proxy::serve(&config, PATIENCE);
    let most = 1 << 20;
    // Nothing of it was sent yet, and the answer is there.
    let mut client = proxy.connect();
    client.send(post(&format!("Content-Length: {}\r\n", most + 1), ""));
    assert_eq!(client.response().unwrap().0, 413);
    // One without a length is refused as soon as it has no room in memory, however long it
    // gets, and whether its end is near or not.
    for (length, ends) in [(65_537, true), (65_537, false), (most + 1, true), (most, false)] {
        let mut client = proxy.connect();
        let body = "x".repeat(length);
        let end = if ends { "0\r\n\r\n" } else { "" };
        let request = post(
            "Transfer-Encoding: chunked\r\n",
            &format!("{length:x}\r\n{body}\r\n{end}"),
        );
        // Pitu can answer and close before all of it is written.
        let _ = client.try_send(request);
        assert_eq!(client.response().unwrap().0, 411, "{length} {ends}");
    }
    proxy.assert_settles(0);
    assert_eq!(fpm.connections(), 0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

#[test]
fn a_visitor_who_leaves_gives_the_process_back() {
    let place = Place::new();
    let (started, starts) = channel();
    let started = Mutex::new(started);
    let fpm = Fpm::start(1, move |asked| {
        let address = asked.names["REQUEST_URI"].clone();
        if address != "/upload" {
            asked.body();
        }
        if address != "/" {
            if address == "/answer" {
                asked.say("\r\nhello");
            }
            started.lock().unwrap().send(()).unwrap();
            if address == "/upload" {
                assert!(!asked.body().1);
            } else {
                // A real script ends here as soon as it writes something.
                asked.wait_for_close();
            }
            return;
        }
        asked.say("\r\nfree");
        asked.end();
    });
    let certificates = Certificates::new("leaves");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let config = place.config(&fpm.socket);
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let is_free = |what: &str| {
        let start = Instant::now();
        let mut other = client.connect(&proxy, "example.com").unwrap();
        assert_eq!(other.ask(get("/")).1, "free", "{what}");
        drop(other);
        assert!(start.elapsed() < Duration::from_secs(5), "{what}");
        proxy.assert_settles(0);
    };
    for path in ["/head", "/answer", "/upload"] {
        let mut visitor = client.connect(&proxy, "example.com").unwrap();
        if path == "/upload" {
            let start = post("Content-Length: 300000\r\n", &"x".repeat(100_000));
            visitor.send(start.replace("/form", path));
        } else {
            visitor.send(get(path));
        }
        starts.recv_timeout(PATIENCE).unwrap();
        drop(visitor);
        is_free(path);
    }
    for path in ["/head", "/answer"] {
        let mut http2 = Http2::open(&client, &proxy);
        http2.get(&fields("GET", path));
        starts.recv_timeout(PATIENCE).unwrap();
        drop(http2);
        is_free(path);
    }
}

#[test]
fn a_body_arrives_with_its_length() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    let full = "x".repeat(64 * 1024);
    let chunk = |body: &str| format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
    let chunked = "Transfer-Encoding: chunked\r\nContent-Type: text/a\r\n";
    let with = |body: &str| format!("Content-Type: text/a\r\nContent-Length: {}\r\n", body.len());
    for (headers, sent, body) in [
        (with("a=1"), "a=1".to_owned(), "a=1"),
        (with(&full), full.clone(), &full),
        (with(""), String::new(), ""),
        // PHP reads only what the length says, so it has to be there.
        (chunked.into(), chunk("a=1"), "a=1"),
        (chunked.into(), chunk(&full), &full),
        (chunked.into(), "0\r\n\r\n".into(), ""),
    ] {
        assert_eq!(client.ask(post(&headers, &sent)), (200, body.into()));
        let names = fpm.seen().pop().unwrap();
        // Without a body there may be none, which is the same to PHP.
        let length = names.get("CONTENT_LENGTH").map_or("0", String::as_str);
        assert_eq!(length, body.len().to_string());
        assert_eq!(names["CONTENT_TYPE"], "text/a");
        assert!(!names.contains_key("HTTP_CONTENT_LENGTH"));
        assert!(!names.contains_key("HTTP_TRANSFER_ENCODING"));
    }
    let long = "x".repeat(64 * 1024 + 1);
    let mut other = proxy.connect();
    // Pitu can answer and close before all of it is written.
    let _ = other.try_send(post(chunked, &chunk(&long)));
    assert_eq!(other.response().map(|answer| answer.0), Some(411));
    assert_eq!(fpm.seen().len(), 6);
    // The other connection still works.
    assert_eq!(client.ask(post(&with(&long), &long)), (200, long));
}

/// An engine can know with the last part that nothing more comes.
#[test]
fn a_large_body_without_a_length_is_refused_over_http2_too() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let certificates = Certificates::new("lengths");
    let client = certificates.issue("example.com", &["example.com", "shop.example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certificates.path(), PATIENCE);
    for (size, expected) in [(65_536, 200), (65_537, 411)] {
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.start(&fields("POST", "/form"));
        let body = vec![b'x'; size];
        http2.upload(stream, &body[1..]);
        http2.last_part(stream, &body[..1]);
        assert_eq!(http2.answer(stream).status, Some(expected), "{size}");
    }
    assert_eq!(fpm.connections(), 1);
}

#[test]
fn a_large_upload_reaches_php_while_it_is_sent() {
    let place = Place::new();
    let (received, parts) = channel();
    let received = Mutex::new(received);
    let fpm = Fpm::start(1, move |asked| {
        let mut size = 0;
        while let Some(part) = asked.part().unwrap() {
            size += part.len();
            received.lock().unwrap().send(size).unwrap();
        }
        asked.say(format!("\r\n{size}"));
        asked.end();
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    let part = "x".repeat(100_000);
    client.send(post("Content-Length: 300000\r\n", &part));
    for number in 1..=3 {
        let start = Instant::now();
        while parts.recv_timeout(PATIENCE).unwrap() < number * 100_000 {
            assert!(start.elapsed() < PATIENCE);
        }
        if number < 3 {
            client.send(&part);
        }
    }
    assert_eq!(client.response(), Some((200, "300000".into())));
    drop(client);
    proxy.assert_settles(0);
}

#[test]
fn an_upload_that_breaks_off_never_looks_complete_to_php() {
    let place = Place::new();
    let (ended, end) = channel();
    let ended = Mutex::new(ended);
    let fpm = Fpm::start(1, move |asked| {
        let (body, is_whole) = asked.body();
        let length = asked.names["CONTENT_LENGTH"].parse::<usize>().unwrap();
        let told = (body.len() < length, is_whole);
        ended.lock().unwrap().send(told).unwrap();
        asked.say("\r\nsaved");
        asked.end();
    });
    let proxy = place.serve(&fpm);
    for (length, sent) in [(300_000, 100_000), (100_000, 99_999)] {
        let mut client = proxy.connect();
        let headers = format!("Content-Length: {length}\r\n");
        client.send(post(&headers, &"x".repeat(sent)));
        eventually("PHP hears of it", || proxy.load.upstreams.count() == 1);
        drop(client);
        // The guide tells the script to compare the two lengths.
        assert_eq!(end.recv_timeout(PATIENCE), Ok((true, false)), "{length}");
        proxy.assert_settles(0);
    }
    // A small one that breaks off never gets there.
    let connections = fpm.connections();
    let mut client = proxy.connect();
    client.send(post("Content-Length: 10\r\n", "x"));
    eventually("the request is there", || proxy.load.requests.count() == 1);
    drop(client);
    proxy.assert_settles(0);
    assert_eq!(fpm.connections(), connections);
}

#[test]
fn visitors_who_are_slow_hold_no_process() {
    let place = Place::new();
    let page = "y".repeat(400_000);
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        let page = if asked.names["REQUEST_URI"] == "/large" { &page } else { "ok" };
        asked.say(format!("\r\n{page}"));
        asked.end();
    });
    let proxy = place.serve(&fpm);
    // Forms that never arrive whole, browsers that stay open, and a page nobody reads.
    let mut slow: Vec<_> = (0..5).map(|_| proxy.connect()).collect();
    for client in &mut slow {
        client.send(post("Content-Length: 20\r\n", "a=1"));
    }
    let mut quiet: Vec<_> = (0..20).map(|_| proxy.connect()).collect();
    for client in &mut quiet {
        assert_eq!(client.ask(get("/")), (200, "ok".into()));
    }
    let mut lazy = proxy.connect();
    lazy.send(get("/large"));
    let mut client = proxy.connect();
    for _ in 0..20 {
        assert_eq!(client.ask(get("/")), (200, "ok".into()));
    }
    assert_eq!(fpm.connections(), 41);
    let head = lazy.head().unwrap();
    assert_eq!(lazy.body(&head).unwrap().len(), 400_000);
    for client in &mut slow {
        client.send("x".repeat(17));
        assert_eq!(client.response(), Some((200, "ok".into())));
    }
    drop((slow, quiet, lazy, client));
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

/// It is refused when the memory for all of them is in use. Only a large one may stream.
#[test]
fn a_small_form_never_reaches_php_in_half() {
    let place = Place::new();
    let fpm = Fpm::start(1, echo);
    let proxy = place.serve(&fpm);
    let others = proxy.load.for_php.hold(32 << 20);
    // One that is there at once needs no more room.
    assert_eq!(proxy.connect().ask(post("Content-Length: 3\r\n", "abc")), (200, "abc".into()));
    let full = "x".repeat(64 * 1024);
    for (headers, part) in [
        ("Content-Length: 2000\r\n", &full[..1000]),
        ("Content-Length: 65536\r\n", &full[1..]),
        ("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n"),
    ] {
        let mut client = proxy.connect();
        client.send(post(headers, part));
        assert_eq!(client.response().map(|answer| answer.0), Some(503), "{headers}");
    }
    assert_eq!(fpm.connections(), 1);
    // Its end is there too, although no length says so.
    let chunked = post("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n0\r\n\r\n");
    assert_eq!(proxy.connect().ask(chunked), (200, "abc".into()));
    let mut client = proxy.connect();
    client.send(post("Content-Length: 65537\r\n", &full[..1000]));
    eventually("PHP hears of the large one", || fpm.connections() == 3);
    client.send(&full[1000..]);
    client.send("x");
    assert_eq!(client.response(), Some((200, full + "x")));
    let line = "Site example.com: slow visitors of PHP sites hold as much memory as they may, and \
                there is no room for another body (503)";
    proxy.assert_log(&[line; 3]);
    drop((client, others));
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

/// Or visitors who read slowly could keep everybody from sending a form.
#[test]
fn answers_leave_room_for_forms() {
    let place = Place::new();
    let fpm = Fpm::start(41, |asked| match &*asked.names["REQUEST_METHOD"] {
        "GET" => large(asked),
        _ => echo(asked),
    });
    let proxy = place.serve(&fpm);
    let others = 24 << 20;
    let _others = proxy.load.for_php.hold(others);
    let mut lazy: Vec<_> = (0..40).map(|_| proxy.connect()).collect();
    for client in &mut lazy {
        client.send(get("/"));
    }
    eventually("everybody has an answer", || fpm.connections() == 40);
    // A part that a visitor asked for is on its way at once. No other one is taken from PHP.
    eventually("nothing more waits here", || {
        (0..50).all(|_| {
            thread::sleep(Duration::from_millis(2));
            proxy.load.for_php.count() == others
        })
    });
    let mut client = proxy.connect();
    client.send(post("Content-Length: 3\r\n", "a"));
    eventually("a part of the form is there", || proxy.load.for_php.count() == others + 1);
    client.send("bc");
    assert_eq!(client.response(), Some((200, "abc".into())));
    // Nothing is lost.
    let head = lazy[0].head().unwrap();
    assert_eq!(lazy[0].body(&head).unwrap().len(), LARGE);
}

#[test]
fn an_answer_that_nobody_reads_has_a_limit_in_memory() {
    let place = Place::new();
    let fpm = Fpm::start(1, large);
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    client.send(get("/"));
    let head = client.head().unwrap();
    eventually("Pitu reads ahead", || proxy.load.for_php.count() > 400_000);
    for _ in 0..50 {
        assert!(proxy.load.for_php.count() <= 512 * 1024);
        thread::sleep(Duration::from_millis(2));
    }
    // Nothing is lost.
    assert_eq!(client.body(&head).unwrap().len(), LARGE);
    drop(client);
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

/// PHP can send all of a small answer with its head, before Pitu can ask for room.
#[test]
fn an_answer_that_came_with_its_head_counts_while_it_waits() {
    const SIZE: usize = 50_000;
    let place = Place::new();
    let fpm = Fpm::start(8, |asked| {
        asked.body();
        let page = "x".repeat(SIZE);
        if asked.names["REQUEST_URI"] == "/whole" {
            asked.answer(format!("\r\n{page}"));
        } else {
            asked.raw(crate::fpm::record(6, format!("\r\n{page}").as_bytes()));
            asked.wait_for_close();
        }
    });
    let certificates = Certificates::new("php-with-head");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&place.config(&fpm.socket), certificates.path(), PATIENCE);
    // No answer has a window.
    let mut http2 = Http2::with_settings(&client, &proxy, &[(4, 0)]);
    let whole: Vec<_> = (0..5).map(|_| http2.get(&fields("GET", "/whole"))).collect();
    let open = http2.get(&fields("GET", "/open"));
    let count = || proxy.load.passing.count();
    let ahead = || proxy.load.for_php.count();
    let all = 6 * SIZE - 60_000..=6 * SIZE;
    eventually("all of them wait", || all.contains(&(count() + ahead())));
    // They take no room from a form, but nothing more is read ahead because of them. A socket
    // of macOS holds only 8 KiB, so little can come with a head there, and the rest is read
    // ahead.
    if cfg!(target_os = "linux") {
        assert!(ahead() <= 10_000);
    }
    assert!(count() > 0);
    for &stream in &whole {
        http2.send(WINDOW, 0, stream, 100_000_u32.to_be_bytes());
    }
    http2.send(WINDOW, 0, 0, 1_000_000_u32.to_be_bytes());
    for stream in whole {
        assert_eq!(http2.answer(stream).body.len(), SIZE);
    }
    http2.send(RESET, 0, open, CANCEL.to_be_bytes());
    eventually("nothing waits", || count() == 0);
    drop(http2);
    proxy.assert_settles(0);
    assert_eq!(proxy.load.for_php.count(), 0);
}

/// The last part of an answer can be with the engine long before the visitor has it.
#[test]
fn a_visitor_who_drops_the_rest_of_a_php_answer_gets_nothing_back_for_it() {
    if !crate::support::is_own_visitor() {
        // hyper takes a part of any size, and that is so for every kind of site.
        return;
    }
    let place = Place::new();
    let fpm = Fpm::start(8, |asked| {
        asked.body();
        let page = "x".repeat(32 << 10);
        if asked.names["REQUEST_URI"] == "/whole" {
            asked.answer(format!("\r\n{page}"));
        } else {
            asked.say(format!("Content-Length: {}\r\n\r\n{page}", page.len()));
            asked.end();
        }
    });
    let certificates = Certificates::new("php-rest");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = behind("127.0.0.1", &place, &fpm.socket, "");
    for path in ["/whole", "/parts"] {
        let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
        let mut http2 = Http2::with_settings(&client, &proxy, &[(1, 0), (4, 4096)]);
        let mut wanted = fields("GET", path);
        wanted.push(("x-forwarded-for", "192.0.2.2"));
        let mut dropped = 0;
        loop {
            let stream = http2.get(&wanted);
            let has_part = |http2: &Http2| {
                let answer = http2.answers.get(&stream);
                answer.is_some_and(|answer| answer.body.len() == 4096 || answer.ended)
            };
            while !has_part(&http2) {
                http2.frame().unwrap();
            }
            if http2.answers[&stream].status == Some(429) {
                break;
            }
            http2.send(RESET, 0, stream, CANCEL.to_be_bytes());
            // The window of the connection.
            http2.send(WINDOW, 0, 0, 4096_u32.to_be_bytes());
            dropped += 1;
            assert!(dropped < 3_000, "nobody counts them: {path}");
        }
        assert!(dropped >= 200, "{path}: {dropped}");
        drop(http2);
        proxy.assert_settles(0);
        assert_eq!(proxy.load.passing.count(), 0);
    }
}

#[test]
fn events_arrive_one_by_one_and_a_visitor_who_leaves_ends_the_script() {
    let place = Place::new();
    let (seen, next) = channel::<()>();
    let (gone, leaves) = channel();
    let both = Mutex::new((next, gone));
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        asked.say("Content-Type: text/event-stream\r\n\r\n");
        let both = both.lock().unwrap();
        for number in 0..3 {
            asked.say(format!("data: {number}\n\n"));
            both.0.recv_timeout(PATIENCE).unwrap();
        }
        asked.wait_for_close();
        both.1.send(()).unwrap();
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    client.send(get("/events"));
    let head = client.head().unwrap();
    assert_eq!(header(&head, "content-type"), Some("text/event-stream"));
    for number in 0..3 {
        let event = client.chunk().unwrap();
        assert_eq!(event, format!("data: {number}\n\n").as_bytes());
        seen.send(()).unwrap();
    }
    drop(client);
    leaves.recv_timeout(PATIENCE).unwrap();
    proxy.assert_settles(0);
}

#[test]
fn an_answer_has_the_status_and_the_length_of_the_script() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        let head = asked.names["HTTP_X_HEAD"].replace('|', "\r\n");
        asked.answer(format!("{head}\r\n\r\nhello"));
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    for (method, head, code, length, body) in [
        ("GET", "Status: 404 Not Found", 404, Some("5"), "hello"),
        ("GET", "Status: 599 My Own|Content-Length: 5", 599, Some("5"), "hello"),
        // The rest would look like the next answer.
        ("GET", "Content-Length: 4", 200, Some("4"), "hell"),
        ("GET", "Status: 204 No Content", 204, None, ""),
        ("GET", "Status: 304 Not Modified", 304, None, ""),
        ("HEAD", "Content-Length: 5", 200, Some("5"), ""),
        ("GET", "Connection: close|Keep-Alive: x", 200, Some("5"), "hello"),
        ("GET", "Status: 100 Continue", 502, Some("16"), "502 Bad Gateway\n"),
        ("GET", "Transfer-Encoding: chunked", 502, Some("16"), "502 Bad Gateway\n"),
        ("GET", "Content-Length: 6", 502, Some("16"), "502 Bad Gateway\n"),
        ("GET", "Set-Cookie: a=1", 200, Some("5"), "hello"),
    ] {
        client.send(format!(
            "{method} / HTTP/1.1\r\nHost: example.com\r\nX-Head: {head}\r\n\r\n"
        ));
        let answer = client.head().unwrap();
        assert_eq!(status(&answer), code, "{head}");
        assert_eq!(header(&answer, "status"), None);
        assert_eq!(header(&answer, "keep-alive"), None);
        if code != 304 && code != 204 {
            assert_eq!(header(&answer, "content-length"), length, "{answer}");
        }
        if !body.is_empty() {
            assert_eq!(client.body(&answer).unwrap(), body.as_bytes(), "{head}");
        }
    }
    let refused = "Site example.com: Pitu refused the answer of PHP-FPM (502)";
    proxy.assert_log(&[refused; 3]);
}

/// Something that goes wrong at a process.
type Fault = fn(&mut Asked);

const CLOSED: &str =
    "PHP-FPM closed the connection before it answered, or spoke before the request (502)";
const INVALID: &str = "Pitu refused the answer of PHP-FPM (502)";
const CUT: &str = "an answer of PHP-FPM broke off in the middle";
const LATE: &str = "PHP-FPM did not answer in time (504)";

/// Every way in which a request can break after its first byte has left, with the status for
/// the visitor, if there is one, and what the log says.
const FAULTS: [(&str, Fault, Option<u16>, &str); 11] = [
        ("it dies before it reads the body", |_| {}, Some(502), CLOSED),
        (
            "it dies after the body",
            |asked| drop(asked.body()),
            Some(502),
            CLOSED,
        ),
        (
            "it only complains",
            |asked| asked.raw_error(),
            Some(502),
            CLOSED,
        ),
        ("it ends without an answer", Asked::end, Some(502), CLOSED),
        (
            "it dies in the head",
            |asked| _ = asked.say("Content-Type: text"),
            Some(502),
            CLOSED,
        ),
        (
            "it ends in the head",
            |asked| {
                asked.say("Content-Type: text");
                asked.end();
            },
            Some(502),
            INVALID,
        ),
        (
            "it has no time for it",
            |asked| _ = asked.raw([1, 3, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]),
            Some(502),
            INVALID,
        ),
        (
            "it speaks something else",
            |asked| _ = asked.raw("HTTP/1.1 200 OK\r\n\r\n"),
            Some(502),
            INVALID,
        ),
        (
            "it says nothing",
            |asked| {
                asked.body();
                asked.wait_for_close();
            },
            Some(504),
            LATE,
        ),
        (
            "it dies in the body",
            |asked| _ = asked.say("\r\nhello"),
            None,
            CUT,
        ),
        (
            "it writes less than it says",
            |asked| {
                asked.say("Content-Length: 9\r\n\r\nhello");
                thread::sleep(Duration::from_millis(200));
                asked.end();
            },
            None,
            CUT,
        ),
    ];

/// PHP has seen each of them once, whatever the method is.
#[test]
fn nothing_is_sent_again_after_its_first_byte() {
    let place = Place::new();
    let requests = [
        get("/"),
        post("Content-Length: 3\r\n", "abc"),
        get("/").replace("GET", "PUT"),
        post("Content-Length: 100000\r\n", &"x".repeat(100_000)),
    ];
    for (what, fault, expected, reason) in FAULTS {
        let fpm = Fpm::start(1, fault);
        let public = place.0.join("public");
        let limits = "response_seconds = 1, restart_wait_seconds = 5";
        let proxy = Proxy::serve(&config(&public, &fpm.socket, limits), PATIENCE);
        for (number, request) in requests.iter().enumerate() {
            let mut client = proxy.connect();
            let _ = client.try_send(request);
            let head = client.head().unwrap();
            if let Some(expected) = expected {
                assert_eq!(status(&head), expected, "{what}");
            } else {
                assert_eq!(status(&head), 200, "{what}");
                let read = client.body(&head);
                assert!(read.is_err(), "{what}: it looks complete");
            }
            drop(client);
            proxy.assert_settles(0);
            assert_eq!(fpm.connections(), number + 1, "{what}: {request:.20}");
        }
        let lines = proxy.log_after_the_end();
        let of_requests = lines.iter().filter(|line| !line.contains("PHP wrote"));
        let of_requests: Vec<_> = of_requests.collect();
        assert!(!of_requests.is_empty(), "{what}: {lines:?}");
        for line in of_requests {
            assert!(line.starts_with(&format!("Site example.com: {reason}")), "{what}: {line}");
        }
    }
}

impl Asked {
    fn raw_error(&mut self) {
        self.complain("PHP message: out of memory\n");
    }
}

#[test]
fn a_request_of_any_method_waits_while_php_starts_again() {
    let place = Place::new();
    let path = socket();
    let proxy = Proxy::serve(&place.config(&path), PATIENCE);
    let mut clients = Vec::new();
    for request in [get("/"), post("Content-Length: 3\r\n", "abc")] {
        let mut client = proxy.connect();
        client.send(request);
        clients.push(client);
    }
    eventually("both wait", || proxy.load.waiting.count() == 2);
    let fpm = Fpm::start_on(&path, 1, echo);
    assert_eq!(clients[0].response(), Some((200, String::new())));
    assert_eq!(clients[1].response(), Some((200, "abc".into())));
    assert_eq!(fpm.connections(), 2);
    assert_eq!(proxy.log(), [""; 0]);
    // The file of the socket stays when a process dies, and nobody listens on it.
    drop(clients);
    let public = place.0.join("public");
    for (path, dead) in [(socket(), false), (socket(), true)] {
        if dead {
            drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        }
        let limits = "restart_wait_seconds = 1";
        let proxy = Proxy::serve(&config(&public, &path, limits), PATIENCE);
        assert_eq!(proxy.connect().ask(get("/")).0, 502);
        proxy.assert_log(&["Site example.com: PHP-FPM does not listen on its socket (502)"]);
        let _ = fs::remove_file(path);
    }
}

/// Linux says that a queue is full. macOS says the same as when nobody listens.
#[cfg(target_os = "linux")]
#[test]
fn a_full_queue_is_told_from_a_php_that_is_away() {
    use socket2::{Domain, SockAddr, Socket, Type};

    let place = Place::new();
    let path = socket();
    let listener = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
    listener.bind(&SockAddr::unix(&path).unwrap()).unwrap();
    listener.listen(0).unwrap();
    // One has room all the same.
    let first = std::os::unix::net::UnixStream::connect(&path).unwrap();
    let public = place.0.join("public");
    let limits = "restart_wait_seconds = 1";
    let proxy = Proxy::serve(&config(&public, &path, limits), PATIENCE);
    assert_eq!(proxy.connect().ask(get("/")).0, 503);
    proxy.assert_log(&[
        "Site example.com: every process of PHP-FPM is busy, and its queue is full (503)",
    ]);
    drop(first);
    let _ = fs::remove_file(path);
}

/// Two releases with a program each, and a link to the first.
fn releases(place: &Place) -> PathBuf {
    place.write("releases/1/public/index.php", "<?php");
    place.write("releases/2/public/index.php", "<?php");
    let current = place.0.join("current");
    symlink("releases/1", &current).unwrap();
    // On some systems, new folders let the group write.
    for folder in ["", "releases", "releases/1", "releases/2"] {
        allow(&place.0.join(folder), 0o755);
    }
    current
}

fn allow(folder: &Path, mode: u32) {
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}

fn point(current: &Path, release: &str) {
    let next = current.with_extension("next");
    symlink(release, &next).unwrap();
    fs::rename(next, current).unwrap();
}

/// A process that answers with the program that it runs, and once waits before it does.
fn names_its_program(started: Sender<()>, go: std::sync::mpsc::Receiver<()>) -> Fpm {
    let both = Mutex::new((started, go));
    Fpm::start(2, move |asked| {
        asked.body();
        if asked.names["REQUEST_URI"] == "/slow" {
            let both = both.lock().unwrap();
            asked.say("Content-Type: text/plain\r\n\r\nold ");
            both.0.send(()).unwrap();
            both.1.recv_timeout(PATIENCE).unwrap();
        } else {
            asked.say("\r\n");
        }
        asked.say(asked.names["SCRIPT_FILENAME"].clone());
        asked.end();
    })
}

#[test]
fn a_request_stays_with_the_release_where_it_began() {
    let place = Place::new();
    let current = releases(&place);
    let (started, starts) = channel();
    let (go, waits) = channel();
    let fpm = names_its_program(started, waits);
    let config = config(&current.join("public"), &fpm.socket, "");
    let proxy = Proxy::serve(&config, PATIENCE);
    let program = |release: u8| {
        let path = place.0.join(format!("releases/{release}/public/index.php"));
        path.to_str().unwrap().to_owned()
    };
    let mut slow = proxy.connect();
    slow.send(get("/slow"));
    starts.recv_timeout(PATIENCE).unwrap();
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")).1, program(1));
    point(&current, "releases/2");
    // PHP never sees the link, so only the reload is the switch.
    assert_eq!(client.ask(get("/")).1, program(1));
    let path = file("next.toml");
    write_config(&path, &config);
    proxy.live.reload(&path).unwrap();
    assert_eq!(client.ask(get("/")).1, program(2));
    go.send(()).unwrap();
    let head = slow.head().unwrap();
    let body = String::from_utf8(slow.body(&head).unwrap()).unwrap();
    assert_eq!(body, format!("old {}", program(1)));
}

/// Answers with its program and the body.
fn runs(asked: &mut Asked) {
    let body = String::from_utf8(asked.body().0).unwrap();
    asked.answer(format!("\r\n{}{body}", asked.names["SCRIPT_FILENAME"]));
}

fn program(place: &Place, release: &str) -> String {
    let path = place.0.join(format!("releases/{release}/public/index.php"));
    path.to_str().unwrap().to_owned()
}

fn reload(proxy: &Proxy, public: &Path, socket: &Path) {
    let path = file("next.toml");
    write_config(&path, &config(public, socket, ""));
    proxy.live.reload(&path).unwrap();
}

/// Each pool can have a user, a version and settings of its own.
#[test]
fn a_new_socket_never_gets_the_old_program() {
    let place = Place::new();
    let current = releases(&place);
    let public = current.join("public");
    place.write("releases/1/public/app.css", "body {}");
    let (old, new) = (Fpm::start(1, runs), Fpm::start(1, runs));
    let proxy = Proxy::serve(&config(&public, &old.socket, ""), PATIENCE);
    let mut client = proxy.connect();
    // The next release is not complete, so the last one stays, with its pool.
    fs::remove_file(program(&place, "2")).unwrap();
    point(&current, "releases/2");
    for _ in 0..2 {
        reload(&proxy, &public, &new.socket);
        assert_eq!(client.ask(get("/")), (200, program(&place, "1")));
    }
    assert_eq!((old.connections(), new.connections()), (2, 0));
    // Now that one is gone too. Its files are still there.
    fs::remove_file(program(&place, "1")).unwrap();
    reload(&proxy, &public, &new.socket);
    assert_eq!(client.ask(get("/")).0, 502);
    assert_eq!(client.ask(get("/app.css")), (200, "body {}".into()));
    assert_eq!((old.connections(), new.connections()), (2, 0));
    place.write("releases/2/public/index.php", "<?php");
    reload(&proxy, &public, &new.socket);
    assert_eq!(client.ask(get("/")), (200, program(&place, "2")));
    assert_eq!((old.connections(), new.connections()), (2, 1));
}

/// A script can work for a long time before it answers.
#[test]
fn a_form_that_php_has_takes_no_room_any_more() {
    let place = Place::new();
    let (go, wait) = channel();
    let wait = Mutex::new(wait);
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        wait.lock().unwrap().recv().unwrap();
        asked.answer("\r\ndone");
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    client.send(post("Content-Length: 60000\r\n", &"x".repeat(50_000)));
    eventually("a part of it is there", || proxy.load.for_php.count() == 50_000);
    client.send("x".repeat(10_000));
    eventually("PHP has it", || proxy.load.for_php.count() == 0);
    go.send(()).unwrap();
    assert_eq!(client.response(), Some((200, "done".into())));
}

/// A link to the socket or on the way to it moves only with a reload, as with the folder.
#[test]
fn a_socket_below_the_release_belongs_to_it() {
    let place = Place::short();
    let current = releases(&place);
    let (public, socket) = (current.join("public"), current.join("php.sock"));
    let pool = |release: u8| place.0.join(format!("releases/{release}/php.sock"));
    let one = Fpm::start_on(&pool(1), 1, runs);
    let proxy = Proxy::serve(&config(&public, &socket, ""), PATIENCE);
    let mut client = proxy.connect();
    client.send(post("Content-Length: 3\r\n", "a"));
    eventually("a part of it is there", || proxy.load.for_php.count() == 1);
    point(&current, "releases/2");
    // The next pool does not listen yet.
    reload(&proxy, &public, &socket);
    client.send("bc");
    assert_eq!(client.response(), Some((200, program(&place, "1") + "abc")));
    client.send(get("/"));
    eventually("it waits for the next pool", || proxy.load.waiting.count() == 1);
    // Without a reload, nothing leads back.
    point(&current, "releases/1");
    let two = Fpm::start_on(&pool(2), 1, runs);
    assert_eq!(client.response(), Some((200, program(&place, "2"))));
    assert_eq!((one.connections(), two.connections()), (1, 1));
    fs::remove_dir_all(&place.0).unwrap();
}

/// Whoever can write on the way to a socket could put the one of another site there.
#[test]
fn a_socket_where_others_can_write_gets_nothing() {
    let place = Place::short();
    let public = releases(&place).join("public");
    let [first, second] = [1, 2].map(|number| place.0.join(format!("releases/{number}")));
    let good = Fpm::start_on(&first.join("a"), 1, echo);
    let loose = Fpm::start_on(&second.join("a"), 1, echo);
    allow(&second, 0o777);
    let problem = |proxy: &Proxy| {
        let revision = proxy.live.current();
        let problem = revision.folders().problems().first();
        problem.map(ToString::to_string).unwrap_or_default()
    };
    let expected = format!(
        "Site example.com: the socket {0:?} is not used: others than the owner may write in {1:?}. \
         Each folder and link on the way to a socket has to belong to root or to the user of Pitu, \
         and nobody else may write there. The site ",
        loose.socket, second
    );

    // At the start there is nothing else.
    let proxy = Proxy::serve(&config(&public, &loose.socket, ""), PATIENCE);
    assert!(problem(&proxy).starts_with(&expected), "{}", problem(&proxy));
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")).0, 502);
    reload(&proxy, &public, &good.socket);
    assert_eq!(problem(&proxy), "");
    assert_eq!(client.ask(get("/")).0, 200);
    // Later, the site keeps what it had.
    reload(&proxy, &public, &loose.socket);
    let kept = expected.clone() + "keeps the last folder and socket that worked.";
    assert_eq!(problem(&proxy), kept);
    assert_eq!(client.ask(get("/")).0, 200);
    // Not if others can write there now.
    allow(&first, 0o775);
    reload(&proxy, &public, &good.socket);
    assert!(problem(&proxy).contains(first.to_str().unwrap()), "{}", problem(&proxy));
    assert_eq!(client.ask(get("/")).0, 502);
    assert_eq!((good.connections(), loose.connections()), (2, 0));
    fs::remove_dir_all(&place.0).unwrap();
}

#[test]
fn a_request_never_reaches_the_socket_of_another_site() {
    let lost = "Site example.com: its socket belongs to another site now (502)";
    let without = "Site example.com: the socket or the public folder with its index.php cannot be \
                   used, see the last reload (502)";
    for (next, status, line) in [
        ("another pool", 200, None),
        ("a release without a program", 502, Some(without)),
        ("an application", 502, Some(lost)),
        ("nothing", 502, Some(lost)),
    ] {
        let place = Place::new();
        let current = releases(&place);
        let public = current.join("public");
        let (old, new) = (Fpm::start(1, runs), Fpm::start(1, runs));
        let proxy = Proxy::serve(&config(&public, &old.socket, ""), PATIENCE);
        let mut client = proxy.connect();
        client.send(post("Content-Length: 3\r\n", "a"));
        eventually("a part of it is there", || proxy.load.for_php.count() == 1);

        // Another site gets the socket.
        point(&current, "releases/2");
        if next == "a release without a program" {
            fs::remove_file(program(&place, "2")).unwrap();
        }
        let site = match next {
            "an application" => "[[sites]]\nhost = 'example.com'\nport = 1\n".to_owned(),
            "nothing" => String::new(),
            _ => config(&public, &new.socket, ""),
        };
        let other = config(&place.0.join("releases/1/public"), &old.socket, "");
        let other = other.replace("example.com", "example.org");
        let path = file("next.toml");
        write_config(&path, &(site + &other));
        proxy.live.reload(&path).unwrap();
        client.send("bc");
        let answer = client.response().unwrap();
        assert_eq!(answer.0, status, "{next}");
        if status == 200 {
            assert_eq!(answer.1, program(&place, "2") + "abc");
        }
        proxy.assert_log(line.as_slice());
        assert_eq!(old.connections(), 0, "{next}");
        if next == "a release without a program" {
            assert_eq!(client.ask(get("/")).0, 502);
        }
        let request = get("/").replace("example.com", "example.org");
        assert_eq!(client.ask(request), (200, program(&place, "1")), "{next}");
        assert_eq!((old.connections(), new.connections()), (1, usize::from(status == 200)));
    }
}

#[test]
fn a_release_with_a_new_name_is_found_there() {
    let place = Place::new();
    let current = releases(&place);
    let public = current.join("public");
    let fpm = Fpm::start(1, runs);
    let proxy = Proxy::serve(&config(&public, &fpm.socket, ""), PATIENCE);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")), (200, program(&place, "1")));
    fs::rename(place.0.join("releases/1"), place.0.join("releases/1-final")).unwrap();
    point(&current, "releases/1-final");
    reload(&proxy, &public, &fpm.socket);
    assert_eq!(client.ask(get("/")), (200, program(&place, "1-final")));
}

#[test]
fn a_form_that_arrives_during_a_reload_stays_with_its_release() {
    let place = Place::new();
    let current = releases(&place);
    let public = current.join("public");
    let (old, new) = (Fpm::start(1, runs), Fpm::start(1, runs));
    let proxy = Proxy::serve(&config(&public, &old.socket, ""), PATIENCE);
    let mut client = proxy.connect();
    client.send(post("Content-Length: 3\r\n", "a"));
    eventually("a part of it is there", || proxy.load.for_php.count() == 1);
    point(&current, "releases/2");
    reload(&proxy, &public, &new.socket);
    client.send("bc");
    let expected = program(&place, "1") + "abc";
    assert_eq!(client.response(), Some((200, expected)));
    assert_eq!(client.ask(get("/")), (200, program(&place, "2")));
    assert_eq!((old.connections(), new.connections()), (1, 1));
}

#[test]
fn a_request_that_waits_takes_the_new_socket_and_the_new_folder_together() {
    let place = Place::new();
    let current = releases(&place);
    let public = current.join("public");
    let old = socket();
    let proxy = Proxy::serve(&config(&public, &old, ""), PATIENCE);
    let mut client = proxy.connect();
    client.send(post("Content-Length: 3\r\n", "abc"));
    eventually("it waits", || proxy.load.waiting.count() == 1);
    let fpm = Fpm::start(1, |asked| {
        let (body, _) = asked.body();
        asked.say("\r\n");
        asked.say(asked.names["SCRIPT_FILENAME"].clone());
        asked.say(body);
        asked.end();
    });
    point(&current, "releases/2");
    let path = file("next.toml");
    write_config(&path, &config(&public, &fpm.socket, ""));
    proxy.live.reload(&path).unwrap();
    let expected = place.0.join("releases/2/public/index.php");
    let expected = format!("{}abc", expected.display());
    assert_eq!(client.response(), Some((200, expected)));
    assert_eq!(fpm.connections(), 1);
}

#[test]
fn a_line_of_php_for_the_log_stays_whole_in_two_records() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        asked.complain(b"PHP message: no caf\xc3");
        asked.say("\r\nhello");
        thread::sleep(Duration::from_millis(200));
        asked.complain(b"\xa9 today\nand the last one ");
        thread::sleep(Duration::from_millis(200));
        asked.complain("has no end");
        asked.end();
    });
    let proxy = place.serve(&fpm);
    assert_eq!(proxy.connect().ask(get("/")), (200, "hello".into()));
    assert_eq!(
        proxy.log_after_the_end(),
        [
            "Site example.com: PHP wrote: no café today",
            "Site example.com: PHP wrote: and the last one has no end",
        ]
    );
}

#[test]
fn what_php_writes_as_an_error_goes_to_the_log_and_not_to_the_visitor() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        asked.complain("PHP message: PHP Warning:  a \x1b[31mred\x1b[0m thing\n");
        asked.say("\r\nhel");
        asked.complain("PHP message: two\nlines\n\n");
        thread::sleep(Duration::from_millis(100));
        asked.say("lo");
        // Far more than one request may write.
        for _ in 0..100 {
            asked.complain(&("x".repeat(1000) + "\n"));
        }
        asked.end();
    });
    let proxy = place.serve(&fpm);
    assert_eq!(proxy.connect().ask(get("/")), (200, "hello".into()));
    proxy.assert_settles(0);
    let log = proxy.log_after_the_end();
    assert_eq!(
        log[..3],
        [
            "Site example.com: PHP wrote: PHP Warning:  a \\u{1b}[31mred\\u{1b}[0m thing",
            "Site example.com: PHP wrote: two",
            "Site example.com: PHP wrote: lines",
        ]
    );
    assert!(log.concat().len() < 9_000, "{}", log.concat().len());
}

/// Whoever waited for the end of the script would wait for its work after the answer too.
#[test]
fn an_answer_is_complete_with_the_length_that_it_announced() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        asked.say("Content-Length: 5\r\n\r\nhello");
        // It dies without reporting an end.
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    for _ in 0..2 {
        assert_eq!(client.ask(get("/")), (200, "hello".into()));
    }
    drop(client);
    proxy.assert_settles(0);
}

#[test]
fn a_script_that_works_on_after_its_answer_is_not_stopped() {
    let place = Place::new();
    let (go, waits) = channel::<()>();
    let (done, ends) = channel();
    let both = Mutex::new((waits, done));
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        asked.say("Content-Length: 5\r\n\r\nhello");
        let both = both.lock().unwrap();
        both.0.recv_timeout(PATIENCE).unwrap();
        // A write to a closed connection would end a real script.
        both.1.send(asked.say("more") && asked.say("and more")).unwrap();
        asked.end();
    });
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")), (200, "hello".into()));
    drop(client);
    eventually("the visitor is gone", || proxy.load.connections.count() == 0);
    go.send(()).unwrap();
    assert_eq!(ends.recv_timeout(PATIENCE), Ok(true));
    proxy.assert_settles(0);
}

/// The visitor has everything, and PHP still has something to do.
#[test]
fn work_after_an_answer_takes_no_place_of_the_visitor() {
    let place = Place::new();
    let (go, waits) = channel::<()>();
    let waits = Mutex::new(waits);
    let fpm = Fpm::start(2, move |asked| {
        if asked.names["REQUEST_URI"] == "/next" {
            asked.say("\r\nnext");
            return asked.end();
        }
        // It does not even read a form.
        asked.say(format!("Content-Length: {}\r\n\r\n", asked.names["HTTP_X_SIZE"]));
        asked.say("hello".repeat(asked.names["HTTP_X_SIZE"].parse::<usize>().unwrap() / 5));
        waits.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        asked.end();
    });
    let own = "[server]\nmax_requests_per_ip = 1\n".to_owned() + &place.config(&fpm.socket);
    let proxy = Proxy::serve(&own, PATIENCE);
    let mut client = proxy.connect();
    let form = "x".repeat(60_000);
    for (size, body) in [(5, ""), (0, ""), (5, &*form)] {
        let headers = format!("X-Size: {size}\r\nContent-Length: {}\r\n", body.len());
        let hello = "hello".repeat(size / 5);
        assert_eq!(client.ask(post(&headers, body)), (200, hello), "{headers}");
        eventually("the place is free", || proxy.load.requests.count() == 0);
        assert_eq!(client.ask(get("/next")), (200, "next".into()), "{headers}");
        assert_eq!(proxy.load.upstreams.count(), 1, "{headers}");
        go.send(()).unwrap();
        eventually("the work is over", || proxy.load.upstreams.count() == 0);
    }
    drop(client);
    proxy.assert_settles(0);
}

/// `response_seconds` is for the head of an answer, and this one has left.
#[test]
fn work_after_an_answer_has_a_time_of_its_own() {
    let place = Place::new();
    for (limit, is_done) in [("response_seconds = 1", true), ("stream_idle_seconds = 1", false)] {
        let (done, ends) = channel();
        let done = Mutex::new(done);
        let fpm = Fpm::start(1, move |asked| {
            asked.body();
            asked.say("Content-Length: 5\r\n\r\nhello");
            thread::sleep(Duration::from_millis(2500));
            done.lock().unwrap().send(asked.say("more") && asked.say("and more")).unwrap();
            asked.end();
        });
        let public = place.0.join("public");
        let proxy = Proxy::serve(&config(&public, &fpm.socket, limit), PATIENCE);
        assert_eq!(proxy.connect().ask(get("/")), (200, "hello".into()));
        assert_eq!(ends.recv_timeout(PATIENCE), Ok(is_done), "{limit}");
        proxy.assert_settles(0);
    }
}

#[test]
fn a_stop_waits_for_work_after_an_answer() {
    let place = Place::new();
    // The time for the stop, how many connections it cuts off, and the answer.
    for (time, cut_off, page) in [
        (PATIENCE, 0, "hello"),
        (PATIENCE, 0, ""),
        (Duration::from_millis(500), 1, "hello"),
    ] {
        let (go, waits) = channel::<()>();
        let (done, ends) = channel();
        let both = Mutex::new((waits, done));
        let fpm = Fpm::start(1, move |asked| {
            asked.body();
            asked.say(format!("Content-Length: {}\r\n\r\n{page}", page.len()));
            let both = both.lock().unwrap();
            both.0.recv_timeout(PATIENCE).unwrap();
            both.1.send(asked.say("more") && asked.say("and more")).unwrap();
            asked.end();
        });
        let proxy = Proxy::serve(&place.config(&fpm.socket), time);
        assert_eq!(proxy.connect().ask(get("/")), (200, page.into()));
        eventually("the visitor is gone", || proxy.load.connections.count() == 0);
        let stopping = proxy.stop();
        if cut_off == 0 {
            thread::sleep(Duration::from_millis(300));
            assert!(!stopping.is_finished());
            go.send(()).unwrap();
            assert_eq!(stopping.join().unwrap(), 0);
        } else {
            assert_eq!(stopping.join().unwrap(), cut_off);
            go.send(()).unwrap();
        }
        assert_eq!(ends.recv_timeout(PATIENCE), Ok(cut_off == 0));
    }
}

#[test]
fn a_site_without_its_program_says_so() {
    let place = Place::new();
    let index = place.0.join("public/index.php");
    fs::remove_file(&index).unwrap();
    place.write("public/app.css", "body {}");
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let problems = |proxy: &Proxy| -> Vec<String> {
        let revision = proxy.live.current();
        revision.folders().problems().iter().map(ToString::to_string).collect()
    };
    let public = place.0.join("public");
    let expected = |why: &str| {
        let start = format!("Site example.com: the public folder \"{}\"", public.display());
        format!("{start} is not used: it has no index.php, or that is a link. {why}")
    };
    let until = "The site answers with 502 until a reload finds this solved.";
    assert_eq!(problems(&proxy), [expected(until)]);
    let mut client = proxy.connect();
    assert_eq!(client.ask(get("/")).0, 502);
    proxy.assert_log(&[
        "Site example.com: the socket or the public folder with its index.php cannot be used, \
         see the last reload (502)",
    ]);
    assert_eq!(fpm.connections(), 0);

    place.write("public/index.php", "<?php");
    let path = file("next.toml");
    write_config(&path, &place.config(&fpm.socket));
    proxy.live.reload(&path).unwrap();
    assert_eq!(problems(&proxy), [""; 0]);
    assert_eq!(client.ask(get("/")), (200, "page".into()));
    // The folder is the same one, so there is no older program that could go on.
    fs::remove_file(&index).unwrap();
    symlink("app.css", &index).unwrap();
    proxy.live.reload(&path).unwrap();
    let files = "The site keeps the files of the last folder that worked, and answers the rest \
                 with 502 until a reload finds this solved.";
    assert_eq!(problems(&proxy), [expected(files)]);
    assert_eq!(client.ask(get("/")).0, 502);
    assert_eq!(client.ask(get("/app.css")), (200, "body {}".into()));
    assert_eq!(fpm.connections(), 1);
}

#[test]
fn a_visitor_with_http_1_0_gets_a_whole_answer() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    let mut client: Wire = proxy.connect();
    client.send("GET / HTTP/1.0\r\nHost: example.com\r\n\r\n");
    assert_eq!(client.response(), Some((200, "page".into())));
    assert_eq!(fpm.seen()[0]["SERVER_PROTOCOL"], "HTTP/1.0");
}
