//! The headers of one site's answer, after the application has had its say.

use http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};

use crate::config::{Response as Settings, paths};
use crate::files::kind;

pub(crate) const FOREVER: &str = "public, max-age=31536000, immutable";

/// Prepare once when the router indexes the site.
pub(crate) fn hsts(seconds: u32) -> HeaderValue {
    match seconds {
        Settings::YEAR => HeaderValue::from_static("max-age=31536000"),
        0 => HeaderValue::from_static("max-age=0"),
        _ => HeaderValue::try_from(format!("max-age={seconds}")).expect("decimal digits"),
    }
}

/// A file served by Pitu can revalidate a known representation.
#[derive(Clone, Copy)]
pub enum Source {
    /// The public folder, including files sent in one piece.
    File,
    /// An application or PHP-FPM.
    Application,
}

/// Keep only the decisions needed after the request has gone to the application.
#[derive(Clone, Copy)]
pub struct Headers<'a> {
    /// The site's policy on HTTPS, absent on HTTP.
    pub hsts: Option<&'a HeaderValue>,
    /// Whether the request qualifies for a long cache lifetime.
    pub immutable: bool,
    /// Who supplied the answer.
    pub source: Source,
}

impl Headers<'_> {
    /// Fill in missing headers on the final answer.
    pub fn apply<B>(self, response: &mut Response<B>) {
        let status = response.status();
        let headers = response.headers_mut();
        headers.remove(header::SERVER);
        if self.hsts.is_none() {
            // RFC 6797 section 7.2 applies even if the application sent the header.
            headers.remove(header::STRICT_TRANSPORT_SECURITY);
        }
        if status.is_informational() {
            return;
        }
        // Grow a small map only once for the five possible additions.
        headers.reserve(5);
        if let Some(value) = self.hsts {
            headers
                .entry(header::STRICT_TRANSPORT_SECURITY)
                .or_insert_with(|| value.clone());
        }
        for (name, value) in [
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::X_FRAME_OPTIONS,
                HeaderValue::from_static("SAMEORIGIN"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("strict-origin-when-cross-origin"),
            ),
        ] {
            headers.entry(name).or_insert(value);
        }
        if self.immutable && cache(self.source, status, headers) {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(FOREVER));
        }
    }
}

fn cache(source: Source, status: StatusCode, headers: &HeaderMap) -> bool {
    if headers.contains_key(header::CACHE_CONTROL) {
        return false;
    }
    let content = matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT);
    match source {
        Source::File => content || status == StatusCode::NOT_MODIFIED,
        // Only Pitu knows which file its own 304 refreshes.
        Source::Application => {
            content
                && !headers.contains_key(header::SET_COOKIE)
                && !headers.contains_key(header::EXPIRES)
                && !headers.contains_key(header::PRAGMA)
                && known_type(headers)
        }
    }
}

/// An answer that does not say what it is may be a page without its label.
/// Browsers also read a list in one header, so each part counts.
fn known_type(headers: &HeaderMap) -> bool {
    let mut types = headers
        .get_all(header::CONTENT_TYPE)
        .iter()
        .flat_map(|value| value.as_bytes().split(|&byte| byte == b','))
        .map(media)
        .peekable();
    types.peek().is_some()
        && types.all(|media| {
            !media.is_empty()
                && !media.eq_ignore_ascii_case(b"text/html")
                && !media.eq_ignore_ascii_case(b"application/xhtml+xml")
        })
}

/// The type without its parameters.
pub(crate) fn media(value: &[u8]) -> &[u8] {
    let end = value.iter().position(|&byte| byte == b';');
    value[..end.unwrap_or(value.len())].trim_ascii()
}

/// Routing may already have decoded the path. A path with no normal form never
/// earns a public cache policy, even on a site without path rules.
pub fn immutable(settings: &Settings, method: &Method, path: &str, normal: Option<&[u8]>) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD)
        || settings.immutable.is_empty()
        || !path.contains(['.', '%'])
    {
        return false;
    }
    let matches = |path: &[u8]| kind::is_hashed(path, &settings.immutable);
    normal.map_or_else(
        || paths::normal(path.as_bytes()).is_some_and(|path| matches(&path)),
        matches,
    )
}
