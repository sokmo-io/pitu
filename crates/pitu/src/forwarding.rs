//! Headers that change between the client and the application.

use std::net::IpAddr;

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::request::Parts;
use http::{Method, Version};

use crate::client::Client;
use crate::request::{Refusal, connection_options};
use crate::tls::Names;

const X_FORWARDED: &str = "x-forwarded-";
const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const X_FORWARDED_PORT: HeaderName = HeaderName::from_static("x-forwarded-port");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// Other headers that applications read as facts about the client or the body.
const CLAIMS: [&str; 13] = [
    "cf-connecting-ip",
    "cf-connecting-ipv6",
    "cf-visitor",
    "client-ip",
    "content_length",
    "forwarded",
    // Laravel Octane on Swoole takes these three for facts about the connection.
    "https",
    "remote-addr",
    "server-port",
    "true-client-ip",
    "x-client-ip",
    "x-cluster-client-ip",
    "x-real-ip",
];

/// Headers that describe one connection and not the message.
const HOP_BY_HOP: [&str; 11] = [
    "connection",
    "http2-settings",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    // CGI turns it into HTTP_PROXY, which many clients obey (CVE-2016-5385).
    "proxy",
];

const UPGRADE: HeaderValue = HeaderValue::from_static("upgrade");
const WEBSOCKET: HeaderValue = HeaderValue::from_static("websocket");

/// What the listener knows about a connection without asking the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer<'a> {
    /// Address of the other end of the socket.
    pub address: IpAddr,
    /// Port of the listener that accepted the connection.
    pub port: u16,
    /// The names that the certificate of the connection allows. `None` without
    /// TLS.
    pub names: Option<&'a Names>,
}

/// Prepare the headers of a validated request for the application.
///
/// Every account of an address, scheme and host that came with the request is replaced with
/// what Pitu believes, once each. `host` is the validated authority.
///
/// # Errors
///
/// Returns [`Refusal::TooManyHeaders`] if the map is full.
pub fn prepare(headers: &mut HeaderMap, host: &str, client: &Client) -> Result<(), Refusal> {
    // First, so that a client cannot name Pitu's own headers in Connection.
    strip_named(headers);
    // The server answers `Expect: 100-continue` itself, as soon as the application
    // is there. Two programs that answer it would confuse a third.
    strip(headers, |name| *name == header::EXPECT || is_claim(name));
    let cookies = joined_cookies(headers);

    let text = |text: &str| HeaderValue::from_str(text).map_err(|_| Refusal::InvalidHost);
    // Most clients write the host as Pitu does. Then their header is as good as
    // a copy of it.
    let known = headers.get(header::HOST);
    let host_value = match known.filter(|value| value.as_bytes() == host.as_bytes()) {
        Some(value) => value.clone(),
        None => text(host)?,
    };
    let plain = client.address.to_string();
    let (open, close) = match client.address {
        IpAddr::V4(_) => ("", ""),
        IpAddr::V6(_) => ("[", "]"),
    };
    let scheme = client.scheme();
    let forwarded = [
        "for=\"",
        open,
        &plain,
        close,
        "\";host=\"",
        host,
        "\";proto=",
        scheme,
    ]
    .concat();
    let facts = [
        (
            header::FORWARDED,
            HeaderValue::try_from(forwarded).map_err(|_| Refusal::InvalidHost)?,
        ),
        (X_FORWARDED_FOR, text(&plain)?),
        (X_FORWARDED_HOST, host_value.clone()),
        (header::HOST, host_value),
        (X_FORWARDED_PORT, HeaderValue::from(client.port)),
        (X_FORWARDED_PROTO, HeaderValue::from_static(scheme)),
    ];
    for (name, value) in facts.into_iter().chain(cookies) {
        headers
            .try_insert(name, value)
            .map_err(|_| Refusal::TooManyHeaders)?;
    }
    Ok(())
}

/// Check before forwarding removes the fields that describe the connection.
pub(crate) fn can_repeat(parts: &Parts) -> bool {
    let headers = &parts.headers;
    matches!(parts.method, Method::GET | Method::HEAD)
        && !headers.contains_key(header::TRANSFER_ENCODING)
        && !headers.contains_key(header::UPGRADE)
        && !headers
            .get_all(header::CONNECTION)
            .iter()
            .flat_map(connection_options)
            .any(|name| name.eq_ignore_ascii_case(b"upgrade"))
        && headers
            .get_all(header::CONTENT_LENGTH)
            .iter()
            .all(|value| crate::request::parse_length(value) == Some(0))
}

/// Whether a client asks to turn its connection into a WebSocket and nothing else.
pub fn is_websocket(request: &Parts) -> bool {
    let headers = &request.headers;
    let mut options = headers.get_all(header::CONNECTION).iter();
    let mut protocols = headers.get_all(header::UPGRADE).iter();
    let protocol = protocols.next().map(HeaderValue::as_bytes);
    request.method == Method::GET
        && request.version == Version::HTTP_11
        && protocol.is_some_and(|name| name.eq_ignore_ascii_case(WEBSOCKET.as_bytes()))
        && protocols.next().is_none()
        && options.any(|value| {
            connection_options(value).any(|name| name.eq_ignore_ascii_case(UPGRADE.as_bytes()))
        })
}

/// Say that this message is about a WebSocket, in words that do not come from the
/// other side. For a request to an application, and for the answer 101.
pub fn name_websocket(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, UPGRADE);
    headers.insert(header::UPGRADE, WEBSOCKET);
}

/// Remove the headers that apply to one connection, including those that the
/// Connection header names. Use it for requests and responses.
pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    strip_named(headers);
    strip(headers, |name| HOP_BY_HOP.contains(&name.as_str()));
}

/// Remove the Connection header and every header that it names.
fn strip_named(headers: &mut HeaderMap) {
    let mut values = headers.get_all(header::CONNECTION).iter().cloned();
    let Some(first) = values.next() else { return };
    let more: Vec<_> = values.collect();
    headers.remove(header::CONNECTION);
    for value in [first].iter().chain(&more) {
        for name in connection_options(value) {
            // Text that is not a name matches no header.
            if let Ok(name) = std::str::from_utf8(name) {
                headers.remove(name);
            }
        }
    }
}

/// Remove every header that `unwanted` picks. One look at each name is cheaper
/// than a search for each unwanted name, because most requests have none.
fn strip(headers: &mut HeaderMap, unwanted: impl Fn(&HeaderName) -> bool) {
    let names: Vec<_> = headers
        .keys()
        .filter(|name| unwanted(name))
        .cloned()
        .collect();
    for name in names {
        headers.remove(name);
    }
}

/// Whether an application could take this header for something that Pitu decides.
///
/// Applications that read headers as CGI variables see `-` and other signs, such
/// as the dot, as `_`. So any sign counts as any other here, also in the names of
/// the hop-by-hop headers.
fn is_claim(name: &HeaderName) -> bool {
    let name = name.as_str();
    let same = |name: &str, known: &str| {
        name.len() == known.len()
            && name.bytes().zip(known.bytes()).all(|(a, b)| match b {
                b'-' => !a.is_ascii_alphanumeric(),
                // Content-Length itself stays.
                b'_' => a != b'-' && !a.is_ascii_alphanumeric(),
                _ => a == b,
            })
    };
    name.get(..X_FORWARDED.len())
        .is_some_and(|prefix| same(prefix, X_FORWARDED))
        || CLAIMS
            .iter()
            .chain(&HOP_BY_HOP)
            .any(|known| same(name, known))
}

/// Join the separate cookie fields HTTP/2 allows into the one HTTP/1.1
/// requires. See RFC 9113, section 8.2.3.
fn joined_cookies(headers: &HeaderMap) -> Option<(HeaderName, HeaderValue)> {
    let cookies = headers.get_all(header::COOKIE);
    cookies.iter().nth(1)?;
    let cookies: Vec<_> = cookies.iter().map(HeaderValue::as_bytes).collect();
    let joined = HeaderValue::from_bytes(&cookies.join(&b"; "[..])).ok()?;
    Some((header::COOKIE, joined))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::LazyLock;

    use super::*;

    static NAMES: LazyLock<Names> = LazyLock::new(|| Names::new("example.com", ["example.com"]));
    static PEER: LazyLock<Peer<'static>> = LazyLock::new(|| Peer {
        address: Ipv4Addr::new(192, 0, 2, 1).into(),
        port: 443,
        names: Some(&NAMES),
    });

    fn headers(entries: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in entries {
            headers.append(*name, HeaderValue::from_static(value));
        }
        headers
    }

    fn prepared(
        entries: &[(&'static str, &'static str)],
        peer: &Peer<'_>,
    ) -> Vec<(String, String)> {
        let mut headers = headers(entries);
        prepare(&mut headers, "example.com", &Client::direct(peer)).unwrap();
        let mut entries: Vec<_> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .collect();
        entries.sort();
        entries
    }

    #[test]
    fn repeat_checks_the_original_fields() {
        for (method, fields, allowed) in [
            (Method::GET, &[][..], true),
            (Method::HEAD, &[("content-length", "00")], true),
            (Method::CONNECT, &[], false),
            (Method::OPTIONS, &[], false),
            (Method::GET, &[("content-length", "1")], false),
            (Method::HEAD, &[("content-length", "+0")], false),
            (
                Method::GET,
                &[("content-length", "18446744073709551616")],
                false,
            ),
            (
                Method::GET,
                &[("content-length", "0"), ("content-length", "1")],
                false,
            ),
            (Method::GET, &[("transfer-encoding", "chunked")], false),
            (Method::GET, &[("upgrade", "h2c")], false),
            (Method::HEAD, &[("connection", "close, UpGraDe")], false),
        ] {
            let (mut parts, ()) = http::Request::new(()).into_parts();
            parts.method = method;
            parts.headers = headers(fields);
            assert_eq!(can_repeat(&parts), allowed, "{parts:?}");
        }
    }

    #[test]
    fn only_a_plain_request_for_a_websocket_is_one() {
        let (key, ask) = ("connection", ("upgrade", "websocket"));
        for (method, version, entries, expected) in [
            ("GET", Version::HTTP_11, &[(key, "Upgrade"), ask][..], true),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "keep-alive, upgrade"), ("upgrade", "WebSocket")],
                true,
            ),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "keep-alive"), (key, "upgrade"), ask],
                true,
            ),
            ("GET", Version::HTTP_11, &[ask], false),
            ("GET", Version::HTTP_11, &[(key, "upgrade")], false),
            ("GET", Version::HTTP_11, &[(key, "upgrades"), ask], false),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "upgrade"), ("upgrade", "h2c")],
                false,
            ),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "upgrade"), ("upgrade", "websocket, h2c")],
                false,
            ),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "upgrade"), ask, ("upgrade", "h2c")],
                false,
            ),
            (
                "GET",
                Version::HTTP_11,
                &[(key, "upgrade"), ask, ask],
                false,
            ),
            ("POST", Version::HTTP_11, &[(key, "upgrade"), ask], false),
            ("GET", Version::HTTP_10, &[(key, "upgrade"), ask], false),
            ("GET", Version::HTTP_2, &[(key, "upgrade"), ask], false),
        ] {
            let mut request = http::Request::new(()).into_parts().0;
            request.method = method.parse().unwrap();
            request.version = version;
            request.headers = headers(entries);
            assert_eq!(is_websocket(&request), expected, "{request:?}");
            // Whatever it is, the application hears nothing of it by accident.
            prepare(&mut request.headers, "example.com", &Client::direct(&PEER)).unwrap();
            assert!(!request.headers.contains_key("upgrade") && !request.headers.contains_key(key));
        }
    }

    #[test]
    fn via_on_the_way_to_the_application() {
        let mut plain = HeaderMap::new();
        prepare(&mut plain, "example.com", &Client::direct(&PEER)).unwrap();
        assert!(!plain.contains_key(header::VIA));
        let mut fields = headers(&[("via", "1.0 first"), ("via", "1.1 second")]);
        prepare(&mut fields, "example.com", &Client::direct(&PEER)).unwrap();
        let via: Vec<_> = fields.get_all(header::VIA).iter().collect();
        // Known difference from 7.6.3. The gateway adds no entry of its own.
        assert_eq!(via, ["1.0 first", "1.1 second"]);
    }

    #[test]
    fn both_directions_drop_every_connection_option_and_keep_the_other_fields_in_order() {
        let local = [
            "connection",
            "keep-alive",
            "proxy-connection",
            "proxy-authenticate",
            "proxy-authorization",
            "te",
            "trailer",
            "transfer-encoding",
            "upgrade",
            "http2-settings",
            "x-first",
            "x-last",
        ];
        let mut fields = headers(&[
            ("connection", " X-First, ,Keep-Alive"),
            ("connection", "close, X-LAST"),
            ("x-other", "first"),
            ("x-other", "second"),
            ("allow", "GET, HEAD, OTHER"),
            ("authorization", "Example"),
            ("www-authenticate", "Example"),
        ]);
        for name in &local[1..] {
            fields.append(*name, HeaderValue::from_static("a"));
            fields.append(*name, HeaderValue::from_static("b"));
        }
        let mut request = fields.clone();
        prepare(&mut request, "example.com", &Client::direct(&PEER)).unwrap();
        strip_hop_by_hop(&mut fields);
        for after in [request, fields] {
            for name in local {
                assert!(!after.contains_key(name), "{name}");
            }
            let other: Vec<_> = after.get_all("x-other").iter().collect();
            assert_eq!(other, ["first", "second"]);
            assert_eq!(after["allow"], "GET, HEAD, OTHER");
            assert_eq!(after["authorization"], "Example");
            assert_eq!(after["www-authenticate"], "Example");
        }
    }

    #[test]
    fn priority_reaches_the_other_side_in_both_directions() {
        let mut request = headers(&[("priority", "u=5, i")]);
        prepare(&mut request, "example.com", &Client::direct(&PEER)).unwrap();
        assert_eq!(request["priority"], "u=5, i");

        let mut answer = headers(&[("priority", "u=1"), ("connection", "close")]);
        strip_hop_by_hop(&mut answer);
        assert_eq!(answer["priority"], "u=1");
    }

    #[test]
    fn an_expectation_stays_here() {
        for value in ["100-continue", "100-Continue, x", "teapot"] {
            let entries = prepared(&[("expect", value), ("accept", "a")], &PEER);
            assert!(entries.iter().all(|(name, _)| name != "expect"), "{value}");
        }
    }

    #[test]
    fn replaces_every_spelling_of_a_forwarded_claim() {
        let clean = prepared(&[("accept", "text/html")], &PEER);
        let expected = [
            ("accept", "text/html"),
            (
                "forwarded",
                "for=\"192.0.2.1\";host=\"example.com\";proto=https",
            ),
            ("host", "example.com"),
            ("x-forwarded-for", "192.0.2.1"),
            ("x-forwarded-host", "example.com"),
            ("x-forwarded-port", "443"),
            ("x-forwarded-proto", "https"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(clean, expected);

        for name in [
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-proto",
            "x-forwarded-prefix",
            "x-forwarded-",
            "x_forwarded_for",
            "x-forwarded_host",
            "x-real-ip",
            "x_real-ip",
            "client-ip",
            "true-client-ip",
            "cf-connecting-ip",
            "cf-visitor",
            "content_length",
            "transfer_encoding",
            // PHP writes a dot as `_`, and other programs do so with every sign.
            "x.forwarded.for",
            "x.forwarded-host",
            "x-real.ip",
            "cf.connecting.ip",
            "content.length",
            "transfer.encoding",
            "x~forwarded!proto",
            // Laravel Octane on Swoole reads these as facts about the connection.
            "remote-addr",
            "remote_addr",
            "remote.addr",
            "https",
            "server-port",
            "server_port",
        ] {
            let forged = [
                ("accept", "text/html"),
                (name, "203.0.113.9"),
                (name, "203.0.113.10"),
            ];
            assert_eq!(prepared(&forged, &PEER), clean, "{name}");
        }
    }

    #[test]
    fn leaves_similar_names_alone() {
        for name in [
            "x-forwarded",
            "x-real-ipv6",
            "cf-ray",
            "content-length",
            "xaforwarded-for",
            "x-https",
            "upgrade-insecure-requests",
        ] {
            assert!(!is_claim(&HeaderName::from_static(name)), "{name}");
        }
    }

    #[test]
    fn describes_ipv6_and_plain_connections() {
        for (address, forwarded, plain) in [
            ("2001:db8::1", "for=\"[2001:db8::1]\"", "2001:db8::1"),
            ("::ffff:192.0.2.1", "for=\"192.0.2.1\"", "192.0.2.1"),
        ] {
            let peer = Peer {
                address: address.parse().unwrap(),
                port: 80,
                names: None,
            };
            let mut headers = HeaderMap::new();
            prepare(&mut headers, "example.com:80", &Client::direct(&peer)).unwrap();
            let expected = format!("{forwarded};host=\"example.com:80\";proto=http");
            assert_eq!(headers["forwarded"], expected);
            assert_eq!(headers["x-forwarded-for"], plain);
            assert_eq!(headers["x-forwarded-port"], "80");
            assert_eq!(headers["x-forwarded-proto"], "http");
        }
    }

    #[test]
    fn connection_options_cannot_remove_what_pitu_adds() {
        let clean = prepared(&[], &PEER);
        let nominated = [
            ("connection", "x-forwarded-for, Forwarded"),
            ("connection", "x-internal, not a name"),
            ("x-internal", "1"),
            ("te", "trailers"),
            ("upgrade", "h2c"),
            ("http2-settings", "AAMAAABk"),
            ("transfer-encoding", "chunked"),
            ("proxy", "http://203.0.113.9"),
        ];
        assert_eq!(prepared(&nominated, &PEER), clean);
    }

    #[test]
    fn joins_cookies_that_http2_split() {
        let cookies = prepared(&[("cookie", "a=1"), ("cookie", "b=2")], &PEER);
        assert_eq!(cookies[0], ("cookie".into(), "a=1; b=2".into()));
    }

    #[test]
    fn a_full_header_map_is_refused_without_a_panic() {
        let mut headers = HeaderMap::new();
        for number in 0_u32.. {
            let name = HeaderName::try_from(format!("x-{number}")).unwrap();
            if headers.try_insert(name, HeaderValue::from(number)).is_err() {
                break;
            }
        }
        let result = prepare(&mut headers, "example.com", &Client::direct(&PEER));
        assert_eq!(result, Err(Refusal::TooManyHeaders));
    }

    #[test]
    fn an_option_that_is_not_ascii_does_not_hide_the_header_to_remove() {
        for values in [&[&b"\xff, x-remove"[..]][..], &[b"\xff", b"x-remove"]] {
            let mut headers = headers(&[("x-remove", "local"), ("x-keep", "public")]);
            for value in values {
                headers.append("connection", HeaderValue::from_bytes(value).unwrap());
            }
            strip_hop_by_hop(&mut headers);
            assert_eq!(headers.len(), 1, "{values:?}");
            assert_eq!(headers["x-keep"], "public");
        }
    }
}
