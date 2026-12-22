//! What to do with each request.
//!
//! Only the port comes from the site. The request cannot select an address.

use std::net::{Ipv4Addr, SocketAddrV4};

use http::header::HeaderValue;
use http::request::Parts;

use crate::config::Site;
use crate::forwarding::{self, Peer};
use crate::request::{Refusal, announced_length, validate};
use crate::routing::{Route, Router};

/// Resolve a validated site to its local application server.
pub fn upstream(site: &Site) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, site.port)
}

/// The outcome for a request that passed every check.
#[derive(Debug, PartialEq, Eq)]
pub enum Action<'a> {
    /// Send the request to this site. Its headers are ready to forward.
    Proxy(&'a Site),
    /// Answer with a permanent redirect to this URL.
    Redirect(HeaderValue),
}

/// Check and route one request, and prepare its headers for the application.
///
/// # Errors
///
/// Returns the reason to refuse the request. Its headers may have changed.
pub fn decide<'a>(
    router: &'a Router<'_>,
    request: &mut Parts,
    peer: &Peer,
) -> Result<Action<'a>, Refusal> {
    let authority = validate(request)?;
    match router.route(&authority).ok_or(Refusal::UnknownHost)? {
        Route::Proxy(site) => {
            let host = authority.to_string();
            forwarding::prepare(&mut request.headers, &host, peer)?;
            // The server counts the bytes too, because a chunked body has no
            // announced length.
            if announced_length(&request.headers) > Some(site.limits.body_bytes()) {
                return Err(Refusal::BodyTooLarge);
            }
            Ok(Action::Proxy(site))
        }
        Route::Redirect(primary) => {
            let scheme = peer.scheme();
            let port = authority.port().map(|port| format!(":{port}"));
            let port = port.unwrap_or_default();
            // The target "*" has no path of its own.
            let path = Some(request.uri.path()).filter(|path| path.starts_with('/'));
            let path = path.unwrap_or("/");
            let query = request.uri.query().map(|query| format!("?{query}"));
            let query = query.unwrap_or_default();
            HeaderValue::try_from(format!("{scheme}://{primary}{port}{path}{query}"))
                .map(Action::Redirect)
                .map_err(|_| Refusal::InvalidTarget)
        }
    }
}

#[cfg(test)]
mod tests {
    use http::{Method, Request};

    use super::*;
    use crate::config::Config;

    fn decide_for(host: &str, target: &str, secure: bool) -> Result<String, Refusal> {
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
        let peer = Peer {
            address: Ipv4Addr::new(192, 0, 2, 1).into(),
            port: if secure { 443 } else { 80 },
            secure,
        };
        Ok(match decide(&router, &mut request, &peer)? {
            Action::Redirect(location) => location.to_str().unwrap().to_owned(),
            Action::Proxy(site) => {
                assert_eq!(request.headers["x-forwarded-for"], "192.0.2.1");
                let host = request.headers["host"].to_str().unwrap();
                format!("{} for {host}", upstream(site))
            }
        })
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
    fn a_body_may_be_as_large_as_the_limit_of_its_site() {
        let input = "[[sites]]\nhost = 'small'\nport = 1\nlimits = { body_mib = 1 }\n\
                     redirect_from = ['old']\n[[sites]]\nhost = 'large'\nport = 2\n";
        let config = Config::parse(input).unwrap();
        let router = Router::new(&config).unwrap();
        let peer = Peer {
            address: Ipv4Addr::LOCALHOST.into(),
            port: 80,
            secure: false,
        };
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
            let decision = decide(&router, &mut request, &peer).map(drop);
            assert_eq!(decision, expected, "{host} {name}: {value}");
        }
    }

    #[test]
    fn unknown_hosts_never_reach_a_site() {
        for host in ["example.net", "192.0.2.1", "[::1]", "www.example.org"] {
            assert_eq!(decide_for(host, "/", true), Err(Refusal::UnknownHost));
        }
    }
}
