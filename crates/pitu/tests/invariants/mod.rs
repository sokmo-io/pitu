//! What must hold for any input, however hostile.
//!
//! The seeded tests in `hostile.rs` and the fuzz targets in `fuzz/` share
//! these checks. Each function panics when an invariant is broken.

pub mod encoding;
pub mod file;
pub mod paths;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::LazyLock;

use http::request::Parts;
use http::{HeaderMap, HeaderValue, Request, Uri, Version};
use pitu::acme::Challenges;
use pitu::client::Client;
use pitu::config::{Config, Network, Site};
use pitu::forwarding::{Peer, is_websocket};
use pitu::proxy::{Action, Https, decide};
use pitu::request::MOST_HEADERS;
use pitu::routing::{Route, Router};
use pitu::tls::Names;
use pitu::x509::Facts;

/// The names on a connection to each example site. Every certificate covers those of all
/// sites, as after a reload that moved names from one to the other.
static NAMES: LazyLock<Vec<Names>> = LazyLock::new(|| {
    let sites = &ROUTER.config().sites;
    let redirects = sites.iter().flat_map(|site| &site.redirect_from);
    let names = sites.iter().flat_map(Site::hosts);
    let all: Vec<_> = names.chain(redirects.map(String::as_str)).collect();
    let of_site = |site: &Site| Names::new(&site.id(), &all);
    sites.iter().map(of_site).collect()
});
/// The names of a certificate for the first site only.
static FIRST: LazyLock<Names> = LazyLock::new(|| {
    let site = &ROUTER.config().sites[0];
    Names::new(&site.id(), ["example.com", "www.example.com"])
});

/// Pitu waits for one token on one name.
static CHALLENGES: LazyLock<Challenges> = LazyLock::new(|| {
    let challenges = Challenges::default();
    std::mem::forget(challenges.wait("example.com", "token", "answer").unwrap());
    challenges
});

fn https() -> Https<'static> {
    Https {
        port: Some(443),
        covers: &|host| NAMES[0].allow(host),
        challenges: &CHALLENGES,
    }
}

fn peer(names: Option<&Names>) -> Peer<'_> {
    Peer {
        address: Ipv4Addr::new(192, 0, 2, 1).into(),
        port: 443,
        names,
    }
}

static ROUTER: LazyLock<Router<'static>> = LazyLock::new(|| {
    let input = include_str!("../../../../examples/pitu.toml");
    Router::owned(Config::parse(input).unwrap()).unwrap()
});

/// Read bytes as a request line and headers, split on newlines.
///
/// Looser than a real parser, so that the checks under test see more.
fn read(input: &[u8]) -> Option<Request<()>> {
    let mut lines = input.split(|&b| b == b'\n');
    let mut start = lines.next()?.splitn(3, |&b| b == b' ');
    let mut request = Request::builder()
        .method(start.next()?)
        .uri(start.next()?)
        .version(match start.next()? {
            b"HTTP/1.0" => Version::HTTP_10,
            b"HTTP/2" => Version::HTTP_2,
            b"HTTP/3" => Version::HTTP_3,
            _ => Version::HTTP_11,
        });
    for line in lines {
        let colon = line.iter().position(|&b| b == b':')?;
        let (name, value) = (&line[..colon], &line[colon + 1..]);
        request = request.header(name, value);
    }
    request.body(()).ok()
}

fn count(headers: &HeaderMap, name: &str) -> usize {
    headers.get_all(name).iter().count()
}

/// The host in a claim, read in a deliberately simple way.
fn simple_host(claim: &[u8]) -> String {
    let text = String::from_utf8(claim.to_vec()).unwrap().to_lowercase();
    let host = text.split(':').next().unwrap();
    host.strip_suffix('.').unwrap_or(host).to_owned()
}

/// Check the decision for one request.
///
/// Returns whether the request was accepted, so tests can tell that they
/// exercise both outcomes. `None` means the input was not a request.
pub fn check_request(input: &[u8]) -> Option<bool> {
    let (mut request, ()) = read(input)?.into_parts();
    let before = request.clone();
    check_names(&before);
    let peer = peer(Some(names_for(&before)));
    let action = match decide(&ROUTER, https(), &mut request, &peer).1 {
        Ok(action) => action,
        Err(refusal) => {
            let status = refusal.status();
            assert!(status.is_client_error() || status.is_server_error());
            return Some(false);
        }
    };

    // Whichever claim another server believes, it finds the same site.
    let target = before.uri.authority().map(|a| a.as_str().as_bytes());
    let hosts = before.headers.get_all("host").iter();
    let claims: Vec<_> = hosts
        .map(HeaderValue::as_bytes)
        .chain(target)
        .map(simple_host)
        .collect();
    assert_ne!(claims.len(), 0);
    assert!(count(&before.headers, "host") <= 1);

    // The body has one possible length.
    let lengths = count(&before.headers, "content-length");
    let codings = count(&before.headers, "transfer-encoding");
    assert!(lengths + codings <= 1);

    match action {
        Action::Challenge(answer) => check_challenge(&before, &answer, &claims),
        Action::Redirect(_, location) => {
            assert!(claims.iter().all(|host| host == "www.example.com"));
            let location = location.as_bytes();
            assert!(location.starts_with(b"https://example.com"));
            assert!(matches!(location["https://example.com".len()], b'/' | b':'));
            if let Ok(uri) = Uri::try_from(location) {
                assert_eq!(uri.host(), Some("example.com"));
            }
        }
        Action::Proxy(ref destination) => {
            if let Some(length) = before.headers.get("content-length") {
                let length: u64 = length.to_str().unwrap().parse().unwrap();
                assert!(length <= destination.limits().body_bytes());
            }
            for claim in &claims {
                assert!(destination.site.hosts().any(|host| host == claim));
            }
            let client = Client::direct(&peer);
            check_forwarded(&before.headers, &request.headers, &claims[0], &client);
            if is_websocket(&before) {
                assert!(before.method == "GET" && before.version == Version::HTTP_11);
                assert_eq!(count(&before.headers, "upgrade"), 1);
                let named = before.headers.get_all("connection").iter();
                let named = named.map(|value| value.as_bytes().to_ascii_lowercase());
                assert!(
                    named
                        .into_iter()
                        .any(|value| value.windows(7).any(|part| part == b"upgrade"))
                );
                // The answer depends on what the client said, not on what is left of it.
                assert!(!is_websocket(&request));
            }
            let once = request.headers.clone();
            // The limit is for the client's headers, before Pitu adds its own.
            if once.len() <= MOST_HEADERS {
                assert_eq!(decide(&ROUTER, https(), &mut request, &peer).1, Ok(action));
                assert_eq!(request.headers, once, "a second pass changes nothing");
            }
        }
    }
    Some(true)
}

/// Two sites behind the same proxies, and each believes another header.
static PROXIED: LazyLock<Router<'static>> = LazyLock::new(|| {
    let input = "[networks]\nfront = ['10.0.0.0/8', '2001:db8:f::/48']\n\
                 [[sites]]\nhost = 'example.com'\naliases = ['example.org']\nport = 1\n\
                 trusted_proxies = { from = ['front'], header = 'x-forwarded-for' }\n\
                 [[sites]]\nhost = 'shop.example.com'\nport = 2\n\
                 trusted_proxies = { from = ['front'], header = 'cf-connecting-ip' }\n";
    Router::owned(Config::parse(input).unwrap()).unwrap()
});

/// What a request says about its visitor, and which header counts for each site.
const LIST: &str = "x-forwarded-for";
const ONE: &str = "cf-connecting-ip";

/// Check whom Pitu believes about the visitor of one request without TLS.
///
/// Returns whether a trusted proxy named somebody. `None` means that the request is none, or
/// that it reaches no site.
pub fn check_visitor(input: &[u8]) -> Option<bool> {
    let (before, ()) = read(input)?.into_parts();
    let none = Challenges::default();
    let ask = |headers: &HeaderMap, address: IpAddr| {
        let mut request = before.clone();
        request.headers = headers.clone();
        let peer = Peer {
            address,
            port: 8080,
            names: None,
        };
        let https = Https {
            port: None,
            covers: &|_| false,
            challenges: &none,
        };
        let (client, action) = decide(&PROXIED, https, &mut request, &peer);
        (client, action, request.headers)
    };
    let stranger = IpAddr::from([198, 51, 100, 1]);
    let proxy = IpAddr::from([10, 0, 0, 1]);

    // Whoever is no proxy is itself, whatever it says.
    let (client, expected, after) = ask(&before.headers, stranger);
    assert_eq!(
        (client.address, client.scheme(), client.port),
        (stranger, "http", 8080)
    );
    assert_eq!(client.proxy, None);
    let Ok(Action::Proxy(ref destination)) = expected else {
        // A proxy gets the same answer.
        assert_eq!(ask(&before.headers, proxy).1, expected);
        return None;
    };
    check_forwarded(&before.headers, &after, &host_of(&after), &client);

    // A proxy says who the visitor is, and never which site or application.
    let (client, action, after) = ask(&before.headers, proxy);
    assert_eq!(action, expected);
    check_forwarded(&before.headers, &after, &host_of(&after), &client);
    let named = client.proxy.unwrap().names_visitor;
    let (counts, other) = if destination.site.host == "example.com" {
        (LIST, ONE)
    } else {
        (ONE, LIST)
    };
    if named {
        assert!(before.headers.contains_key(counts));
    } else {
        assert_eq!(client.address, proxy);
    }

    // No other header has a say.
    let mut without = before.headers.clone();
    for name in [
        other,
        "forwarded",
        "x-real-ip",
        "true-client-ip",
        "x-forwarded-port",
    ] {
        without.remove(name);
    }
    assert_eq!(ask(&without, proxy).0, client);

    // What a visitor writes at the start of the list changes nothing: a proxy adds at the end.
    let visitor = IpAddr::from([192, 0, 2, 77]);
    for forged in ["1.1.1.1", "10.0.0.2", "junk", "", "1.1.1.1, 10.0.0.2,"] {
        let mut headers = HeaderMap::new();
        headers.append(LIST, HeaderValue::from_static(forged));
        for (name, value) in &before.headers {
            headers.append(name, value.clone());
        }
        headers.append(LIST, HeaderValue::from_static("192.0.2.77, 10.0.0.3"));
        if counts == LIST && headers.len() <= MOST_HEADERS {
            assert_eq!(ask(&headers, proxy).0.address, visitor);
        }
        assert_eq!(ask(&headers, stranger).0.address, stranger);
    }
    Some(named)
}

fn host_of(headers: &HeaderMap) -> String {
    simple_host(headers["host"].as_bytes())
}

/// The names on a connection to the site that a request asks for.
fn names_for(request: &Parts) -> &'static Names {
    let target = request.uri.authority().map(|a| a.as_str().as_bytes());
    let host = request.headers.get("host").map(HeaderValue::as_bytes);
    let claim = target.or(host).filter(|claim| claim.is_ascii());
    let host = simple_host(claim.unwrap_or_default());
    let sites = ROUTER.config().sites.iter();
    let index = sites
        .enumerate()
        .find(|(_, site)| site.names().any(|name| name == host));
    &NAMES[index.map_or(0, |(index, _)| index)]
}

/// A certificate for one site never opens another, whatever the request says,
/// and a target with `https` is never served without TLS.
fn check_names(request: &Parts) {
    let first = &ROUTER.config().sites[0];
    match decide(&ROUTER, https(), &mut request.clone(), &peer(Some(&FIRST))).1 {
        Ok(Action::Proxy(destination)) => {
            assert_eq!(destination.site, first);
            let claim = request.uri.authority().map(|a| a.as_str().as_bytes());
            let host = request.headers.get("host").map(HeaderValue::as_bytes);
            assert_eq!(simple_host(claim.or(host).unwrap()), "example.com");
        }
        Ok(Action::Redirect(_, location)) => {
            assert!(location.as_bytes().starts_with(b"https://example.com"));
        }
        Ok(Action::Challenge(_)) | Err(_) => {}
    }
    let mut open = 0;
    for (site, names) in ROUTER.config().sites.iter().zip(&*NAMES) {
        match decide(&ROUTER, https(), &mut request.clone(), &peer(Some(names))).1 {
            Ok(Action::Proxy(found)) => assert_eq!(found.site, site),
            Ok(Action::Redirect(_, location)) => {
                let start = format!("https://{}", site.host);
                assert!(location.as_bytes().starts_with(start.as_bytes()));
            }
            Ok(Action::Challenge(_)) => {}
            Err(_) => continue,
        }
        open += 1;
    }
    assert!(open <= 1, "two sites on one connection");
    match decide(&ROUTER, https(), &mut request.clone(), &peer(None)).1 {
        Ok(_) if request.uri.scheme_str() == Some("https") => panic!("served without TLS"),
        Ok(Action::Proxy(_)) => panic!("not sent to HTTPS"),
        Ok(Action::Redirect(_, location)) => {
            let host = Uri::try_from(location.as_bytes());
            // A path can be too strange for a URL of its own.
            assert!(host.is_err() || NAMES[0].allow(host.unwrap().host().unwrap()));
            assert!(location.as_bytes().starts_with(b"https://"));
        }
        Ok(Action::Challenge(_)) | Err(_) => {}
    }
}

/// Only the exact path on the exact name gets the answer.
fn check_challenge(request: &Parts, answer: &str, claims: &[String]) {
    assert_eq!(answer, "answer");
    assert!(matches!(request.method.as_str(), "GET" | "HEAD"));
    assert_eq!(request.uri.path(), "/.well-known/acme-challenge/token");
    assert!(claims.iter().all(|host| host == "example.com"));
}

/// Check the facts of one certificate.
///
/// Returns whether it was accepted.
pub fn check_certificate(input: &[u8]) -> bool {
    let Some(facts) = Facts::read(input) else {
        return false;
    };
    assert!(facts.from <= facts.until);
    assert_eq!(facts.lifetime(), facts.until - facts.from);
    if let Some(id) = facts.renewal_id() {
        // It becomes a part of an address.
        let parts: Vec<_> = id.split('.').collect();
        assert_eq!(parts.len(), 2);
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        assert!(
            parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(plain))
        );
    }
    true
}

fn check_forwarded(before: &HeaderMap, after: &HeaderMap, host: &str, client: &Client) {
    let address = client.address.to_string();
    let node = match client.address {
        IpAddr::V4(_) => address.clone(),
        IpAddr::V6(_) => format!("[{address}]"),
    };
    let named: Vec<_> = before
        .get_all("connection")
        .iter()
        .flat_map(|value| value.as_bytes().split(|&b| b == b','))
        .map(|name| name.trim_ascii().to_ascii_lowercase())
        .collect();
    assert!(count(after, "cookie") <= 1);
    for (name, value) in after {
        let known = name
            .as_str()
            .replace(|sign: char| !sign.is_ascii_alphanumeric(), "-");
        match known.as_str() {
            "host" | "x-forwarded-host" => assert_eq!(simple_host(value.as_bytes()), host),
            "x-forwarded-for" => assert_eq!(value, &address),
            "x-forwarded-proto" => assert_eq!(value, client.scheme()),
            "x-forwarded-port" => assert_eq!(value, &client.port.to_string()),
            "forwarded" => {
                let value = value.to_str().unwrap();
                assert!(value.starts_with(&format!("for=\"{node}\";host=\"{host}")));
                assert!(value.ends_with(&format!("\";proto={}", client.scheme())));
                assert_eq!(value.matches(['"', ';', ',']).count(), 6);
            }
            "connection" | "upgrade" | "expect" | "te" | "transfer-encoding" | "x-real-ip"
            | "cf-connecting-ip" | "https" | "remote-addr" | "server-port" => {
                panic!("{name} was forwarded")
            }
            "content-length" => assert_eq!(name.as_str(), "content-length"),
            other => {
                assert!(!other.starts_with("x-forwarded-"), "{name} was forwarded");
                assert!(!named.contains(&name.as_str().as_bytes().to_vec()));
            }
        }
    }
    for name in [
        "host",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-port",
        "x-forwarded-proto",
    ] {
        assert_eq!(count(after, name), 1, "{name}");
    }
}

fn check_config_error(input: &str, error: &pitu::config::ConfigError) {
    assert_ne!(error.message(), "");
    assert!(!error.message().contains(char::is_control));
    if let Some(message) = error.unknown_key_message() {
        assert_eq!(message, error.message());
        assert!(message.is_ascii() && message.len() < 512);
    }
    if let Some(location) = error.location() {
        let lines = input.split('\n').count();
        assert!((1..=lines).contains(&location.line));
        let line = input.split('\n').nth(location.line - 1).unwrap();
        assert!((1..=line.chars().count() + 1).contains(&location.column));
    }
}

/// Check the outcome of reading one configuration.
///
/// Returns whether the configuration was accepted.
pub fn check_config(input: &str) -> bool {
    let config = match Config::parse(input) {
        Ok(config) => config,
        Err(error) => {
            check_config_error(input, &error);
            return false;
        }
    };
    let router = Router::new(&config).unwrap();
    for range in config.proxies() {
        let text = range.to_string();
        assert_eq!(Network::try_from(text.clone()), Ok(range));
        let first: IpAddr = text.split('/').next().unwrap().parse().unwrap();
        assert!(range.contains(first) && router.is_proxy(first));
        // Nobody can trust all of the internet.
        let far = ["0.0.0.1", "255.1.1.1", "::2", "ffff::1"].map(|far| far.parse().unwrap());
        assert!(!far.into_iter().all(|far| range.contains(far)));
    }
    for site in &config.sites {
        for host in site.hosts() {
            assert_eq!(router.resolve(host), Some(Route::Proxy(site)));
        }
        for host in &site.redirect_from {
            assert_eq!(router.resolve(host), Some(Route::Redirect(site)));
        }
        // hyper and the timers rely on these ranges.
        assert!((1 << 20..=10_240 << 20).contains(&site.limits.body_bytes()));
        for (seconds, highest) in [
            (site.limits.connect_seconds, 60),
            (site.limits.response_seconds, 3_600),
            (site.limits.stream_idle_seconds, 86_400),
        ] {
            assert!((1..=highest).contains(&seconds));
        }
        assert!(site.limits.restart_wait_seconds <= 60);
        if let Some(mode) = &site.maintenance {
            assert!((1..=86_400).contains(&mode.retry_after_seconds));
            if let Some(page) = &mode.page {
                let relative = page.strip_prefix("/var/lib/pitu/pages").unwrap();
                assert!(relative.file_name().is_some());
                assert!(
                    relative
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                );
            }
        }
        assert!(site.response.hsts_seconds <= 63_072_000);
        let mut seen = HashSet::new();
        for prefix in &site.response.immutable {
            assert!(seen.insert(prefix));
            assert!(!prefix.contains(['?', '#']));
            let normal = pitu::config::paths::normal(prefix.as_bytes()).unwrap();
            assert_eq!(normal.as_ref(), prefix.as_bytes());
        }
    }
    let ids: HashSet<_> = config.sites.iter().map(Site::id).collect();
    assert_eq!(ids.len(), config.sites.len());
    if let Some(acme) = &config.acme {
        assert!(acme.directory.starts_with("https://"));
        assert!(acme.storage.is_absolute());
        assert!(acme.directory_ca.iter().all(|path| path.is_absolute()));
    }
    let server = &config.server;
    assert!((8..=256).contains(&server.header_kib));
    assert!((1..=60).contains(&server.header_seconds));
    assert!((1..=600).contains(&server.idle_seconds));
    assert!((1..=1_000_000).contains(&server.connections()));
    assert!((1..=16).contains(&server.http.len()));
    assert!((1..=16).contains(&server.https.len()));
    // Each address can be opened, and no site gets its own requests back.
    let addresses: Vec<_> = server.http.iter().chain(&server.https).collect();
    for (index, address) in addresses.iter().enumerate() {
        let same_port = |other: &&&SocketAddr| other.port() == address.port();
        let takes_all = address.ip().is_unspecified() && address.is_ipv6();
        let others = addresses[..index].iter().chain(&addresses[index + 1..]);
        assert!(
            others
                .filter(same_port)
                .all(|other| !takes_all && other != address)
        );
        let local = address.ip().to_canonical();
        let receives = local.is_unspecified() && (local.is_ipv4() || takes_all)
            || local == IpAddr::from(Ipv4Addr::LOCALHOST);
        assert!(
            !receives
                || config
                    .sites
                    .iter()
                    .flat_map(Site::ports)
                    .all(|port| port != address.port())
        );
    }
    true
}

#[test]
fn an_absolute_target_supplies_the_host_for_the_application() {
    for (version, host, authority) in [
        (Version::HTTP_10, None, "example.com:1"),
        (
            Version::HTTP_11,
            Some("EXAMPLE.com.:443"),
            "example.com:443",
        ),
    ] {
        let mut request = Request::get(format!("https://{authority}/")).version(version);
        if let Some(host) = host {
            request = request.header("host", host);
        }
        let (mut parts, ()) = request.body(()).unwrap().into_parts();
        let action = decide(&ROUTER, https(), &mut parts, &peer(Some(&FIRST))).1;
        assert!(matches!(action, Ok(Action::Proxy(_))), "{action:?}");
        assert_eq!(count(&parts.headers, "host"), 1);
        assert_eq!(parts.headers["host"], authority);
    }
}

#[test]
fn the_last_byte_of_a_host_name_counts() {
    let name = format!("{}example.com", "a.".repeat(121));
    assert_eq!(name.len(), 253);
    for (host, valid) in [(&name, true), (&format!("a{name}"), false)] {
        let (parts, ()) = Request::get("/")
            .header("host", host)
            .body(())
            .unwrap()
            .into_parts();
        let result = pitu::request::validate(&parts);
        if valid {
            assert_eq!(result.unwrap().host(), host);
        } else {
            assert_eq!(result.unwrap_err().status(), 400);
        }
    }
}
