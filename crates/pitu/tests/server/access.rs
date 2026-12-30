//! A refusal needs only the head, whichever engine serves the site.

use crate::fpm::Fpm;
use crate::frames::{Http2, fields};
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, file, get, header, site, status, write_config};

const RULES: &str = "access.allow = ['192.0.2.1']\n[[sites.paths]]\nexact = '/up'\npublic = true\n";

#[test]
fn access_precedes_files_php_and_buffering_an_upload() {
    let place = Place::new();
    place.write("public/private/app.css", "body {}");
    let fpm = Fpm::page(1, "page");
    let proxy = Proxy::serve(&(place.config(&fpm.socket) + RULES), PATIENCE);
    for head in [
        get("/private/app.css"),
        "GET /private/app.css HTTP/1.1\r\nHost: example.com\r\nIf-None-Match: *\r\n\r\n".into(),
        get("/index.php/private"),
        "POST /private HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2097152\r\nExpect: 100-continue\r\n\r\n".into(),
    ] {
        let mut client = proxy.connect();
        client.send(head);
        let answer = client.head().unwrap();
        assert_eq!(status(&answer), 403);
        assert_eq!(header(&answer, "x-content-type-options"), Some("nosniff"));
    }
    assert_eq!(fpm.connections(), 0);
}

#[test]
fn access_stops_a_forged_upgrade_and_only_a_trusted_peer_can_name_a_visitor() {
    let app = App::echo("");
    let text = site(app.port, "") + RULES;
    let proxy = Proxy::serve(&text, PATIENCE);
    let mut client = proxy.connect();
    client.send("GET /chat HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nX-Forwarded-For: 192.0.2.1\r\n\r\n");
    assert_eq!(status(&client.head().unwrap()), 403);
    assert_eq!(app.connections(), 0);
    let next = file("trusted-access.toml");
    let trust = "trusted_proxies = {from = ['front'], header = 'x-forwarded-for'}\n";
    write_config(
        &next,
        &format!(
            "[networks]\nfront = ['127.0.0.1']\n{}{trust}{RULES}",
            site(app.port, "")
        ),
    );
    proxy.live.reload(&next).unwrap();
    let mut client = proxy.connect();
    client.send("GET / HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: 192.0.2.1\r\n\r\n");
    assert_eq!(status(&client.head().unwrap()), 200);
}

#[test]
fn a_refusal_says_too_that_the_proxy_did_not_name_the_visitor() {
    let config = format!(
        "[networks]\nfront = ['127.0.0.1']\n{}{}{RULES}",
        site(crate::support::free_port(), ""),
        "trusted_proxies = {from = ['front'], header = 'x-forwarded-for'}\n"
    );
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut client = proxy.connect();
    client.send(get("/"));
    assert_eq!(status(&client.head().unwrap()), 403);
    let log = proxy.log_after_the_end();
    let line = "Site example.com: a trusted proxy did not say who the visitor is";
    assert!(log.len() == 1 && log[0].starts_with(line), "{log:?}");
}

#[test]
fn access_on_an_open_http2_connection_follows_reload_without_waiting_for_data() {
    let app = App::echo("");
    let certificates = Certificates::new("access");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = site(app.port, "");
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let next = file("access-h2.toml");
    write_config(&next, &(config + "[[sites.paths]]\nprefix = '/'\n" + RULES));
    proxy.live.reload(&next).unwrap();
    let stream = http2.start(&fields("POST", "/%75p"));
    assert_eq!(http2.first_status(stream), Some(403));
    assert_eq!(http2.status(&fields("GET", "/up")), Some(200));
    assert_eq!(app.heads().len(), 2);
}

#[test]
fn sensitive_paths_precede_public_files_php_and_uploads() {
    let place = Place::new();
    place.write("public/composer.json", "{}");
    let fpm = Fpm::page(1, "page");
    let proxy = place.serve(&fpm);
    for head in [
        get("/composer.json"),
        get("/index.php/storage/logs/app.log"),
        "POST /%2eENV HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2097152\r\nExpect: 100-continue\r\n\r\n".into(),
    ] {
        let mut client = proxy.connect();
        client.send(head);
        assert_eq!(status(&client.head().unwrap()), 404);
    }
    assert_eq!(fpm.connections(), 0);
    assert_eq!(proxy.connect().ask(get("/index.php")), (200, "page".into()));
}

#[test]
fn sensitive_paths_leave_unrelated_odd_requests_with_the_application() {
    let app = App::echo("");
    let proxy = Proxy::serve(&site(app.port, ""), PATIENCE);
    for path in [
        "/index.php",
        "/index%2ephp",
        "//host/.env",
        "/%zz/.git",
        "/a/../composer.lock",
    ] {
        let mut client = proxy.connect();
        client.send(get(path));
        assert_eq!(status(&client.head().unwrap()), 404, "{path}");
    }
    let mut client = proxy.connect();
    client.send("GET /.git/chat HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    assert_eq!(status(&client.head().unwrap()), 404);
    assert_eq!(app.connections(), 0);
    for path in ["/a/../b", "/%zz"] {
        assert_eq!(proxy.connect().ask(get(path)).0, 200);
        assert!(
            app.heads()
                .last()
                .unwrap()
                .starts_with(&format!("GET {path} HTTP/1.1\r\n"))
        );
    }
}

#[test]
fn sensitive_paths_use_no_rate_allowance_and_follow_reload_on_http2() {
    let app = App::echo("");
    let certificates = Certificates::new("sensitive-paths");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = site(app.port, "");
    let rate = "rate={requests=1,per_seconds=3600,burst=0}\n";
    let proxy = Proxy::secured(&(config.clone() + rate), certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields("GET", "/.env")), Some(404));
    assert_eq!(http2.status(&fields("GET", "/up")), Some(200));
    assert_eq!(http2.status(&fields("GET", "/.env")), Some(404));
    let next = file("sensitive-paths-reload.toml");
    write_config(&next, &(config + "sensitive_paths=false\n"));
    proxy.live.reload(&next).unwrap();
    assert_eq!(http2.status(&fields("GET", "/.env")), Some(200));
    assert_eq!(app.heads().len(), 2);
}
