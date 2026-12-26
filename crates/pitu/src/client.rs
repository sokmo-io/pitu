//! Who asks, and how that visitor reached the site.
//!
//! Without a proxy, the connection says it. Behind a proxy that the site trusts, one
//! header does. Anybody can send such headers, so they count only on a connection that
//! comes from the proxy itself.

use std::net::{IpAddr, SocketAddr};

use http::header::{HeaderMap, HeaderValue};

use crate::authority::Authority;
use crate::config::{Config, ProxyHeader, Site, is_near};
use crate::forwarding::Peer;

/// So many proxies one after the other are looked through. Without an end, a long list
/// of trusted addresses would cost a search for each.
pub const MOST_PROXIES: usize = 32;

/// The visitor of one request, as far as Pitu believes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    /// Never IPv4 in the form of IPv6.
    pub address: IpAddr,
    /// Whether the visitor used HTTPS.
    pub is_secure: bool,
    /// The port that the visitor used.
    pub port: u16,
    /// How the request came, if a trusted proxy sent it.
    pub proxy: Option<Proxy>,
}

/// What stands out about a request from a trusted proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proxy {
    /// It states the visitor. If not, the address is the one of the proxy.
    pub names_visitor: bool,
    /// The visitor used HTTPS, and then the request crossed the internet without it.
    pub is_exposed: bool,
}

impl Client {
    /// The visitor is whoever opened the connection.
    pub fn direct(peer: &Peer<'_>) -> Self {
        Self {
            address: peer.address.to_canonical(),
            is_secure: peer.names.is_some(),
            port: peer.port,
            proxy: None,
        }
    }

    /// The visitor of a request to `site`. The headers have to be those that arrived,
    /// before anything is removed: a `Connection` header can name any of them.
    pub fn of(
        config: &Config,
        site: &Site,
        authority: &Authority<'_>,
        headers: &HeaderMap,
        peer: &Peer<'_>,
    ) -> Self {
        let direct = Self::direct(peer);
        let Some(proxies) = &site.trusted_proxies else {
            return direct;
        };
        let is_proxy = |address| config.trusts(proxies, address);
        if !is_proxy(direct.address) {
            return direct;
        }
        let address = match proxies.header {
            ProxyHeader::XForwardedFor => last_visitor(headers, is_proxy),
            ProxyHeader::CfConnectingIp => only(headers, "cf-connecting-ip").and_then(plain),
        };
        let stated = only(headers, "x-forwarded-proto").and_then(scheme);
        let is_secure = stated.unwrap_or(direct.is_secure);
        // The port of this connection is one between the proxy and Pitu. A visitor who
        // used an unusual one has it in the host.
        let usual = stated.map(|is_secure| if is_secure { 443 } else { 80 });
        Self {
            address: address.unwrap_or(direct.address),
            is_secure,
            port: authority.port().or(usual).unwrap_or(direct.port),
            proxy: Some(Proxy {
                names_visitor: address.is_some(),
                is_exposed: is_secure && !direct.is_secure && !is_near(direct.address),
            }),
        }
    }

    /// The scheme that the visitor used.
    pub fn scheme(&self) -> &'static str {
        if self.is_secure { "https" } else { "http" }
    }
}

/// Read `X-Forwarded-For` from right to left. Each proxy adds at the right whom it saw, so
/// the first address that is no proxy is the visitor. What stands left of it can come from
/// the visitor, and nobody looks at it.
///
/// An entry without an address ends the search, also an empty one: whatever stands left of
/// it was not confirmed by the proxy that wrote it.
fn last_visitor(headers: &HeaderMap, is_proxy: impl Fn(IpAddr) -> bool) -> Option<IpAddr> {
    let values = headers.get_all("x-forwarded-for").iter().rev();
    let entries = values.flat_map(|value| value.as_bytes().rsplit(|&byte| byte == b','));
    let mut last = None;
    for address in entries.take(MOST_PROXIES).map_while(entry) {
        last = Some(address);
        if !is_proxy(address) {
            break;
        }
    }
    last
}

/// An address in a list. Some proxies add the port, and then IPv6 has brackets.
fn entry(text: &[u8]) -> Option<IpAddr> {
    let text = std::str::from_utf8(text.trim_ascii()).ok()?;
    let bare = text
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'));
    let address = match bare {
        Some(bare) => IpAddr::V6(bare.parse().ok()?),
        None => match text.parse() {
            Ok(address) => address,
            // This also takes the name of an interface, which means nothing here.
            Err(_) if text.contains('%') => return None,
            Err(_) => text.parse::<SocketAddr>().ok()?.ip(),
        },
    };
    Some(address.to_canonical())
}

/// Exactly one address and nothing else.
fn plain(value: &HeaderValue) -> Option<IpAddr> {
    let text = std::str::from_utf8(value.as_bytes().trim_ascii()).ok()?;
    let address: IpAddr = text.parse().ok()?;
    Some(address.to_canonical())
}

/// Whether the visitor used HTTPS.
fn scheme(value: &HeaderValue) -> Option<bool> {
    let text = value.as_bytes();
    if text.eq_ignore_ascii_case(b"https") {
        Some(true)
    } else if text.eq_ignore_ascii_case(b"http") {
        Some(false)
    } else {
        None
    }
}

/// The value of a header that is there once.
fn only<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use http::header::HeaderName;

    use super::*;
    use crate::tls::Names;

    /// The proxy is 203.0.113.0/28, and a second one of the site stands at 10.0.0.0/8. The
    /// other site has a proxy of its own.
    const CONFIG: &str = "[networks]\n\
        front = ['203.0.113.0/28', '2001:db8:f::/48']\ninside = ['10.0.0.0/8', '127.0.0.1']\n\
        other = ['198.51.100.0/24']\n\
        [[sites]]\nhost = 'list'\nport = 1\n\
        trusted_proxies = { from = ['front', 'inside'], header = 'x-forwarded-for' }\n\
        [[sites]]\nhost = 'one'\nport = 2\n\
        trusted_proxies = { from = ['front', 'inside'], header = 'cf-connecting-ip' }\n\
        [[sites]]\nhost = 'none'\nport = 3\n\
        [[sites]]\nhost = 'other'\nport = 4\n\
        trusted_proxies = { from = ['other'], header = 'x-forwarded-for' }\n";
    const FOR: &str = "x-forwarded-for";
    const CF: &str = "cf-connecting-ip";
    const PROTO: &str = "x-forwarded-proto";

    /// The visitor of a request to `host`, from a peer with or without TLS.
    fn visitor(host: &str, peer: &str, secure: bool, headers: &[(&str, &[u8])]) -> Client {
        let config = Config::parse(CONFIG).unwrap();
        let authority = Authority::parse(host).unwrap();
        let mut sites = config.sites.iter();
        let site = sites.find(|site| site.host == authority.host()).unwrap();
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let name: HeaderName = name.parse().unwrap();
            map.append(name, HeaderValue::from_bytes(value).unwrap());
        }
        let names = Names::new("list", ["list"]);
        let peer = Peer {
            address: peer.parse().unwrap(),
            port: if secure { 8443 } else { 8080 },
            names: secure.then_some(&names),
        };
        Client::of(&config, site, &authority, &map, &peer)
    }

    const PROXY: &str = "203.0.113.1";

    #[test]
    fn a_list_is_read_from_its_end_to_the_first_visitor() {
        let long = "10.0.0.1,".repeat(MOST_PROXIES) + "10.0.0.1";
        let long_after_visitor = format!("192.0.2.9,{}", "10.0.0.1,".repeat(31) + "10.0.0.2");
        for (values, expected) in [
            // One, and then behind a second proxy.
            (&["192.0.2.9"][..], Some("192.0.2.9")),
            (&["192.0.2.9, 10.0.0.1"], Some("192.0.2.9")),
            (&["192.0.2.9,10.0.0.1 ,\t203.0.113.2"], Some("192.0.2.9")),
            // What a visitor wrote stands left of what the proxy saw.
            (&["1.1.1.1, 192.0.2.9"], Some("192.0.2.9")),
            (&["10.0.0.7, 192.0.2.9"], Some("192.0.2.9")),
            (&["1.1.1.1, 192.0.2.9, 10.0.0.1"], Some("192.0.2.9")),
            (&["junk, \"', 192.0.2.9"], Some("192.0.2.9")),
            // A proxy that nobody trusts is the visitor, whatever it says.
            (&["1.1.1.1, 198.51.100.1, 10.0.0.1"], Some("198.51.100.1")),
            // Several headers are one list.
            (&["1.1.1.1", "192.0.2.9"], Some("192.0.2.9")),
            (&["192.0.2.9", "10.0.0.1"], Some("192.0.2.9")),
            (
                &["1.1.1.1", "192.0.2.9", "10.0.0.1, 10.0.0.2"],
                Some("192.0.2.9"),
            ),
            // Only proxies: the one that is farthest away.
            (&["10.0.0.3, 10.0.0.1"], Some("10.0.0.3")),
            // An end inside the list. The last address before it is the visitor.
            (&["192.0.2.9, , 10.0.0.1"], Some("10.0.0.1")),
            (&["192.0.2.9, unknown, 10.0.0.1"], Some("10.0.0.1")),
            (&["192.0.2.9, _hidden, 10.0.0.1"], Some("10.0.0.1")),
            (&["192.0.2.9", "", "10.0.0.1"], Some("10.0.0.1")),
            // Nothing at the end that is an address.
            (&[], None),
            (&[""], None),
            (&[","], None),
            (&["192.0.2.9,"], None),
            (&["192.0.2.9", ""], None),
            (&["192.0.2.9, unknown"], None),
            (&["192.0.2.9;10.0.0.1"], None),
            (&["192.0.2.9 10.0.0.1"], None),
            (&["for=192.0.2.9"], None),
            (&["\"192.0.2.9\""], None),
            // The forms of an address, with and without a port.
            (&["192.0.2.9:54321"], Some("192.0.2.9")),
            (&["192.0.2.9:0"], Some("192.0.2.9")),
            (&["192.0.2.9:"], None),
            (&["192.0.2.9:65536"], None),
            (&["192.0.2.9:http"], None),
            (&["2001:db8::9"], Some("2001:db8::9")),
            (&["2001:DB8:0::9"], Some("2001:db8::9")),
            (&["[2001:db8::9]"], Some("2001:db8::9")),
            (&["[2001:db8::9]:443"], Some("2001:db8::9")),
            (&["2001:db8::9, [2001:db8:f::1]:443"], Some("2001:db8::9")),
            (&["::ffff:192.0.2.9"], Some("192.0.2.9")),
            (&["[::ffff:192.0.2.9]:80"], Some("192.0.2.9")),
            (&["192.0.2.9, ::ffff:10.0.0.1"], Some("192.0.2.9")),
            (&["[192.0.2.9]"], None),
            (&["[2001:db8::9"], None),
            (&["2001:db8::9]"], None),
            (&["[2001:db8::9]443"], None),
            (&["[[2001:db8::9]]"], None),
            (&["fe80::1%eth0"], None),
            (&["fe80::1%1"], None),
            (&["[fe80::1%1]:80"], None),
            // What other programs read as an address.
            (&["192.0.2"], None),
            (&["192.0.2.009"], None),
            (&["0xc0.0.2.9"], None),
            (&["3221225993"], None),
            (&["192.0.2.9/32"], None),
            (&["+192.0.2.9"], None),
            (&["\u{ff11}92.0.2.9"], None),
            // As long as it likes, and with a visitor behind the most proxies that count.
            (&[&long, "10.9.9.9"], Some("10.0.0.1")),
            (&[&long_after_visitor], Some("10.0.0.1")),
        ] {
            let headers: Vec<_> = values.iter().map(|value| (FOR, value.as_bytes())).collect();
            for peer in [PROXY, "::ffff:203.0.113.1", "127.0.0.1", "2001:db8:f::1"] {
                let found = visitor("list", peer, true, &headers);
                let names_visitor = found.proxy.unwrap().names_visitor;
                let proxy: IpAddr = peer.parse().unwrap();
                let expected = expected.map(|address| address.parse().unwrap());
                assert_eq!(names_visitor, expected.is_some(), "{values:?}");
                let expected = expected.unwrap_or(proxy.to_canonical());
                assert_eq!(found.address, expected, "{values:?}");
            }
        }
    }

    #[test]
    fn a_visitor_behind_too_many_proxies_is_not_found() {
        for (proxies, found) in [(0, true), (30, true), (31, true), (32, false), (500, false)] {
            let mut list = "192.0.2.9".to_owned();
            for number in 0..proxies {
                write!(list, ", 10.0.{}.{}", number / 256, number % 256).unwrap();
            }
            let visitor = visitor("list", PROXY, true, &[(FOR, list.as_bytes())]);
            let expected: IpAddr = "192.0.2.9".parse().unwrap();
            assert_eq!(visitor.address == expected, found, "{proxies}");
        }
    }

    #[test]
    fn the_header_for_one_address_has_one() {
        for (values, expected) in [
            (&["192.0.2.9"][..], Some("192.0.2.9")),
            (&[" 192.0.2.9 "], Some("192.0.2.9")),
            (&["2001:db8::9"], Some("2001:db8::9")),
            (&["::ffff:192.0.2.9"], Some("192.0.2.9")),
            // An address of the proxy itself is one as well.
            (&["203.0.113.2"], Some("203.0.113.2")),
            (&[], None),
            (&[""], None),
            (&["192.0.2.9", "192.0.2.9"], None),
            (&["192.0.2.9", "1.1.1.1"], None),
            (&["192.0.2.9, 1.1.1.1"], None),
            (&["192.0.2.9,"], None),
            (&["192.0.2.9:443"], None),
            (&["[2001:db8::9]"], None),
            (&["fe80::1%1"], None),
            (&["unknown"], None),
        ] {
            let headers: Vec<_> = values.iter().map(|value| (CF, value.as_bytes())).collect();
            let found = visitor("one", PROXY, true, &headers);
            assert_eq!(
                found.proxy.unwrap().names_visitor,
                expected.is_some(),
                "{values:?}"
            );
            assert_eq!(
                found.address.to_string(),
                expected.unwrap_or(PROXY),
                "{values:?}"
            );
        }
    }

    #[test]
    fn only_the_proxy_of_the_site_and_its_one_header_count() {
        let all: [(&str, &[u8]); 7] = [
            (FOR, b"192.0.2.1"),
            (CF, b"192.0.2.2"),
            ("x-real-ip", b"192.0.2.3"),
            ("true-client-ip", b"192.0.2.4"),
            ("forwarded", b"for=192.0.2.5"),
            ("x_forwarded_for", b"192.0.2.6"),
            (PROTO, b"https"),
        ];
        for (host, peer, expected) in [
            ("list", PROXY, "192.0.2.1"),
            ("one", PROXY, "192.0.2.2"),
            // Nobody else, also not the proxy of another site.
            ("list", "192.0.2.77", "192.0.2.77"),
            ("one", "203.0.113.16", "203.0.113.16"),
            ("list", "198.51.100.1", "198.51.100.1"),
            ("other", "198.51.100.1", "192.0.2.1"),
            ("other", PROXY, PROXY),
            ("none", PROXY, PROXY),
            ("none", "127.0.0.1", "127.0.0.1"),
        ] {
            let found = visitor(host, peer, false, &all);
            assert_eq!(found.address.to_string(), expected, "{host} from {peer}");
            // The scheme and the port come from the same proxy or from nobody.
            let is_believed = expected != peer;
            assert_eq!(found.proxy.is_some(), is_believed);
            assert_eq!(found.is_secure, is_believed);
            assert_eq!(found.port, if is_believed { 443 } else { 8080 });
        }
        // The other header alone changes nothing.
        for (host, name) in [("one", FOR), ("list", CF), ("list", "x_forwarded_for")] {
            let found = visitor(host, PROXY, true, &[(name, b"192.0.2.1")]);
            assert_eq!(found.address.to_string(), PROXY, "{host} {name}");
            assert!(!found.proxy.unwrap().names_visitor);
        }
    }

    #[test]
    fn a_connection_header_hides_no_address() {
        for (host, name) in [("list", FOR), ("one", CF)] {
            let headers: [(&str, &[u8]); 2] =
                [("connection", name.as_bytes()), (name, b"192.0.2.9")];
            let found = visitor(host, PROXY, true, &headers);
            assert_eq!(found.address.to_string(), "192.0.2.9");
        }
    }

    #[test]
    fn a_proxy_states_the_scheme_and_the_host_has_the_port() {
        for (host, secure, values, scheme, port) in [
            ("list", false, &["https"][..], "https", 443),
            ("list", false, &["HTTPS"], "https", 443),
            ("list", true, &["http"], "http", 80),
            ("list", true, &["https"], "https", 443),
            ("list", false, &["http"], "http", 80),
            ("list:8443", false, &["https"], "https", 8443),
            ("list:8080", true, &["http"], "http", 8080),
            ("list:2053", false, &[], "http", 2053),
            // Nothing that Pitu understands, so the connection says it.
            ("list", false, &[], "http", 8080),
            ("list", true, &[], "https", 8443),
            ("list", false, &["https", "https"], "http", 8080),
            ("list", false, &["https", "http"], "http", 8080),
            ("list", false, &["https, http"], "http", 8080),
            ("list", false, &["https,https"], "http", 8080),
            ("list", true, &["wss"], "https", 8443),
            ("list", true, &[""], "https", 8443),
        ] {
            let headers: Vec<_> = values.iter().map(|v| (PROTO, v.as_bytes())).collect();
            let found = visitor(host, PROXY, secure, &headers);
            assert_eq!(
                (found.scheme(), found.port),
                (scheme, port),
                "{host} {values:?}"
            );
        }
        // Without a proxy the host says nothing about the port.
        assert_eq!(visitor("none:1234", PROXY, true, &[]).port, 8443);
    }

    #[test]
    fn a_way_across_the_internet_without_https_stands_out() {
        for (peer, secure, proto, expected) in [
            (PROXY, false, "https", true),
            ("2001:db8:f::1", false, "https", true),
            // The way is encrypted, or the visitor did not ask for that.
            (PROXY, true, "https", false),
            (PROXY, false, "http", false),
            // The way does not cross the internet.
            ("10.0.0.1", false, "https", false),
            ("127.0.0.1", false, "https", false),
            ("::ffff:10.0.0.1", false, "https", false),
        ] {
            let found = visitor("list", peer, secure, &[(PROTO, proto.as_bytes())]);
            assert_eq!(found.proxy.unwrap().is_exposed, expected, "{peer} {proto}");
        }
    }
}
