//! A block is decided before any of the three ways to serve a site.

use crate::fpm::Fpm;
use crate::frames::{Http2, fields};
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, get, site, status};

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
