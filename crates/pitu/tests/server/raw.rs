//! Requests that two servers could read differently, sent as raw bytes.

use crate::support::{App, Proxy, get, header, is_own_visitor};

const HIDDEN: &str = "GET /hidden HTTP/1.1\r\nHost: example.com\r\n\r\n";

/// Send bytes on one connection. Returns the status of every response until
/// the connection closes.
fn statuses_until_closed(proxy: &Proxy, request: &str) -> Vec<u16> {
    let mut client = proxy.connect();
    client.send(request);
    std::iter::from_fn(|| client.response())
        .map(|(status, _)| status)
        .collect()
}

#[test]
fn a_request_hidden_by_conflicting_lengths_never_reaches_the_application() {
    for (headers, body) in [
        (
            "Content-Length: 6\r\nTransfer-Encoding: chunked",
            "0\r\n\r\n",
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 6",
            "0\r\n\r\n",
        ),
        (
            "Content-Length: 4\r\nTransfer-Encoding: chunked",
            "3\r\nabc\r\n0\r\n\r\n",
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 4\r\nContent-Length: 5",
            "3\r\nabc\r\n0\r\n\r\n",
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: nonsense",
            "0\r\n\r\n",
        ),
    ] {
        let app = App::echo("");
        let proxy = Proxy::start(app.port);
        let request = format!(
            "POST /visible HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n\r\n{body}{HIDDEN}"
        );
        // One response, and then the connection closes.
        let statuses = statuses_until_closed(&proxy, &request);
        if is_own_visitor() {
            // RFC 9112, section 6.3, leaves the choice.
            assert_eq!(statuses, [400], "{headers}");
            assert_eq!(app.requests(), [""; 0], "{headers}");
            continue;
        }
        assert_eq!(statuses, [200], "{headers}");
        assert_eq!(app.requests(), ["POST /visible"], "{headers}");
        // The application gets one length, so it cannot disagree with Pitu.
        let head = &app.heads()[0];
        assert_eq!(header(head, "transfer-encoding"), Some("chunked"));
        assert_eq!(header(head, "content-length"), None);
    }
}

#[test]
fn refused_requests_close_the_connection_and_reach_no_application() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let host = "Host: example.com\r\n";
    for (status, request) in [
        // Refused by Pitu.
        (400, "GET / HTTP/1.1\r\n\r\n".to_owned()),
        (400, format!("GET / HTTP/1.1\r\n{host}{host}\r\n")),
        (
            400,
            "GET / HTTP/1.1\r\nHost: example.com/\r\n\r\n".to_owned(),
        ),
        (
            400,
            format!("GET http://example.net/ HTTP/1.1\r\n{host}\r\n"),
        ),
        (
            400,
            format!("GET / HTTP/1.1\r\n{host}Connection: host\r\n\r\n"),
        ),
        (400, format!("GET * HTTP/1.1\r\n{host}\r\n")),
        (
            421,
            "GET / HTTP/1.1\r\nHost: example.net\r\n\r\n".to_owned(),
        ),
        (
            501,
            format!("CONNECT example.com:443 HTTP/1.1\r\n{host}\r\n"),
        ),
        (
            501,
            format!("POST / HTTP/1.1\r\n{host}Transfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"),
        ),
        // Refused by the engine before the rest of Pitu sees them.
        (
            400,
            format!("POST / HTTP/1.1\r\n{host}Content-Length: 1\r\nContent-Length: 2\r\n\r\nab"),
        ),
        (
            400,
            format!("POST / HTTP/1.1\r\n{host}Content-Length: 1, 1\r\n\r\na"),
        ),
        (
            400,
            format!("POST / HTTP/1.1\r\n{host}Content-Length: +1\r\n\r\na"),
        ),
        (
            400,
            format!("POST / HTTP/1.1\r\n{host}Transfer-Encoding: identity\r\n\r\n"),
        ),
        (
            400,
            format!("POST / HTTP/1.1\r\n{host}Transfer-Encoding : chunked\r\n\r\n0\r\n\r\n"),
        ),
        (
            400,
            format!("POST / HTTP/1.0\r\n{host}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
        ),
        (400, format!("GET / HTTP/1.1\r\n{host} folded: 1\r\n\r\n")),
        (400, format!("GET / HTTP/1.1\r\n{host}X-Nul: a\0b\r\n\r\n")),
        (
            431,
            format!("GET / HTTP/1.1\r\n{host}{}\r\n", "X-A: 1\r\n".repeat(200)),
        ),
    ] {
        let statuses = statuses_until_closed(&proxy, &format!("{request}{HIDDEN}"));
        assert_eq!(statuses, [status], "{request:?}");
    }
    assert_eq!(app.requests(), [""; 0]);
}

#[test]
fn a_malformed_chunk_ends_the_request() {
    for chunk in [
        "zz\r\nabc\r\n0\r\n\r\n",
        "-3\r\nabc\r\n0\r\n\r\n",
        "3\r\nabcd\r\n0\r\n\r\n",
        "3\nabc\r\n0\r\n\r\n",
        "fffffffffffffffff\r\nabc\r\n0\r\n\r\n",
    ] {
        // The handler answers only when the body is complete.
        let app = App::echo("");
        let proxy = Proxy::start(app.port);
        let head = "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n";
        let statuses = statuses_until_closed(&proxy, &format!("{head}{chunk}{HIDDEN}"));
        assert_eq!(statuses, [400], "{chunk:?}");
        let requests = app.requests();
        assert!(!requests.contains(&"GET /hidden".to_owned()), "{chunk:?}");
    }
}

#[test]
fn http2_without_tls_is_not_served() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    client.assert_closed();
    assert_eq!(app.requests(), [""; 0]);
}

#[test]
fn the_application_gets_the_request_with_facts_from_the_connection() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let port = proxy.address.port();
    let mut client = proxy.connect();
    let request = "POST /a%20b?c=d HTTP/1.1\r\nHost: EXAMPLE.com.\r\n\
        X-Forwarded-For: 203.0.113.9\r\nX_Forwarded_For: 203.0.113.9\r\n\
        Connection: x-forwarded-for, x-internal\r\nX-Internal: 1\r\nX-Kept: yes\r\n\
        Upgrade: websocket\r\nContent-Length: 3\r\nContent-Length: 3\r\n\r\nabc";
    assert_eq!(client.ask(request), (200, "abc".into()));

    let head = app.heads().remove(0);
    assert!(head.starts_with("POST /a%20b?c=d HTTP/1.1\r\n"), "{head}");
    let port = port.to_string();
    for (name, value) in [
        ("host", Some("example.com")),
        ("x-forwarded-for", Some("127.0.0.1")),
        ("x-forwarded-host", Some("example.com")),
        ("x-forwarded-port", Some(port.as_str())),
        ("x-forwarded-proto", Some("http")),
        ("x-kept", Some("yes")),
        ("content-length", Some("3")),
        ("x_forwarded_for", None),
        ("x-internal", None),
        ("connection", None),
        ("upgrade", None),
    ] {
        assert_eq!(header(&head, name), value, "{name} in {head}");
    }
}

#[test]
fn unusual_but_valid_requests_are_served() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    // Two requests in one write are answered in order.
    client.send(get("/1") + &get("/2"));
    assert_eq!(client.response().unwrap().0, 200);
    assert_eq!(client.response().unwrap().0, 200);
    for (request, expected) in [
        ("GET http://example.com?x HTTP/1.1", "GET /?x"),
        ("OPTIONS * HTTP/1.1", "OPTIONS *"),
        ("DELETE //example.net/ HTTP/1.1", "DELETE //example.net/"),
    ] {
        let request = format!("{request}\r\nHost: example.com\r\n\r\n");
        assert_eq!(client.ask(request).0, 200);
        assert_eq!(app.requests().last().unwrap(), expected);
    }
    assert_eq!(app.requests()[..2], ["GET /1", "GET /2"]);
    // One connection to the application was enough.
    assert_eq!(app.connections(), 1);

    let old = "GET / HTTP/1.0\r\nHost: example.com\r\n\r\n";
    assert_eq!(statuses_until_closed(&proxy, old), [200]);
}

#[test]
fn www_redirects_without_asking_the_application() {
    let app = App::echo("");
    let proxy = Proxy::start(app.port);
    let mut client = proxy.connect();
    client.send("GET /a?b HTTP/1.1\r\nHost: www.example.com\r\n\r\n");
    let head = client.head().unwrap();
    assert!(head.starts_with("HTTP/1.1 308 "), "{head}");
    assert_eq!(header(&head, "location"), Some("http://example.com/a?b"));
    client.body(&head).unwrap();
    // A redirect is not a refusal, so the connection stays open.
    assert_eq!(client.ask(get("/")).0, 200);
    assert_eq!(app.requests(), ["GET /"]);
}
