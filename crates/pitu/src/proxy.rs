//! What to do with each request.
//!
//! Only the port comes from the site. The request cannot select an address.

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use http::Method;
use http::header::HeaderValue;
use http::request::Parts;
use http::uri::Scheme;

use crate::acme::Challenges;
use crate::client::Client;
use crate::config::{Limits, Site, paths};
use crate::forwarding::{self, Peer};
use crate::rate::{Rule, Rules};
use crate::request::{Refusal, announced_length, validate};
use crate::response::{self, Headers};
use crate::routing::{Route, Router};

/// What a visitor without HTTPS can be told about it.
#[derive(Clone, Copy)]
pub struct Https<'a> {
    /// The port for HTTPS, if Pitu serves it.
    pub port: Option<u16>,
    /// Whether there is a certificate for a name.
    pub covers: &'a dyn Fn(&str) -> bool,
    /// Answers for an issuer.
    pub challenges: &'a Challenges,
}

/// Where this request goes and which limits follow it through the whole exchange.
#[derive(Debug, PartialEq, Eq)]
pub struct Destination<'a> {
    /// The site still owns the request, also on another port.
    pub site: &'a Site,
    // A request without overrides keeps no copy of the site limits.
    path: Option<Box<Settings>>,
}

#[derive(Debug, PartialEq, Eq)]
struct Settings {
    port: Option<u16>,
    limits: Limits,
}

impl<'a> From<&'a Site> for Destination<'a> {
    fn from(site: &'a Site) -> Self {
        Self { site, path: None }
    }
}

impl Destination<'_> {
    /// None for PHP-FPM.
    pub fn port(&self) -> Option<u16> {
        self.path.as_ref().map_or(self.site.port, |path| path.port)
    }

    /// Each limit includes any override for this path.
    pub fn limits(&self) -> &Limits {
        self.path
            .as_ref()
            .map_or(&self.site.limits, |path| &path.limits)
    }

    /// The application on loopback, unless PHP-FPM serves this path.
    pub fn upstream(&self) -> Option<SocketAddrV4> {
        let port = self.port()?;
        Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    }
}

/// The outcome for a request that passed every check.
#[derive(Debug, PartialEq, Eq)]
pub enum Action<'a> {
    /// Send the request to this site. Its headers are ready to forward.
    Proxy(Destination<'a>),
    /// Answer with a permanent redirect to this URL.
    Redirect(&'a Site, HeaderValue),
    /// Answer an issuer that checks who controls the name.
    Challenge(Arc<str>),
}

/// Check and route one request, and prepare its headers for the application.
///
/// Returns the visitor too, also with the reason to refuse the request. Its headers may have
/// changed then.
pub fn decide<'a>(
    router: &'a Router<'_>,
    https: Https<'_>,
    request: &mut Parts,
    peer: &Peer<'_>,
) -> (Client, Result<Action<'a>, Refusal>) {
    // A route preview has no history of requests.
    let (client, _, action) =
        decide_with_headers(router, https, request, peer, &mut None, |_, _, _, _| Ok(()));
    (client, action)
}

/// The site still owns a refusal after its host and visitor have been established.
pub(crate) fn decide_with_headers<'a>(
    router: &'a Router<'_>,
    https: Https<'_>,
    request: &mut Parts,
    peer: &Peer<'_>,
    headers: &mut Option<Headers<'a>>,
    admit: impl FnOnce(&Site, &Rules, &[&Rule], IpAddr) -> Result<(), u64>,
) -> (Client, Option<&'a Site>, Result<Action<'a>, Refusal>) {
    let mut from = (Client::direct(peer), None);
    let action = act(router, https, request, peer, &mut from, headers, admit);
    (from.0, from.1, action)
}

fn act<'a>(
    router: &'a Router<'_>,
    https: Https<'_>,
    request: &mut Parts,
    peer: &Peer<'_>,
    (client, owner): &mut (Client, Option<&'a Site>),
    headers: &mut Option<Headers<'a>>,
    admit: impl FnOnce(&Site, &Rules, &[&Rule], IpAddr) -> Result<(), u64>,
) -> Result<Action<'a>, Refusal> {
    let authority = validate(request)?;
    match peer.names {
        Some(names) if !names.allow(authority.host()) => return Err(Refusal::OtherCertificate),
        // RFC 9110, section 7.4. Someone else ended the TLS, or nobody did.
        None if request.uri.scheme() == Some(&Scheme::HTTPS) => return Err(Refusal::NotSecured),
        _ => {}
    }
    let (route, hsts, rates) = router.with_rules(&authority).ok_or(Refusal::UnknownHost)?;
    let (Route::Proxy(site) | Route::Redirect(site)) = route;
    // Since the handshake, a reload can have given the name to another site.
    if peer.names.is_some_and(|names| !names.are_of(site)) {
        return Err(Refusal::OtherCertificate);
    }
    // All checks before this are about the connection, whoever is behind it.
    *client = Client::of(router.config(), site, &authority, &request.headers, peer);
    *owner = Some(site);
    *headers = Some(Headers {
        hsts: client.is_secure.then_some(hsts),
        immutable: false,
        source: response::Source::Application,
    });
    let raw = request.uri.path().as_bytes();
    let readings = readings(site, raw)?;
    if matches!(request.method, Method::GET | Method::HEAD) {
        let answer = https.challenges.find(authority.host(), request.uri.path());
        if let Some(answer) = answer {
            return Ok(Action::Challenge(answer));
        }
    }
    let host = match route {
        Route::Proxy(_) => authority.host(),
        // In small letters, as in the certificates. Only a file with others pays for it.
        Route::Redirect(site) => &small(&site.host),
    };
    // A site without a certificate stays on HTTP, where the issuer can reach it.
    let secure = https
        .port
        .filter(|_| !client.is_secure && (https.covers)(host));
    if let Some(port) = secure {
        // Pitu's own port is one between a proxy and Pitu.
        let port = Some(port).filter(|&port| port != 443 && client.proxy.is_none());
        return location(site, "https", host, port, request);
    }
    match route {
        Route::Proxy(site) => {
            let normal = readings.first().map(AsRef::as_ref);
            if site.blocks(&readings) || site.is_sensitive(raw, normal) {
                return Err(Refusal::Blocked);
            }
            if !site.permits(router.config(), client.address, raw, &readings) {
                return Err(Refusal::Forbidden);
            }
            let check = |rules: &[&Rule]| admit(site, rates, rules, client.address);
            rates.admit(site, &readings, check).map_err(Refusal::Rate)?;
            if let Some(mode) = &site.maintenance {
                if !site.is_public_path(raw, &readings) {
                    return Err(Refusal::Maintenance(mode.retry_after_seconds));
                }
            }
            let destination = if readings.is_empty() {
                site.into()
            } else {
                let (port, limits) = site
                    .settings_for_readings(&readings)
                    .ok_or(Refusal::InvalidTarget)?;
                let path = (port != site.port || limits != site.limits)
                    .then(|| Box::new(Settings { port, limits }));
                Destination { site, path }
            };
            let host = authority.to_string();
            forwarding::prepare(&mut request.headers, &host, client)?;
            // The server counts the bytes too, because a chunked body has no
            // announced length.
            if announced_length(&request.headers) > Some(destination.limits().body_bytes()) {
                return Err(Refusal::BodyTooLarge);
            }
            if let Some(headers) = headers {
                headers.immutable = response::immutable(
                    &site.response,
                    &request.method,
                    request.uri.path(),
                    normal,
                );
            }
            Ok(Action::Proxy(destination))
        }
        Route::Redirect(site) => location(site, client.scheme(), host, authority.port(), request),
    }
}

// Validate before redirects, but compare only after them. OPTIONS * has no path.
fn readings<'a>(site: &Site, raw: &'a [u8]) -> Result<Vec<Cow<'a, [u8]>>, Refusal> {
    if raw == b"*" || (site.paths.is_empty() && site.access.is_none() && site.maintenance.is_none())
    {
        return Ok(Vec::new());
    }
    paths::readings(raw).ok_or(Refusal::InvalidTarget)
}

fn small(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

/// A redirect to the same path on another scheme, host or port.
fn location<'a>(
    site: &'a Site,
    scheme: &str,
    host: &str,
    port: Option<u16>,
    request: &Parts,
) -> Result<Action<'a>, Refusal> {
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    // The target "*" has no path of its own.
    let path = Some(request.uri.path()).filter(|path| path.starts_with('/'));
    let path = path.unwrap_or("/");
    let query = request.uri.query().map(|query| format!("?{query}"));
    let query = query.unwrap_or_default();
    HeaderValue::try_from(format!("{scheme}://{host}{port}{path}{query}"))
        .map(|location| Action::Redirect(site, location))
        .map_err(|_| Refusal::InvalidTarget)
}

#[cfg(test)]
mod tests {
    use http::{Request, Version};

    use super::*;
    use crate::config::Config;
    use crate::tls::Names;

    /// A server without HTTPS.
    fn plain(challenges: &Challenges) -> Https<'_> {
        Https {
            port: None,
            covers: &|_| true,
            challenges,
        }
    }

    fn decide_for(host: &str, target: &str, secure: bool) -> Result<String, Refusal> {
        let challenges = Challenges::default();
        decide_with(plain(&challenges), host, target, secure)
    }

    fn decide_with(
        https: Https<'_>,
        host: &str,
        target: &str,
        secure: bool,
    ) -> Result<String, Refusal> {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        let method = if target == "*" {
            Method::OPTIONS
        } else {
            Method::GET
        };
        let request = Request::builder().method(method).uri(target);
        let mut request = request
            .header("host", host)
            .body(())
            .unwrap()
            .into_parts()
            .0;
        // The certificate of the site covers names of the other one, and one of nobody.
        let site = match router.resolve(host) {
            Some(Route::Proxy(site) | Route::Redirect(site)) => site.id(),
            None => "nobody".into(),
        };
        let all = [
            "example.com",
            "example.org",
            "www.example.com",
            "shop.example.com",
            "example.net",
        ];
        let names = Names::new(&site, all);
        let peer = Peer {
            address: Ipv4Addr::new(192, 0, 2, 1).into(),
            port: if secure { 443 } else { 80 },
            names: secure.then_some(&names),
        };
        Ok(match decide(&router, https, &mut request, &peer).1? {
            Action::Challenge(answer) => format!("answer {answer}"),
            Action::Redirect(_, location) => location.to_str().unwrap().to_owned(),
            Action::Proxy(site) => {
                assert_eq!(request.headers["x-forwarded-for"], "192.0.2.1");
                let host = request.headers["host"].to_str().unwrap();
                format!("{} for {host}", site.upstream().unwrap())
            }
        })
    }

    #[test]
    fn only_plain_get_and_head_can_select_a_public_file() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        let peer = Peer {
            address: Ipv4Addr::new(192, 0, 2, 1).into(),
            port: 80,
            names: None,
        };
        let challenges = Challenges::default();
        for method in [
            "GET", "HEAD", "get", "head", "POST", "PUT", "DELETE", "OPTIONS", "TRACE", "OTHER",
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri("/a.css")
                .header("host", "example.com")
                .header("if-match", "*")
                .header("if-none-match", "*")
                .header("if-modified-since", "yesterday")
                .header("if-unmodified-since", "yesterday")
                .header("range", "bytes=0-9")
                .header("if-range", "bad")
                .body(())
                .unwrap()
                .into_parts()
                .0;
            let before = request.headers.clone();
            let action = decide(&router, plain(&challenges), &mut request, &peer).1;
            assert!(matches!(action, Ok(Action::Proxy(_))), "{method}");
            assert_eq!(request.method, method);
            for (name, value) in &before {
                assert_eq!(request.headers[name], value, "{method} {name}");
            }
            let file = crate::files::wanted(&request, false, false);
            assert_eq!(file.is_some(), matches!(method, "GET" | "HEAD"));
            assert!(crate::files::wanted(&request, true, false).is_none());
        }
    }

    #[test]
    fn max_forwards_on_trace_and_options() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        let peer = Peer {
            address: Ipv4Addr::new(192, 0, 2, 1).into(),
            port: 80,
            names: None,
        };
        let challenges = Challenges::default();
        for (method, path) in [("TRACE", "/"), ("OPTIONS", "*")] {
            for count in ["0", "1"] {
                let mut request = Request::builder()
                    .method(method)
                    .uri(path)
                    .header("host", "example.com")
                    .header("max-forwards", count)
                    .body(())
                    .unwrap()
                    .into_parts()
                    .0;
                let action = decide(&router, plain(&challenges), &mut request, &peer).1;
                // Known difference from 7.6.2. Even zero goes to the application.
                assert!(matches!(action, Ok(Action::Proxy(_))), "{method} {count}");
                assert_eq!(request.headers["max-forwards"], count);
            }
        }
    }

    #[test]
    fn proxies_configured_names_with_a_normalised_host() {
        for (host, expected) in [
            ("example.com", "127.0.0.1:8001 for example.com"),
            ("Example.ORG.", "127.0.0.1:8001 for example.org"),
            (
                "shop.example.com:443",
                "127.0.0.1:8002 for shop.example.com:443",
            ),
        ] {
            assert_eq!(decide_for(host, "/", true).unwrap(), expected);
        }
    }

    #[test]
    fn redirects_keep_the_scheme_port_path_and_query() {
        let www = "www.example.com";
        for (host, target, secure, expected) in [
            (www, "/a%20b?c=d&e", true, "https://example.com/a%20b?c=d&e"),
            (www, "/", false, "http://example.com/"),
            (
                "WWW.example.com:8443",
                "/",
                true,
                "https://example.com:8443/",
            ),
            (
                www,
                "//example.org/",
                true,
                "https://example.com//example.org/",
            ),
            (www, "/?", true, "https://example.com/?"),
            (
                www,
                "http://www.example.com?a",
                true,
                "https://example.com/?a",
            ),
            (www, "*", true, "https://example.com/"),
        ] {
            assert_eq!(decide_for(host, target, secure).unwrap(), expected);
        }
    }

    #[test]
    fn plain_requests_move_to_https_once_there_is_a_certificate() {
        let challenges = Challenges::default();
        for (port, names, host, target, secure, expected) in [
            (
                443,
                &["example.com"][..],
                "example.com",
                "/a?b=c",
                false,
                "https://example.com/a?b=c",
            ),
            (
                443,
                &["example.com"],
                "Example.com.:80",
                "/",
                false,
                "https://example.com/",
            ),
            (
                8443,
                &["example.com"],
                "example.com:8080",
                "/",
                false,
                "https://example.com:8443/",
            ),
            (
                443,
                &["example.com"],
                "example.com",
                "*",
                false,
                "https://example.com/",
            ),
            // One step instead of two, even if the old name has no certificate.
            (
                443,
                &["example.com"],
                "www.example.com",
                "/a",
                false,
                "https://example.com/a",
            ),
            // An alias keeps its own name.
            (
                443,
                &["example.com", "example.org"],
                "example.org",
                "/",
                false,
                "https://example.org/",
            ),
            // No certificate yet, or only for other names.
            (
                443,
                &[],
                "example.com",
                "/",
                false,
                "127.0.0.1:8001 for example.com",
            ),
            (
                443,
                &["example.com"],
                "example.org",
                "/",
                false,
                "127.0.0.1:8001 for example.org",
            ),
            (
                443,
                &["www.example.com"],
                "www.example.com",
                "/a",
                false,
                "http://example.com/a",
            ),
            // Already there.
            (
                443,
                &["example.com"],
                "example.com",
                "/",
                true,
                "127.0.0.1:8001 for example.com",
            ),
        ] {
            let https = Https {
                port: Some(port),
                covers: &|host| names.contains(&host),
                challenges: &challenges,
            };
            let decision = decide_with(https, host, target, secure);
            assert_eq!(decision.unwrap(), expected, "{host}{target}");
        }
        let https = Https {
            port: Some(443),
            covers: &|_| true,
            challenges: &challenges,
        };
        let decision = decide_with(https, "example.net", "/", false);
        assert_eq!(decision, Err(Refusal::UnknownHost));
    }

    #[test]
    fn a_challenge_comes_before_every_redirect() {
        let challenges = Challenges::default();
        let _first = challenges.wait("example.com", "token", "one").unwrap();
        let _second = challenges.wait("www.example.com", "token", "two").unwrap();
        let https = Https {
            port: Some(443),
            covers: &|_| true,
            challenges: &challenges,
        };
        let path = "/.well-known/acme-challenge/token";
        for secure in [false, true] {
            for (host, expected) in [("example.com", "one"), ("WWW.Example.com:80", "two")] {
                let decision = decide_with(https, host, path, secure);
                assert_eq!(decision.unwrap(), format!("answer {expected}"));
            }
        }
        // Everything else follows the rules like a normal path.
        for (host, path) in [
            ("shop.example.com", path),
            ("example.com", "/.well-known/acme-challenge/other"),
            ("example.com", "/.well-known/acme-challenge/"),
            ("example.com", "/.well-known/acme-challenge/token/"),
            ("example.com", "/.well-known/acme-challenge/../../token"),
        ] {
            let decision = decide_with(https, host, path, false);
            assert_eq!(decision.unwrap(), format!("https://{host}{path}"));
        }
        let decision = decide_with(https, "example.net", path, false);
        assert_eq!(decision, Err(Refusal::UnknownHost));
    }

    #[test]
    fn a_connection_serves_the_site_of_its_certificate_also_after_a_reload() {
        let other = Err(Refusal::OtherCertificate);
        let challenges = Challenges::default();
        let _wait = challenges.wait("moved", "token", "answer").unwrap();
        // The connection began with a certificate of the site "one" for these names.
        let names = Names::new("one", ["one", "moved", "old"]);
        let peer = Peer {
            address: Ipv4Addr::LOCALHOST.into(),
            port: 443,
            names: Some(&names),
        };
        for (what, sites, host, expected) in [
            (
                "nothing",
                "host = 'one'\naliases = ['moved']\nport = 1\n",
                "moved",
                Ok(()),
            ),
            (
                "letters",
                "host = 'ONE'\naliases = ['Moved']\nport = 1\n",
                "MOVED",
                Ok(()),
            ),
            (
                "the port",
                "host = 'one'\naliases = ['moved']\nport = 2\n",
                "moved",
                Ok(()),
            ),
            (
                "host",
                "id = 'one'\nhost = 'moved'\nport = 1\n",
                "moved",
                Ok(()),
            ),
            (
                "redirect",
                "host = 'one'\nredirect_from = ['old']\nport = 1\n",
                "old",
                Ok(()),
            ),
            (
                "an alias that redirects now",
                "host = 'one'\nredirect_from = ['moved']\nport = 1\n",
                "moved",
                Ok(()),
            ),
            (
                "the owner",
                "host = 'one'\nport = 1\n[[sites]]\nhost = 'two'\naliases = ['moved']\nport = 2\n",
                "moved",
                other,
            ),
            (
                "the owner of a redirect",
                "host = 'one'\nport = 1\n[[sites]]\nhost = 'two'\nredirect_from = ['old']\nport = 2\n",
                "old",
                other,
            ),
            (
                "the id",
                "id = 'two'\nhost = 'one'\nport = 1\n",
                "one",
                other,
            ),
            // Another site is called as the first one was.
            (
                "host and id",
                "id = 'two'\nhost = 'moved'\nport = 1\n",
                "moved",
                other,
            ),
            // The certificate never had it.
            (
                "a new name",
                "host = 'one'\naliases = ['new']\nport = 1\n",
                "new",
                other,
            ),
            (
                "the end of a name",
                "host = 'one'\nport = 1\n",
                "moved",
                Err(Refusal::UnknownHost),
            ),
        ] {
            let config = Config::parse(&format!("[[sites]]\n{sites}")).unwrap();
            let router = Router::new(&config).unwrap();
            for path in ["/", "/.well-known/acme-challenge/token"] {
                let request = Request::get(path).header("host", host);
                let mut request = request.body(()).unwrap().into_parts().0;
                let decision = decide(&router, plain(&challenges), &mut request, &peer)
                    .1
                    .map(drop);
                assert_eq!(decision, expected, "{what}: {host}{path}");
            }
        }
    }

    #[test]
    fn a_body_may_be_as_large_as_the_limit_of_its_site() {
        let input = "[[sites]]\nhost = 'small'\nport = 1\nlimits = { body_mib = 1 }\n\
                     redirect_from = ['old']\n[[sites]]\nhost = 'large'\nport = 2\n";
        let config = Config::parse(input).unwrap();
        let router = Router::new(&config).unwrap();
        let peer = Peer {
            address: Ipv4Addr::LOCALHOST.into(),
            port: 80,
            names: None,
        };
        let challenges = Challenges::default();
        let large = Err(Refusal::BodyTooLarge);
        for (host, name, value, expected) in [
            ("small", "content-length", "0", Ok(())),
            ("small", "content-length", "1048576", Ok(())),
            ("small", "content-length", "1048577", large),
            ("small", "content-length", "18446744073709551615", large),
            ("small", "transfer-encoding", "chunked", Ok(())),
            ("small", "accept", "*/*", Ok(())),
            ("large", "content-length", "1048577", Ok(())),
            ("large", "content-length", "67108864", Ok(())),
            ("large", "content-length", "67108865", large),
            // A redirect does not read the body, so its size does not matter.
            ("old", "content-length", "1048577", Ok(())),
            // Checks on the whole request come first.
            (
                "other",
                "content-length",
                "1048577",
                Err(Refusal::UnknownHost),
            ),
        ] {
            let request = Request::post("/").header("host", host).header(name, value);
            let mut request = request.body(()).unwrap().into_parts().0;
            let decision = decide(&router, plain(&challenges), &mut request, &peer)
                .1
                .map(drop);
            assert_eq!(decision, expected, "{host} {name}: {value}");
        }
    }

    #[test]
    fn unknown_hosts_never_reach_a_site() {
        for host in ["example.net", "192.0.2.1", "[::1]", "www.example.org"] {
            assert_eq!(decide_for(host, "/", false), Err(Refusal::UnknownHost));
        }
        // Not even with a certificate.
        let decision = decide_for("example.net", "/", true);
        assert_eq!(decision, Err(Refusal::UnknownHost));
    }

    #[test]
    fn a_secured_connection_serves_only_the_names_of_its_certificate() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        // The certificate of the first site lacks one of its aliases.
        let names = Names::new("example.com", ["example.com", "www.example.com"]);
        let challenges = Challenges::default();
        let other = Err(Refusal::OtherCertificate);
        for (version, target, host, secure, expected) in [
            (Version::HTTP_11, "/", Some("example.com"), true, Ok(())),
            (
                Version::HTTP_11,
                "/",
                Some("EXAMPLE.com.:8443"),
                true,
                Ok(()),
            ),
            (Version::HTTP_11, "/", Some("www.example.com"), true, Ok(())),
            (Version::HTTP_11, "/", Some("example.org"), true, other),
            (Version::HTTP_11, "/", Some("shop.example.com"), true, other),
            (Version::HTTP_11, "/", Some("example.net"), true, other),
            (Version::HTTP_2, "https://example.com/", None, true, Ok(())),
            (Version::HTTP_2, "https://example.org/", None, true, other),
            (
                Version::HTTP_2,
                "https://shop.example.com/",
                None,
                true,
                other,
            ),
            // The scheme does not change which site it is.
            (Version::HTTP_2, "http://example.com/", None, true, Ok(())),
            (
                Version::HTTP_2,
                "http://shop.example.com/",
                None,
                true,
                other,
            ),
            // Two names are refused before anyone asks which one counts.
            (
                Version::HTTP_2,
                "https://example.com/",
                Some("shop.example.com"),
                true,
                Err(Refusal::ConflictingHost),
            ),
            (
                Version::HTTP_11,
                "https://example.com/",
                Some("example.com"),
                false,
                Err(Refusal::NotSecured),
            ),
            (
                Version::HTTP_11,
                "/",
                Some("shop.example.com"),
                false,
                Ok(()),
            ),
        ] {
            let mut request = Request::builder().version(version).uri(target);
            if let Some(host) = host {
                request = request.header("host", host);
            }
            let mut request = request.body(()).unwrap().into_parts().0;
            let peer = Peer {
                address: Ipv4Addr::LOCALHOST.into(),
                port: 443,
                names: secure.then_some(&names),
            };
            let decision = decide(&router, plain(&challenges), &mut request, &peer)
                .1
                .map(drop);
            assert_eq!(decision, expected, "{target} for {host:?}");
        }
    }
}
