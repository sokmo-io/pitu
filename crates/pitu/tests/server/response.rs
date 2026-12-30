//! The same headers reach the visitor with either client and either visitor engine.
use crate::fpm::Fpm;
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{App, PATIENCE, Proxy, get, header, site, status};

const ASSET: &str = "/build/assets/app-BkX3f9aZ.js";
const YEAR: &str = "public, max-age=31536000, immutable";
const HSTS: &str = "strict-transport-security";

#[test]
fn the_application_keeps_even_empty_and_repeated_headers() {
    let app = App::start(|wire, _| {
        wire.send(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nServer: app\r\nServer: extra\r\n\
            Strict-Transport-Security: max-age=42\r\nX-Frame-Options: DENY\r\n\
            Referrer-Policy: no-referrer\r\nReferrer-Policy: origin\r\n\
            Cache-Control: private\r\nX-Content-Type-Options:\r\n\r\n",
        );
        true
    });
    let certificates = Certificates::new("response");
    let client = certificates.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let mut plain = proxy.connect();
    plain.send(get(ASSET));
    let redirect = plain.head().unwrap();
    assert_eq!(status(&redirect), 308);
    assert_eq!(header(&redirect, HSTS), None);
    assert_eq!(header(&redirect, "x-frame-options"), Some("SAMEORIGIN"));
    let mut tls = client.connect(&proxy, "example.com").unwrap();
    tls.send(get(ASSET));
    let head = tls.head().unwrap();
    assert_eq!(header(&head, HSTS), Some("max-age=42"));
    assert_eq!(header(&head, "server"), None);
    assert_eq!(header(&head, "cache-control"), Some("private"));
    assert_eq!(header(&head, "x-frame-options"), Some("DENY"));
    assert_eq!(header(&head, "x-content-type-options"), Some(""));
    let values: Vec<_> = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("referrer-policy"))
        .map(|(_, value)| value.trim())
        .collect();
    assert_eq!(values, ["no-referrer", "origin"]);
}

#[test]
fn neither_no_content_nor_a_revalidated_compressed_page_sends_a_length() {
    let app = App::start(|wire, head| {
        let code = if head.starts_with("GET /empty ") || head.starts_with("HEAD /empty ") {
            "204 No Content"
        } else {
            "304 Not Modified"
        };
        wire.send(format!(
            "HTTP/1.1 {code}\r\nContent-Length: 4096\r\nETag: \"page\"\r\n\r\n"
        ));
        true
    });
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    for (request, code) in [
        ("GET /empty", 204),
        ("GET /page", 304),
        ("HEAD /empty", 204),
    ] {
        client.send(format!(
            "{request} HTTP/1.1\r\nHost: example.com\r\nAccept-Encoding: gzip\r\nIf-None-Match: *\r\n\r\n"
        ));
        let head = client.head().unwrap();
        assert_eq!(status(&head), code);
        assert_eq!(header(&head, "content-length"), None, "{head}");
        assert_eq!(header(&head, "etag"), Some("\"page\""));
        assert!(header(&head, "date").is_some());
        if code == 304 {
            assert_eq!(header(&head, "vary"), Some("Accept-Encoding"));
        }
    }
}

#[test]
fn the_same_site_rules_cover_php_and_files() {
    let place = Place::new();
    place.write("public/build/assets/app-BkX3f9aZ.js", "old");
    place.write("public/new/app-BkX3f9aZ.js", "new");
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        asked.answer("Server: php\r\nX-Frame-Options: DENY\r\nContent-Type: text/plain\r\n\r\nphp");
    });
    let config =
        place.config(&fpm.socket) + "[sites.response]\nimmutable = ['/new']\nhsts_seconds = 9\n";
    let certs = Certificates::new("response-php");
    let client = certs.issue("example.com", &["example.com"]);
    let proxy = Proxy::secured(&config, certs.path(), PATIENCE);
    for (path, body, cache, frame) in [
        (ASSET, "old", None, "SAMEORIGIN"),
        ("/new/app-BkX3f9aZ.js", "new", Some(YEAR), "SAMEORIGIN"),
        ("/new/page-BkX3f9aZ.js", "php", Some(YEAR), "DENY"),
    ] {
        let mut tls = client.connect(&proxy, "example.com").unwrap();
        tls.send(get(path));
        let head = tls.head().unwrap();
        assert_eq!(status(&head), 200);
        assert_eq!(header(&head, HSTS), Some("max-age=9"));
        assert_eq!(header(&head, "server"), None);
        assert_eq!(header(&head, "x-frame-options"), Some(frame));
        assert_eq!(header(&head, "cache-control"), cache);
        assert_eq!(tls.body(&head).unwrap(), body.as_bytes());
    }
}

#[test]
fn plain_http_strips_hsts_and_only_caches_matching_assets() {
    let app = App::start(|wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Type: text/css\r\nStrict-Transport-Security: max-age=4\r\nServer: app\r\n\r\n");
        true
    });
    let proxy = Proxy::serve(&site(app.port, ""), PATIENCE);
    for (path, cache) in [
        (ASSET, Some(YEAR)),
        ("/build/manifest.json", None),
        ("/build/assets/app.js", None),
    ] {
        let mut plain = proxy.connect();
        plain.send(get(path));
        let head = plain.head().unwrap();
        assert_eq!(status(&head), 200);
        assert_eq!(header(&head, HSTS), None);
        assert_eq!(header(&head, "server"), None);
        assert_eq!(header(&head, "cache-control"), cache);
        assert_eq!(header(&head, "x-frame-options"), Some("SAMEORIGIN"));
    }
}

#[tokio::test]
async fn http2_uses_the_visitor_scheme_and_omits_the_length_on_204() {
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;

    let app = App::start(|wire, head| {
        if head.starts_with("HEAD /empty ") {
            wire.send("HTTP/1.1 204 No Content\r\nContent-Length: 4096\r\n\r\n");
            return true;
        }
        wire.send(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Type: text/css\r\nServer: app\r\nX-Frame-Options: DENY\r\n\r\n",
        );
        true
    });
    let certificates = Certificates::new("response-h2");
    let mut client = certificates.issue("example.com", &["example.com"]);
    client.protocols = &["h2"];
    let proxy = Proxy::secured(&site(app.port, ""), certificates.path(), PATIENCE);
    let visit = async {
        let stream = TcpStream::connect(proxy.https.unwrap()).await.unwrap();
        let tls = TlsConnector::from(client.config())
            .connect("example.com".try_into().unwrap(), stream)
            .await
            .unwrap();
        let (mut sender, connection) = h2::client::handshake(tls).await.unwrap();
        tokio::spawn(connection);
        let request = http::Request::get(format!("https://example.com{ASSET}"))
            .header("x-forwarded-proto", "http")
            .body(())
            .unwrap();
        let (response, _) = sender.send_request(request, true).unwrap();
        let answer = response.await.unwrap();
        assert_eq!(answer.status(), 200);
        let headers = answer.headers();
        assert_eq!(headers[HSTS], "max-age=31536000");
        assert_eq!(headers["cache-control"], YEAR);
        assert_eq!(headers["x-frame-options"], "DENY");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(
            headers["referrer-policy"],
            "strict-origin-when-cross-origin"
        );
        assert!(!headers.contains_key("server"));

        let request = http::Request::head("https://example.com/empty")
            .body(())
            .unwrap();
        let (response, _) = sender.send_request(request, true).unwrap();
        let answer = response.await.unwrap();
        assert_eq!(answer.status(), 204);
        assert!(
            !answer.headers().contains_key("content-length"),
            "{answer:?}"
        );
    };
    tokio::time::timeout(PATIENCE, visit).await.unwrap();
}

fn check_application_cache(proxy: &Proxy) {
    for (method, code, field, cache) in [
        ("GET", 200, "Content-Type: text/html", None),
        ("GET", 200, "X-Kind: unknown", None),
        (
            "GET",
            200,
            "Content-Type: Application/XHTML+XML; charset=utf-8",
            None,
        ),
        ("GET", 304, "ETag: \"script\"", None),
        ("GET", 200, "Set-Cookie: a=1", None),
        ("GET", 200, "Expires: 0", None),
        ("GET", 200, "Pragma: no-cache", None),
        ("POST", 200, "Content-Type: text/javascript", None),
        ("GET", 200, "Content-Type: text/javascript", Some(YEAR)),
        ("HEAD", 200, "Content-Type: text/javascript", Some(YEAR)),
        ("GET", 206, "Content-Type: text/javascript", Some(YEAR)),
    ] {
        let mut client = proxy.connect();
        client.send(format!(
            "{method} {ASSET} HTTP/1.1\r\nHost: example.com\r\nContent-Length: 0\r\n\
             X-Code: {code}\r\nX-Field: {field}\r\n\r\n"
        ));
        let head = client.head().unwrap();
        assert_eq!(status(&head), code, "{head}");
        assert_eq!(
            header(&head, "cache-control"),
            cache,
            "{method} {code} {field}"
        );
    }
}

#[test]
fn application_cache_depends_on_the_answer_and_method() {
    let app = App::start(|wire, request| {
        let code = header(request, "x-code").unwrap();
        let field = header(request, "x-field").unwrap();
        wire.send(format!(
            "HTTP/1.1 {code} Answer\r\n{field}\r\nContent-Length: 0\r\n\r\n"
        ));
        true
    });
    check_application_cache(&Proxy::serve(&site(app.port, ""), PATIENCE));
}

#[test]
fn php_cache_depends_on_the_answer_and_method() {
    let place = Place::new();
    let fpm = Fpm::start(1, |asked| {
        asked.body();
        let code = &asked.names["HTTP_X_CODE"];
        let field = &asked.names["HTTP_X_FIELD"];
        asked.answer(format!(
            "Status: {code} Answer\r\n{field}\r\nContent-Length: 0\r\n\r\n"
        ));
    });
    check_application_cache(&place.serve(&fpm));
}

#[test]
fn a_file_keeps_its_cache_policy_on_revalidation() {
    let place = Place::new();
    place.write(&format!("public{ASSET}"), "script");
    let fpm = Fpm::page(1, "missing");
    let proxy = place.serve(&fpm);
    let mut client = proxy.connect();
    client.send(format!(
        "GET {ASSET} HTTP/1.1\r\nHost: example.com\r\nIf-None-Match: *\r\n\r\n"
    ));
    let head = client.head().unwrap();
    assert_eq!(status(&head), 304);
    assert!(header(&head, "date").is_some());
    assert_eq!(header(&head, "cache-control"), Some(YEAR));
}

#[test]
fn hsts_follows_each_site_across_a_reload() {
    use crate::support::{file, write_config};

    let app = App::echo("ok");
    let shop = App::echo("shop");
    let config = |seconds: u32| {
        format!(
            "{}response.hsts_seconds = 60\n[[sites]]\nhost = 'shop.example.com'\n\
         port = {}\nresponse.hsts_seconds = {seconds}\n",
            site(app.port, ""),
            shop.port
        )
    };
    let certs = Certificates::new("response-reload");
    let first = certs.issue("example.com", &["example.com"]);
    let second = certs.issue("shop.example.com", &["shop.example.com"]);
    let proxy = Proxy::secured(&config(90), certs.path(), PATIENCE);
    let mut main = first.connect(&proxy, "example.com").unwrap();
    let mut store = second.connect(&proxy, "shop.example.com").unwrap();
    let mut check = |expected| {
        for (client, host, policy) in [
            (&mut main, "example.com", "max-age=60"),
            (&mut store, "shop.example.com", expected),
        ] {
            client.send(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
            let head = client.head().unwrap();
            assert_eq!(status(&head), 200);
            assert_eq!(header(&head, HSTS), Some(policy), "{host}");
            client.body(&head).unwrap();
        }
    };
    check("max-age=90");
    let next = file("hsts.toml");
    write_config(&next, &config(0));
    proxy.live.reload(&next).unwrap();
    check("max-age=0");
}
