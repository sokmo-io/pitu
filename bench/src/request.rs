//! Request rules that must not depend on the engine.

use std::net::IpAddr;

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{StatusCode, Uri};

const FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const FORWARDED_PORT: HeaderName = HeaderName::from_static("x-forwarded-port");
const FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// Read the one authority a request names.
///
/// # Errors
///
/// Returns 400 if the authority is missing, repeated or contradictory.
pub fn authority<'a>(uri: &'a Uri, headers: &'a HeaderMap) -> Result<&'a str, StatusCode> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts
        .next()
        .map(|value| value.to_str().map_err(|_| StatusCode::BAD_REQUEST))
        .transpose()?;
    if hosts.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    match (uri.authority().map(http::uri::Authority::as_str), host) {
        (Some(target), Some(host)) if !target.eq_ignore_ascii_case(host) => {
            Err(StatusCode::BAD_REQUEST)
        }
        (Some(authority), _) | (None, Some(authority)) => Ok(authority),
        (None, None) => Err(StatusCode::BAD_REQUEST),
    }
}

/// Header changes to apply to a request before it goes to the application.
#[derive(Debug)]
pub struct Rewrite {
    /// Names to remove, whatever their value.
    pub remove: Vec<HeaderName>,
    /// Values that replace anything the client sent.
    pub set: Vec<(HeaderName, HeaderValue)>,
}

impl Rewrite {
    /// Replace the client's forwarding headers with facts from the connection.
    ///
    /// # Errors
    ///
    /// Returns 400 if the authority cannot be sent as a header value.
    pub fn new(
        headers: &HeaderMap,
        authority: &str,
        client: IpAddr,
        port: u16,
    ) -> Result<Self, StatusCode> {
        let value = |text: &str| HeaderValue::from_str(text).map_err(|_| StatusCode::BAD_REQUEST);
        let mut set = vec![
            (FORWARDED_FOR, value(&client.to_canonical().to_string())?),
            (FORWARDED_HOST, value(authority)?),
            (FORWARDED_PORT, HeaderValue::from(port)),
            (FORWARDED_PROTO, HeaderValue::from_static("https")),
        ];
        set.extend(joined_cookies(headers).map(|cookies| (header::COOKIE, cookies)));
        Ok(Self {
            remove: headers
                .keys()
                .filter(|name| is_forwarding_header(name))
                .cloned()
                .collect(),
            set,
        })
    }
}

/// Whether a client could use this header to forge its address or scheme.
///
/// Applications that read headers as CGI variables cannot tell `_` from `-`.
fn is_forwarding_header(name: &HeaderName) -> bool {
    let name = name.as_str().replace('_', "-");
    name.starts_with("x-forwarded-")
        || matches!(
            name.as_str(),
            "forwarded" | "x-real-ip" | "cf-connecting-ip" | "true-client-ip"
        )
}

/// Join the separate cookie fields HTTP/2 allows into the one HTTP/1.1 requires.
///
/// Returns `None` when there is nothing to join. See RFC 9113, section 8.2.3.
fn joined_cookies(headers: &HeaderMap) -> Option<HeaderValue> {
    let cookies: Vec<_> = headers
        .get_all(header::COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if cookies.len() < 2 {
        return None;
    }
    HeaderValue::from_bytes(&cookies.join(&b"; "[..])).ok()
}

/// Remove the headers that describe one connection and not the message.
pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let nominated: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(entries: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in entries {
            headers.append(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn accepts_one_consistent_authority() {
        let origin = Uri::from_static("/path");
        let absolute = Uri::from_static("https://example.com/path");
        let host = headers(&[("host", "Example.com")]);
        assert_eq!(authority(&origin, &host), Ok("Example.com"));
        assert_eq!(authority(&absolute, &host), Ok("example.com"));
        assert_eq!(authority(&absolute, &HeaderMap::new()), Ok("example.com"));
    }

    #[test]
    fn rejects_missing_repeated_and_conflicting_authorities() {
        let origin = Uri::from_static("/");
        let absolute = Uri::from_static("https://example.com/");
        let other = headers(&[("host", "shop.example.com")]);
        let repeated = headers(&[("host", "example.com"), ("host", "example.com")]);
        for (uri, headers) in [
            (&origin, &HeaderMap::new()),
            (&origin, &repeated),
            (&absolute, &other),
        ] {
            assert_eq!(authority(uri, headers), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[test]
    fn strips_nominated_headers_with_the_standard_ones() {
        let mut headers = headers(&[
            ("connection", "keep-alive, X-Internal"),
            ("x-internal", "1"),
            ("te", "gzip"),
            ("accept", "text/html"),
        ]);
        strip_hop_by_hop(&mut headers);
        assert_eq!(headers.keys().collect::<Vec<_>>(), ["accept"]);
    }

    #[test]
    fn replaces_every_spelling_of_a_forwarding_header() {
        let headers = headers(&[
            ("x-forwarded-for", "203.0.113.9"),
            ("x_forwarded_proto", "http"),
            ("forwarded", "for=203.0.113.9"),
            ("cf-connecting-ip", "203.0.113.9"),
            ("accept", "text/html"),
        ]);
        let client = "::ffff:192.0.2.1".parse().unwrap();
        let rewrite = Rewrite::new(&headers, "example.com", client, 443).unwrap();
        assert_eq!(rewrite.remove.len(), 4);
        assert!(!rewrite.remove.contains(&header::ACCEPT));
        assert_eq!(rewrite.set[0].1, "192.0.2.1");
    }

    #[test]
    fn joins_cookies_only_when_the_client_split_them() {
        let split = headers(&[("cookie", "a=1"), ("cookie", "b=2")]);
        assert_eq!(joined_cookies(&split).unwrap(), "a=1; b=2");
        assert!(joined_cookies(&headers(&[("cookie", "a=1")])).is_none());
    }
}
