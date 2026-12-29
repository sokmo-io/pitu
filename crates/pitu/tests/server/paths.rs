//! A block is decided before any of the three ways to serve a site.

use std::thread::sleep;
use std::time::Duration;

use crate::fpm::{Asked, Fpm};
use crate::frames::{Http2, fields};
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, eventually, file, free_port, get, is_closed, is_own, site, status, write_config,
};

const BLOCK: &str = "[[sites.paths]]\nprefix = '/private'\nblock = true\n";

#[test]
fn paths_block_files_and_php() {
    let place = Place::new();
    place.write("public/private/app.css", "body {}");
    let fpm = Fpm::page(1, "page");
    let proxy = Proxy::serve(&(place.config(&fpm.socket) + BLOCK), PATIENCE);
    for path in [
        "/private/app.css",
        "/private%2Fform",
        "/index.php/private",
        "//index%2Ephp/private/form",
        "//x/private",
    ] {
        let mut client = proxy.connect();
        client.send(get(path));
        assert_eq!(status(&client.head().unwrap()), 404);
    }
    assert_eq!(fpm.connections(), 0);
}

#[test]
fn paths_block_an_upgrade_and_leave_other_targets_alone() {
    let app = App::echo("");
    let proxy = Proxy::serve(&(site(app.port, "") + BLOCK), PATIENCE);
    // As a URL without a scheme, and as a Laravel behind a port reads it.
    for path in ["//x/private", r"/\x/private", "/index.php/private"] {
        let mut client = proxy.connect();
        client.send(get(path));
        assert_eq!(status(&client.head().unwrap()), 404, "{path}");
    }
    let mut client = proxy.connect();
    client.send("GET /private/chat HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    assert_eq!(status(&client.head().unwrap()), 404);
    assert_eq!(app.connections(), 0);
    let mut client = proxy.connect();
    client.send(get("/a%2Fb//?next=/private"));
    assert_eq!(status(&client.head().unwrap()), 200);
    assert!(app.heads()[0].starts_with("GET /a%2Fb//?next=/private HTTP/1.1\r\n"));
}

#[test]
fn paths_on_http2_refuse_only_the_blocked_stream() {
    let app = App::echo("");
    let certificates = Certificates::new("paths");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&(site(app.port, "") + BLOCK), certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    for (method, path, expected) in [
        ("GET", "/private", 404),
        ("POST", "/%70rivate%5Cform", 404),
        ("HEAD", "/private/./", 400),
        ("GET", "//x/private", 404),
        ("GET", "/a%2Fb//?next=/private", 200),
    ] {
        let stream = http2.get(&fields(method, path));
        assert_eq!(http2.answer(stream).status, Some(expected));
    }
    let heads = app.heads();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].starts_with("GET /a%2Fb//?next=/private HTTP/1.1\r\n"));
}

#[test]
fn path_port_receives_the_original_target_and_uses_the_path_limit() {
    let main = App::echo("");
    let other = App::echo("");
    let rules = format!(
        "[[sites.paths]]\nprefix = '/app'\nport = {}\nlimits.body_mib = 1\n",
        other.port
    );
    let proxy = Proxy::serve(&(site(main.port, "") + &rules), PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/%61pp%2Fchat//?x=%2F"));
    assert_eq!(status(&client.head().unwrap()), 200);
    assert!(other.heads()[0].starts_with("GET /%61pp%2Fchat//?x=%2F HTTP/1.1\r\n"));
    let mut client = proxy.connect();
    client.send("POST /app HTTP/1.1\r\nHost: example.com\r\nContent-Length: 1048577\r\n\r\n");
    assert_eq!(status(&client.head().unwrap()), 413);
    assert_eq!(other.heads().len(), 1);
    assert_eq!(main.connections(), 0);
}

#[test]
fn a_chunked_upload_obeys_the_inherited_path_limit() {
    let main = App::echo("");
    let other = App::echo("");
    let rules = format!(
        "[[sites.paths]]\nprefix = '/app'\nlimits.body_mib = 1\n\
        [[sites.paths]]\nexact = '/app/send'\nport = {}\n",
        other.port
    );
    let proxy = Proxy::serve(&(site(main.port, "") + &rules), PATIENCE);
    let mut client = proxy.connect();
    let head = "POST /app/send HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n";
    let chunk = format!("10000\r\n{}\r\n", "a".repeat(1 << 16));
    client.send(format!("{head}{}1\r\na\r\n0\r\n\r\n", chunk.repeat(16)));
    assert_eq!(status(&client.head().unwrap()), 413);
    assert_eq!(main.connections(), 0);
}

#[test]
fn a_php_site_can_send_one_path_to_an_http_application() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let app = App::echo("other");
    let rules = format!("[[sites.paths]]\nprefix = '/app'\nport = {}\n", app.port);
    let proxy = Proxy::serve(&(place.config(&fpm.socket) + &rules), PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/app"));
    assert_eq!(client.response().unwrap().1, "other");
    assert_eq!(fpm.connections(), 0);
}

/// A path rule for `/app` with these settings.
fn app_rule(settings: &str) -> String {
    format!("[[sites.paths]]\nprefix = '/app'\n{settings}\n")
}

#[test]
fn an_unused_connection_never_serves_another_port_of_the_site() {
    let main = App::echo("main");
    let other = App::echo("other");
    let rules = app_rule(&format!("port = {}", other.port));
    let proxy = Proxy::on_cores(1, &(site(main.port, "") + &rules), PATIENCE);
    let mut client = proxy.connect();
    for _ in 0..3 {
        assert_eq!(client.ask(get("/app")).1, "other");
        assert_eq!(client.ask(get("/")).1, "main");
    }
}

#[test]
fn a_request_that_waits_for_a_path_port_does_not_reach_its_next_site() {
    let main = App::echo("main");
    let port = free_port();
    let rules = app_rule(&format!("port = {port}"));
    let proxy = Proxy::serve(&(site(main.port, "") + &rules), PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/app"));
    eventually("the request waits", || proxy.load.waiting.count() == 1);
    let next = file("path-port-moves.toml");
    let another = format!("[[sites]]\nhost = 'other.example.com'\nport = {port}\n");
    write_config(&next, &(site(main.port, "") + &another));
    proxy.live.reload(&next).unwrap();
    let other = App::echo_on(port, "other");
    assert_eq!(status(&client.head().unwrap()), 502);
    // Pitu may connect before it looks who has the port now, but it sends nothing.
    assert_eq!(other.heads().len(), 0);
}

#[test]
fn path_body_limits_hold_for_php_and_over_http2() {
    let place = Place::new();
    let fpm = Fpm::page(1, "page");
    let app = App::echo("");
    let certificates = Certificates::new("path-limits");
    let client = certificates.issue("example.com", &["example.com"]);
    let rules = format!(
        "[[sites.paths]]\nprefix = '/small'\nlimits.body_mib = 1\n{}",
        app_rule(&format!("port = {}\nlimits.body_mib = 1", app.port))
    );
    let config = place.config(&fpm.socket) + &rules;
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let body = vec![b'a'; (1 << 20) + 1];
    for path in ["/small", "//x/small", "/index.php/small", "/app", "//x/app"] {
        let mut http2 = Http2::open(&client, &proxy);
        let stream = http2.start(&fields("POST", path));
        http2.upload(stream, &body);
        assert_eq!(http2.answer(stream).status, Some(413), "{path}");
    }
    assert_eq!(fpm.connections(), 0);
}

#[test]
fn a_path_can_wait_less_for_an_answer() {
    let app = App::start(|wire, _| {
        // Until Pitu gives up.
        let _ = wire.exactly(1);
        false
    });
    let place = Place::new();
    let fpm = Fpm::start(1, Asked::wait_for_close);
    let rule = app_rule("limits.response_seconds = 1");
    for of_site in [site(app.port, ""), place.config(&fpm.socket)] {
        let proxy = Proxy::serve(&(of_site + &rule), PATIENCE);
        let mut client = proxy.connect();
        client.send(get("/app"));
        assert_eq!(status(&client.head().unwrap()), 504);
    }
}

#[test]
fn a_quiet_websocket_has_the_idle_limit_of_its_path() {
    if !is_own() {
        return;
    }
    for (of_site, of_path, ends) in [(60, 1, true), (1, 60, false)] {
        let main = App::echo("");
        let sockets = App::start(|wire, _| {
            wire.send("HTTP/1.1 101 Sure\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\nhello");
            let _ = wire.exactly(1).map(|byte| wire.send(byte));
            let _ = wire.exactly(1);
            false
        });
        let settings = format!("port = {}\nlimits.stream_idle_seconds = {of_path}", sockets.port);
        let limits = format!("stream_idle_seconds = {of_site}");
        let config = site(main.port, &limits) + &app_rule(&settings);
        let proxy = Proxy::serve(&config, PATIENCE);
        let mut client = proxy.connect();
        client.send("GET /app/x HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
        assert_eq!(status(&client.head().unwrap()), 101);
        assert_eq!(client.exactly(5).unwrap(), b"hello");
        if ends {
            let error = client.exactly(1).unwrap_err();
            assert!(is_closed(&error), "{error}");
        } else {
            sleep(Duration::from_secs(4));
            client.send("a");
            assert_eq!(client.exactly(1).unwrap(), b"a");
        }
        assert_eq!(main.connections(), 0);
    }
}
