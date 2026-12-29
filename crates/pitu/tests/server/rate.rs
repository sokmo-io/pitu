//! Admission precedes the upload and applies on an already open connection.

use crate::frames::{Http2, fields};
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, file, get, header, site, status, write_config};

const ONE: &str = "rate = { requests = 1, per_seconds = 3600, burst = 0 }\n";

#[test]
fn rate_uses_the_visitor_and_refuses_before_continue() {
    let app = App::echo("");
    let config = format!(
        "[networks]\nfront=['127.0.0.1']\n{}trusted_proxies={{from=['front'],header='x-forwarded-for'}}\n{ONE}access.deny=['192.0.2.1']\n[[sites.paths]]\nexact='/up'\npublic=true",
        site(app.port, "")
    );
    let proxy = Proxy::on_cores(2, &config, PATIENCE);
    for (path, ip, code) in [
        ("/", "192.0.2.1", 403),
        ("/up", "192.0.2.1", 200),
        ("/up", "::ffff:192.0.2.1", 429),
        ("/", "2001:db8::1", 200),
        ("/", "2001:db8::2", 429),
        ("/", "2001:db8:0:1::1", 200),
    ] {
        let mut wire = proxy.connect();
        let (method, extra) = if code == 429 {
            (
                "POST",
                "Content-Length: 999999999\r\nExpect: 100-continue\r\n",
            )
        } else {
            ("GET", "")
        };
        wire.send(format!(
            "{method} {path} HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: {ip}\r\n{extra}\r\n"
        ));
        let answer = wire.head().unwrap();
        assert_eq!(status(&answer), code, "{ip}");
        if code == 429 {
            let wait = header(&answer, "retry-after")
                .unwrap()
                .parse::<u32>()
                .unwrap();
            assert!((1..=3600).contains(&wait));
            assert_eq!(header(&answer, "x-content-type-options"), Some("nosniff"));
        }
    }
    assert_eq!(app.heads().len(), 3);
}

#[test]
fn rate_spelling_and_redirects_share_only_the_site_charge() {
    let app = App::echo("");
    let config = site(app.port, "")
        + &ONE.replace("burst = 0", "burst = 1")
        + "[[sites.paths]]\nprefix='/login'\n"
        + ONE;
    let proxy = Proxy::serve(&config, PATIENCE);
    for (request, code) in [
        (get("/").replace("example.com", "www.example.com"), 308),
        (get("/index.php/login"), 200),
        (get("//host/%6cogin/"), 429),
        (get("/other"), 200),
        (get("/other"), 429),
    ] {
        let mut client = proxy.connect();
        client.send(request);
        assert_eq!(status(&client.head().unwrap()), code);
    }
    assert_eq!(app.heads().len(), 2);
}

#[test]
fn rate_survives_reload_on_an_open_http2_connection() {
    let app = App::echo("");
    let certificates = Certificates::new("rate");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = site(app.port, "");
    let proxy = Proxy::secured(&(config.clone() + ONE), certificates.path(), PATIENCE);
    let mut http2 = Http2::open(&client, &proxy);
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let next = file("rate-h2.toml");
    write_config(&next, &(config + ONE + "response.compress=false"));
    proxy.live.reload(&next).unwrap();
    let stream = http2.start(&fields("POST", "/"));
    assert_eq!(http2.first_status(stream), Some(429));
    assert_eq!(app.heads().len(), 1);
}

#[test]
fn rate_refusals_that_nobody_finishes_leave_room_for_others() {
    let app = App::echo("");
    let certificates = Certificates::new("rate-room");
    let client = certificates.issue("example.com", &["example.com"]);
    let config = format!(
        "[server]\nmax_connections = 3\n[networks]\nfront=['127.0.0.1']\n{}trusted_proxies={{from=['front'],header='x-forwarded-for'}}\n{ONE}",
        site(app.port, "")
    );
    let proxy = Proxy::secured(&config, certificates.path(), PATIENCE);
    let ask = |method, ip| {
        let mut all = fields(method, "/");
        all.push(("x-forwarded-for", ip));
        all
    };
    let mut other = Http2::open(&client, &proxy);
    assert_eq!(other.status(&ask("GET", "192.0.2.1")), Some(200));
    // No table for fields, so that each status comes in full, and no window: no byte of an
    // answer can leave. The uploads never come either.
    let mut crowd = Http2::with_settings(&client, &proxy, &[(1, 0), (4, 0)]);
    for _ in 0..10 {
        let stream = crowd.start(&ask("POST", "192.0.2.1"));
        assert_eq!(crowd.first_status(stream), Some(429));
    }
    assert_eq!(other.status(&ask("GET", "192.0.2.2")), Some(200));
}
