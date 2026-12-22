//! The host and port a request names.

use std::borrow::Cow;
use std::fmt;
use std::net::Ipv6Addr;

/// The longest DNS name in text form, without its final dot.
const MAX_HOST: usize = 253;

/// A well-formed authority in the one spelling Pitu compares and forwards.
///
/// The host is in lower case and has no final dot. That says nothing about
/// whether a site uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority<'a> {
    host: Cow<'a, str>,
    port: Option<u16>,
}

impl<'a> Authority<'a> {
    /// Read `host`, `host:port` or either form with a bracketed IPv6 address.
    ///
    /// Returns `None` for anything else, including user information, percent
    /// encoding, whitespace and port 0.
    pub fn parse(text: &'a str) -> Option<Self> {
        let (host, port) = match text.rsplit_once(':') {
            // The last colon belongs to the address in "[::1]".
            Some((_, rest)) if rest.ends_with(']') => (text, None),
            Some((host, port)) => (host, Some(parse_port(port)?)),
            None => (text, None),
        };
        let host = host.strip_suffix('.').unwrap_or(host);
        if !is_ipv6_literal(host) && !is_name(host) {
            return None;
        }
        // Most names are already in lower case. Avoid allocating for those.
        let host = if host.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(host.to_ascii_lowercase())
        } else {
            Cow::Borrowed(host)
        };
        Some(Self { host, port })
    }

    /// The host in lower case, without a final dot.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port, if the client named one.
    pub fn port(&self) -> Option<u16> {
        self.port
    }
}

impl fmt::Display for Authority<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        self.port.map_or(Ok(()), |port| write!(f, ":{port}"))
    }
}

fn parse_port(text: &str) -> Option<u16> {
    // FromStr also accepts a leading plus sign.
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    text.parse().ok().filter(|port| digits && *port != 0)
}

fn is_ipv6_literal(host: &str) -> bool {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .is_some_and(|address| address.parse::<Ipv6Addr>().is_ok())
}

/// Looser than the names a site may use, so that an IPv4 address or a name
/// with an underscore counts as unknown and not as malformed.
fn is_name(host: &str) -> bool {
    host.len() <= MAX_HOST
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_spellings_become_one() {
        for (text, expected) in [
            ("example.com", "example.com"),
            ("EXAMPLE.com.", "example.com"),
            ("Example.Com.:443", "example.com:443"),
            ("example.com:00080", "example.com:80"),
            ("example.com:65535", "example.com:65535"),
            ("192.0.2.1:80", "192.0.2.1:80"),
            ("[2001:DB8::1]", "[2001:db8::1]"),
            ("[::1]:8443", "[::1]:8443"),
            ("my_app.example.com", "my_app.example.com"),
        ] {
            assert_eq!(Authority::parse(text).unwrap().to_string(), expected);
        }
    }

    #[test]
    fn only_mixed_case_names_allocate() {
        let borrowed = |text| matches!(Authority::parse(text).unwrap().host, Cow::Borrowed(_));
        assert!(borrowed("example.com.:443"));
        assert!(!borrowed("Example.com"));
    }

    #[test]
    fn refuses_anything_that_two_parsers_could_read_differently() {
        let long = format!("{}com", "a.".repeat(126));
        for text in [
            "",
            ".",
            "..",
            ".example.com",
            "example..com",
            "example.com..",
            ":80",
            "example.com:",
            "example.com:0",
            "example.com:+80",
            "example.com:-1",
            "example.com:65536",
            "example.com:80:80",
            "example.com:80 ",
            " example.com",
            "example.com\t",
            "example.com\0",
            "example.com/path",
            "example.com\\path",
            "example.com?a",
            "example.com#a",
            "user@example.com",
            "example.com@shop.example.com",
            "example.com,shop.example.com",
            "exam%70le.com",
            "http://example.com",
            "ex\u{e4}mple.com",
            "example\u{3002}com",
            "::1",
            "[::1",
            "::1]",
            "[]",
            "[::1]x",
            "[::1]:",
            "[example.com]",
            "[fe80::1%25eth0]",
            "x[::1]",
            long.as_str(),
        ] {
            assert_eq!(Authority::parse(text), None, "{text:?}");
        }
    }
}
