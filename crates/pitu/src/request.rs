//! Checks that every request must pass before Pitu acts on it.
//!
//! Two servers that read one request differently can be tricked into serving
//! the wrong site or into mistaking a body for a second request. A request
//! that allows more than one reading is refused, never repaired.

use std::error::Error;
use std::fmt;

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::request::Parts;
use http::uri::Scheme;
use http::{Method, StatusCode, Uri, Version};

use crate::authority::Authority;

/// The most headers in one request. hyper has the same limit for HTTP/1.1, and
/// none for HTTP/2.
pub const MOST_HEADERS: usize = 100;

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The request names no host, or repeats the Host header.
    HostCount,
    /// The host or port is malformed.
    InvalidHost,
    /// The request target and the Host header disagree.
    ConflictingHost,
    /// The target is neither a path nor a full URL.
    InvalidTarget,
    /// CONNECT asks for a tunnel, which Pitu never opens.
    Tunnel,
    /// The length of the body can be read in more than one way.
    AmbiguousBody,
    /// The only transfer coding Pitu understands is `chunked`.
    TransferCoding,
    /// The Connection header asks to drop a header that routing or framing needs.
    InvalidConnection,
    /// More than [`MOST_HEADERS`], or no room for those Pitu has to add.
    TooManyHeaders,
    /// The target starts with `https`, but the connection has no TLS.
    NotSecured,
    /// The certificate of the connection belongs to other names.
    OtherCertificate,
    /// No site uses this host.
    UnknownHost,
    /// A path rule of this site blocks the request.
    Blocked,
    /// A site or path rule refuses this client address.
    Forbidden,
    /// Seconds until all matching rate limits allow another request.
    Rate(u64),
    /// The site is serving its maintenance page.
    Maintenance(u32),
    /// The body is larger than the site allows.
    BodyTooLarge,
}

impl Refusal {
    /// The response status for this refusal.
    pub fn status(self) -> StatusCode {
        match self {
            Self::HostCount
            | Self::InvalidHost
            | Self::ConflictingHost
            | Self::InvalidTarget
            | Self::AmbiguousBody
            | Self::InvalidConnection => StatusCode::BAD_REQUEST,
            Self::Tunnel | Self::TransferCoding => StatusCode::NOT_IMPLEMENTED,
            Self::TooManyHeaders => StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
            Self::NotSecured | Self::OtherCertificate | Self::UnknownHost => {
                StatusCode::MISDIRECTED_REQUEST
            }
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Rate(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Blocked => StatusCode::NOT_FOUND,
            Self::Maintenance(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::BodyTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HostCount => "the request must name exactly one host",
            Self::InvalidHost => "the host is malformed",
            Self::ConflictingHost => "the request target and the Host header disagree",
            Self::InvalidTarget => "the request target is malformed",
            Self::Tunnel => "tunnels are not supported",
            Self::AmbiguousBody => "the length of the body is ambiguous",
            Self::TransferCoding => "the transfer coding is not supported",
            Self::InvalidConnection => "the Connection header names a required header",
            Self::TooManyHeaders => "the request has too many headers",
            Self::NotSecured => "the request needs a connection with TLS",
            Self::OtherCertificate => "the connection was opened for another name",
            Self::UnknownHost => "no site uses this host",
            Self::Forbidden => "the site refuses this client address",
            Self::Rate(_) => "the client has reached the request rate limit",
            Self::Blocked => "the site blocks this path",
            Self::Maintenance(_) => "the site is under maintenance",
            Self::BodyTooLarge => "the body is larger than the site allows",
        })
    }
}

impl Error for Refusal {}

/// Check a request and return the one authority it names.
///
/// This sees what the engine passes on. hyper's HTTP/1.1 parser drops
/// `Content-Length` when `Transfer-Encoding` is present, reads the body as
/// chunked and closes the connection, so that conflict never gets here.
///
/// # Errors
///
/// Returns the first reason to refuse the request.
pub fn validate(request: &Parts) -> Result<Authority<'_>, Refusal> {
    check_target(&request.method, &request.uri)?;
    check_count(&request.headers)?;
    check_body(request.version, &request.headers)?;
    let required = [
        header::HOST,
        header::CONTENT_LENGTH,
        header::TRANSFER_ENCODING,
    ];
    let mut named = request
        .headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(connection_options);
    let is_required = |name: &[u8]| {
        let same = |known: &HeaderName| name.eq_ignore_ascii_case(known.as_str().as_bytes());
        required.iter().any(same)
    };
    if named.any(is_required) {
        return Err(Refusal::InvalidConnection);
    }
    authority(request.version, &request.uri, &request.headers)
}

fn check_target(method: &Method, uri: &Uri) -> Result<(), Refusal> {
    if method == Method::CONNECT {
        return Err(Refusal::Tunnel);
    }
    let web = [Scheme::HTTP, Scheme::HTTPS];
    if uri.scheme().is_some_and(|scheme| !web.contains(scheme)) {
        return Err(Refusal::InvalidTarget);
    }
    let whole_server = method == Method::OPTIONS && uri.path() == "*";
    if uri.path().starts_with('/') || whole_server {
        Ok(())
    } else {
        Err(Refusal::InvalidTarget)
    }
}

/// HTTP/2 allows one cookie header for each cookie, and Pitu joins them. They
/// count as one here too, as they do over HTTP/1.1.
fn check_count(headers: &HeaderMap) -> Result<(), Refusal> {
    if headers.len() <= MOST_HEADERS {
        return Ok(());
    }
    let cookies = headers.get_all(header::COOKIE).iter().count();
    if headers.len() - cookies.saturating_sub(1) <= MOST_HEADERS {
        Ok(())
    } else {
        Err(Refusal::TooManyHeaders)
    }
}

/// RFC 9112, section 6.3, without the parts that let a server guess.
fn check_body(version: Version, headers: &HeaderMap) -> Result<(), Refusal> {
    let mut codings = headers.get_all(header::TRANSFER_ENCODING).iter();
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    match (codings.next(), lengths.next()) {
        (None, None) => Ok(()),
        (Some(coding), None) if version == Version::HTTP_11 => {
            let chunked = coding.as_bytes().eq_ignore_ascii_case(b"chunked");
            if chunked && codings.next().is_none() {
                Ok(())
            } else {
                Err(Refusal::TransferCoding)
            }
        }
        (None, Some(length)) if lengths.next().is_none() && parse_length(length).is_some() => {
            Ok(())
        }
        _ => Err(Refusal::AmbiguousBody),
    }
}

pub(crate) fn parse_length(value: &HeaderValue) -> Option<u64> {
    // FromStr also accepts a leading plus sign.
    let text = value.to_str().ok()?;
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The length that a validated request announces. A chunked body has none.
pub(crate) fn announced_length(headers: &HeaderMap) -> Option<u64> {
    let length = headers.get(header::CONTENT_LENGTH)?;
    length.to_str().ok()?.parse().ok()
}

fn authority<'a>(
    version: Version,
    uri: &'a Uri,
    headers: &'a HeaderMap,
) -> Result<Authority<'a>, Refusal> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts.next();
    // HTTP/1.1 requires Host even when the target is a full URL.
    if hosts.next().is_some() || (host.is_none() && version == Version::HTTP_11) {
        return Err(Refusal::HostCount);
    }
    let host = host
        .map(|value| {
            let text = value.to_str().map_err(|_| Refusal::InvalidHost)?;
            Authority::parse(text).ok_or(Refusal::InvalidHost)
        })
        .transpose()?;
    let target = uri
        .authority()
        .map(|target| Authority::parse(target.as_str()).ok_or(Refusal::InvalidHost))
        .transpose()?;
    match (target, host) {
        (Some(target), Some(host)) if target != host => Err(Refusal::ConflictingHost),
        (Some(authority), _) | (None, Some(authority)) => Ok(authority),
        (None, None) => Err(Refusal::HostCount),
    }
}

/// Names of headers that a Connection header limits to this connection, in any
/// case. Some may be no valid name.
pub(crate) fn connection_options(value: &HeaderValue) -> impl Iterator<Item = &[u8]> {
    value
        .as_bytes()
        .split(|&b| b == b',')
        .map(<[u8]>::trim_ascii)
}

#[cfg(test)]
mod tests {
    use http::Request;

    use super::*;

    fn request(version: Version, target: &str, headers: &[(&str, &str)]) -> Parts {
        let mut request = Request::builder().version(version).uri(target);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn accepts_one_consistent_authority() {
        let full = "http://example.com/path";
        for (version, target, host, expected) in [
            (Version::HTTP_11, "/", Some("Example.com."), "example.com"),
            (Version::HTTP_11, full, Some("EXAMPLE.com"), "example.com"),
            (
                Version::HTTP_10,
                "/",
                Some("example.com:80"),
                "example.com:80",
            ),
            (Version::HTTP_10, full, None, "example.com"),
            (Version::HTTP_2, full, None, "example.com"),
            (Version::HTTP_2, full, Some("example.com"), "example.com"),
            (Version::HTTP_2, "/", Some("example.com"), "example.com"),
        ] {
            let headers: Vec<_> = host.map(|host| ("host", host)).into_iter().collect();
            let request = request(version, target, &headers);
            let authority = validate(&request).unwrap();
            assert_eq!(authority.to_string(), expected, "{request:?}");
        }
    }

    #[test]
    fn refuses_a_missing_repeated_or_conflicting_host() {
        let full = "http://example.com/";
        let host = ("host", "example.com");
        for (version, target, headers, expected) in [
            (Version::HTTP_11, "/", vec![], Refusal::HostCount),
            (Version::HTTP_11, full, vec![], Refusal::HostCount),
            (Version::HTTP_10, "/", vec![], Refusal::HostCount),
            (Version::HTTP_2, "/", vec![], Refusal::HostCount),
            (Version::HTTP_11, "/", vec![host, host], Refusal::HostCount),
            (Version::HTTP_2, full, vec![host, host], Refusal::HostCount),
        ] {
            let request = request(version, target, &headers);
            assert_eq!(validate(&request), Err(expected), "{request:?}");
        }
        // The last one would be the same after RFC 3986, section 6.2.3.
        for other in ["shop.example.com", "example.com:8443", "example.com:80"] {
            for version in [Version::HTTP_11, Version::HTTP_2] {
                let request = request(version, full, &[("host", other)]);
                assert_eq!(validate(&request), Err(Refusal::ConflictingHost));
            }
        }
        for (target, host) in [
            ("/", ""),
            ("/", "example.com, shop.example.com"),
            ("/", "example.com/shop"),
            ("http://user@example.com/", "example.com"),
            ("http://example.com:/", "example.com"),
        ] {
            let request = request(Version::HTTP_11, target, &[("host", host)]);
            assert_eq!(validate(&request), Err(Refusal::InvalidHost), "{target}");
        }
    }

    #[test]
    fn refuses_a_body_with_more_than_one_length() {
        let te = "transfer-encoding";
        let cl = "content-length";
        let ambiguous = Err(Refusal::AmbiguousBody);
        let coding = Err(Refusal::TransferCoding);
        for (version, headers, expected) in [
            (Version::HTTP_11, vec![], Ok(())),
            (Version::HTTP_11, vec![(cl, "0")], Ok(())),
            (Version::HTTP_11, vec![(te, "Chunked")], Ok(())),
            (Version::HTTP_2, vec![(cl, "5")], Ok(())),
            (
                Version::HTTP_11,
                vec![(cl, "5"), (te, "chunked")],
                ambiguous,
            ),
            (
                Version::HTTP_11,
                vec![(te, "chunked"), (cl, "5")],
                ambiguous,
            ),
            (
                Version::HTTP_11,
                vec![(te, "identity"), (cl, "5")],
                ambiguous,
            ),
            (Version::HTTP_11, vec![(cl, "5"), (cl, "6")], ambiguous),
            (Version::HTTP_11, vec![(cl, "5"), (cl, "5")], ambiguous),
            (Version::HTTP_11, vec![(cl, "5, 5")], ambiguous),
            (Version::HTTP_11, vec![(cl, "")], ambiguous),
            (Version::HTTP_11, vec![(cl, "+5")], ambiguous),
            (Version::HTTP_11, vec![(cl, "-5")], ambiguous),
            (Version::HTTP_11, vec![(cl, "0x5")], ambiguous),
            (Version::HTTP_11, vec![(cl, "5 ")], ambiguous),
            (
                Version::HTTP_11,
                vec![(cl, "18446744073709551616")],
                ambiguous,
            ),
            (Version::HTTP_10, vec![(te, "chunked")], ambiguous),
            (Version::HTTP_2, vec![(te, "chunked")], ambiguous),
            (Version::HTTP_11, vec![(te, "")], coding),
            (Version::HTTP_11, vec![(te, "identity")], coding),
            (Version::HTTP_11, vec![(te, "xchunked")], coding),
            (Version::HTTP_11, vec![(te, "chunked\t")], coding),
            (Version::HTTP_11, vec![(te, "gzip, chunked")], coding),
            (Version::HTTP_11, vec![(te, "chunked, gzip")], coding),
            (Version::HTTP_11, vec![(te, "chunked, chunked")], coding),
            (
                Version::HTTP_11,
                vec![(te, "gzip"), (te, "chunked")],
                coding,
            ),
        ] {
            let mut headers = headers;
            headers.push(("host", "example.com"));
            let request = request(version, "/", &headers);
            assert_eq!(validate(&request).map(drop), expected, "{request:?}");
        }
    }

    #[test]
    fn required_headers_cannot_be_limited_to_the_connection() {
        for (value, allowed) in [
            ("close", true),
            ("keep-alive, TE, x-custom", true),
            ("Host", false),
            ("close ,\tContent-Length", false),
            ("transfer-encoding,", false),
        ] {
            let headers = [("host", "example.com"), ("connection", value)];
            let request = request(Version::HTTP_11, "/", &headers);
            assert_eq!(validate(&request).is_ok(), allowed, "{request:?}");
        }
    }

    #[test]
    fn refuses_targets_that_are_not_a_path() {
        let host = [("host", "example.com")];
        for (method, target, expected) in [
            (Method::OPTIONS, "*", Ok(())),
            (Method::GET, "*", Err(Refusal::InvalidTarget)),
            (Method::GET, "example.com", Err(Refusal::InvalidTarget)),
            (Method::GET, "HTTPS://example.com/", Ok(())),
            (
                Method::GET,
                "ftp://example.com/",
                Err(Refusal::InvalidTarget),
            ),
            (Method::CONNECT, "example.com:443", Err(Refusal::Tunnel)),
            (Method::CONNECT, "/", Err(Refusal::Tunnel)),
        ] {
            let mut request = request(Version::HTTP_11, target, &host);
            request.method = method;
            assert_eq!(validate(&request).map(drop), expected, "{request:?}");
        }
    }

    #[test]
    fn cookies_that_http2_split_count_as_one_header() {
        for (cookies, others, expected) in [
            (0, 99, Ok(())),
            (0, 100, Err(Refusal::TooManyHeaders)),
            (1, 98, Ok(())),
            (1, 99, Err(Refusal::TooManyHeaders)),
            (500, 98, Ok(())),
            (500, 99, Err(Refusal::TooManyHeaders)),
        ] {
            let mut headers = vec![("host", "example.com")];
            headers.extend((0..cookies).map(|_| ("cookie", "a=1")));
            headers.extend((0..others).map(|_| ("x-a", "1")));
            let request = request(Version::HTTP_2, "/", &headers);
            let count = validate(&request).map(drop);
            assert_eq!(count, expected, "{cookies} and {others}");
        }
    }

    #[test]
    fn every_refusal_is_an_error_status() {
        for refusal in [
            Refusal::HostCount,
            Refusal::TransferCoding,
            Refusal::TooManyHeaders,
            Refusal::NotSecured,
            Refusal::OtherCertificate,
            Refusal::UnknownHost,
            Refusal::Blocked,
            Refusal::BodyTooLarge,
        ] {
            let status = refusal.status();
            assert!(status.is_client_error() || status.is_server_error());
        }
    }
}
