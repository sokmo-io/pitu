//! Which representation a cache may keep, before the server looks for a compressor.
//! See RFC 0012.

use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH, IF_RANGE, RANGE, VARY,
};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Method, Response, StatusCode, Version};

use crate::files::answer::{Head, tags};
use crate::request::parse_length;

const MINIMUM: u64 = 512;
const TYPES: &[&str] = &[
    "text/html",
    "text/plain",
    "text/css",
    "text/xml",
    "application/xml",
    "text/javascript",
    "application/javascript",
    "application/json",
    "application/ld+json",
    "application/manifest+json",
    "application/rss+xml",
    "application/atom+xml",
    "application/wasm",
    "image/svg+xml",
    "font/ttf",
    "font/otf",
];

/// A compression format that Pitu can send.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    /// A gzip member.
    Gzip,
    /// A Zstandard frame.
    Zstd,
}

impl Encoding {
    /// All supported formats.
    pub const ALL: [Self; 2] = [Self::Gzip, Self::Zstd];

    /// The HTTP content coding.
    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        }
    }
}

/// Whether the combined Accept-Encoding fields permit gzip, even if zstd wins.
pub fn accepts_gzip<'a>(lines: impl IntoIterator<Item = &'a [u8]>) -> bool {
    weights(lines).is_some_and(|w| w.gzip > 0)
}

/// The most wanted supported encoding, with zstd first on a tie.
pub fn preferred<'a>(lines: impl IntoIterator<Item = &'a [u8]>) -> Option<Encoding> {
    weights(lines)?.preferred()
}

/// Brotli can only come from the build. It must never reach a compressor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Sibling {
    Brotli,
    Encoded(Encoding),
}

impl Sibling {
    pub(crate) fn suffix(self) -> &'static [u8] {
        match self {
            Self::Brotli => b".br",
            Self::Encoded(Encoding::Zstd) => b".zst",
            Self::Encoded(Encoding::Gzip) => b".gz",
        }
    }

    pub(crate) fn flag(self) -> u8 {
        match self {
            Self::Brotli => 1,
            Self::Encoded(Encoding::Zstd) => 2,
            Self::Encoded(Encoding::Gzip) => 4,
        }
    }

    pub(crate) fn apply(self, fields: &mut HeaderMap, length: u64) {
        let name = match self {
            Self::Brotli => "br",
            Self::Encoded(encoding) => encoding.name(),
        };
        set_encoding(fields, name, Some(length.into()));
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Weights {
    gzip: u16,
    zstd: u16,
    br: u16,
}

impl Weights {
    pub(crate) fn preferred(self) -> Option<Encoding> {
        if self.gzip > self.zstd {
            Some(Encoding::Gzip)
        } else {
            (self.zstd > 0).then_some(Encoding::Zstd)
        }
    }

    pub(crate) fn siblings(self) -> [Option<Sibling>; 3] {
        use Sibling::{Brotli, Encoded};
        // A lower weight cannot beat a format that Pitu can make.
        let best = self.zstd.max(self.gzip);
        let mut order = [
            (self.zstd, Encoded(Encoding::Zstd)),
            (self.br, Brotli),
            (self.gzip, Encoded(Encoding::Gzip)),
        ];
        if self.br > best {
            order.swap(0, 1);
        }
        order.map(|(weight, coding)| (weight > 0 && weight >= best).then_some(coding))
    }
}

fn weights<'a>(lines: impl IntoIterator<Item = &'a [u8]>) -> Option<Weights> {
    // One comma between consecutive fields.
    let mut left = 1024 + 1;
    let mut gzip = None;
    let mut zstd = None;
    let mut br = None;
    let mut star = None;
    for line in lines {
        if line.len() >= left || line.iter().any(|&b| b < b' ' && b != b'\t') {
            return None;
        }
        left -= line.len() + 1;
        for item in line.split(|&b| b == b',').map(<[u8]>::trim_ascii) {
            if item.is_empty() {
                continue;
            }
            let mut parts = item.splitn(2, |&b| b == b';');
            let name = parts.next().unwrap_or_default().trim_ascii_end();
            if name.is_empty()
                || !name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b))
            {
                return None;
            }
            let weight = match parts.next() {
                None => 1000,
                Some(weight) => quality(weight.trim_ascii_start())?,
            };
            let slot = if name.eq_ignore_ascii_case(b"gzip") || name.eq_ignore_ascii_case(b"x-gzip")
            {
                &mut gzip
            } else if name.eq_ignore_ascii_case(b"zstd") {
                &mut zstd
            } else if name.eq_ignore_ascii_case(b"br") {
                &mut br
            } else if name == b"*" {
                &mut star
            } else {
                continue;
            };
            // Take the most restrictive weight, so a refusal wins in either order.
            *slot = Some(weight.min(slot.unwrap_or(1000)));
        }
    }
    Some(Weights {
        gzip: gzip.or(star).unwrap_or(0),
        zstd: zstd.or(star).unwrap_or(0),
        br: br.or(star).unwrap_or(0),
    })
}

fn quality(weight: &[u8]) -> Option<u16> {
    let [b'q' | b'Q', b'=', digit @ (b'0' | b'1'), tail @ ..] = weight else {
        return None;
    };
    let fraction = match tail {
        [] => tail,
        [b'.', decimals @ ..] if decimals.len() <= 3 && decimals.iter().all(u8::is_ascii_digit) => {
            decimals
        }
        _ => return None,
    };
    let mut value = u16::from(*digit - b'0') * 1000;
    for (&d, place) in fraction.iter().zip([100, 10, 1]) {
        value += u16::from(d - b'0') * place;
    }
    (value <= 1000).then_some(value)
}

/// An application may omit type and length on a 304. Keep only the request
/// fields that could identify a weak copy it is refreshing.
#[derive(Debug)]
pub(crate) struct Offer {
    weights: Weights,
    head: bool,
    validators: Validators,
}

#[derive(Debug)]
enum Validators {
    File,
    Application(Option<HeaderValue>),
}

impl Offer {
    fn new(parts: &Parts) -> Option<Self> {
        if !matches!(parts.version, Version::HTTP_11 | Version::HTTP_2) {
            return None;
        }
        let headers = &parts.headers;
        let lines = headers.get_all(ACCEPT_ENCODING).iter();
        let weights = if [RANGE, IF_RANGE, IF_MATCH]
            .iter()
            .any(|name| headers.contains_key(name))
        {
            None
        } else {
            weights(lines.map(HeaderValue::as_bytes))
        };
        Some(Self {
            weights: weights.unwrap_or_default(),
            head: parts.method == Method::HEAD,
            validators: Validators::Application(None),
        })
    }

    pub(crate) fn file(parts: &Parts, in_storage: bool) -> Option<Self> {
        let mut offer = Self::new(parts)?;
        if in_storage {
            offer.weights.br = 0;
        }
        offer.validators = Validators::File;
        Some(offer)
    }

    pub(crate) fn application(parts: &Parts, enabled: bool) -> Option<Self> {
        if !enabled {
            return None;
        }
        let mut offer = Self::new(parts)?;
        offer.weights.br = 0;
        offer.validators = Validators::Application(weak_tags(&parts.headers));
        Some(offer)
    }

    /// Apply the cache rules even when this request will get the original bytes.
    pub(crate) fn prepare<B>(
        &self,
        response: &mut Response<B>,
        exact: Option<u64>,
    ) -> Option<Encoding> {
        self.prepare_fields(response.status(), response.headers_mut(), exact)
            .and_then(Weights::preferred)
    }

    pub(crate) fn prepare_file(&self, head: &mut Head) -> Option<Weights> {
        // A range counts original bytes, but inherits Vary from the whole file.
        if head.status == StatusCode::PARTIAL_CONTENT {
            if head.varies {
                vary(&mut head.headers);
            }
            return None;
        }
        if head.status == StatusCode::NOT_MODIFIED && !head.varies {
            return None;
        }
        let length = head.bytes.end - head.bytes.start;
        self.prepare_fields(head.status, &mut head.headers, Some(length))
    }

    fn prepare_fields(
        &self,
        status: StatusCode,
        fields: &mut HeaderMap,
        exact: Option<u64>,
    ) -> Option<Weights> {
        let accepted = self.weights.preferred().is_some() || self.weights.br > 0;
        let cached = status == StatusCode::NOT_MODIFIED;
        let weak = if cached {
            match &self.validators {
                Validators::File => accepted,
                Validators::Application(lines) => lines.as_ref().is_some_and(|lines| {
                    tags(lines.as_bytes()).any(|(weak, tag)| {
                        weak && fields.get(ETAG).is_some_and(|v| v.as_bytes() == tag)
                    })
                }),
            }
        } else {
            let length = if self.head { None } else { exact };
            if !eligible(status, fields, length) {
                return None;
            }
            accepted
        };
        vary(fields);
        if weak {
            weaken(fields);
        }
        // Even a wildcard or a date can revalidate a compressed GET whose
        // length the application cannot know.
        let omit_length = if cached {
            (accepted || weak)
                && fields.contains_key(CONTENT_LENGTH)
                && eligible(status, fields, None)
        } else {
            self.head && weak
        };
        if omit_length {
            fields.remove(CONTENT_LENGTH);
        }
        (weak && !self.head && !cached).then_some(self.weights)
    }
}

pub(crate) fn file_varies(kind: &str, length: u64) -> bool {
    length >= MINIMUM && listed(kind.as_bytes())
}

fn listed(kind: &[u8]) -> bool {
    if kind.contains(&b',') {
        return false;
    }
    let media = crate::response::media(kind);
    if media.eq_ignore_ascii_case(b"text/event-stream") {
        return false;
    }
    TYPES
        .iter()
        .any(|t| media.eq_ignore_ascii_case(t.as_bytes()))
}

fn eligible(status: StatusCode, fields: &HeaderMap, exact: Option<u64>) -> bool {
    if exact.is_some_and(|size| size < MINIMUM) || matches!(status.as_u16(), 100..=199 | 204..=206)
    {
        return false;
    }
    let mut types = fields.get_all(CONTENT_TYPE).iter();
    // A 304 can omit the type of the 200. Only a supplied type can rule it out.
    let listed_type = match types.next() {
        Some(value) => listed(value.as_bytes()) && types.next().is_none(),
        None => status == StatusCode::NOT_MODIFIED,
    };
    if !listed_type {
        return false;
    }
    let mut lengths = fields.get_all(CONTENT_LENGTH).iter();
    if let Some(value) = lengths.next() {
        let Some(length) = parse_length(value) else {
            return false;
        };
        if length < MINIMUM || lengths.next().is_some() || exact.is_some_and(|n| n != length) {
            return false;
        }
    }
    !fields.contains_key(CONTENT_ENCODING)
        && !fields.contains_key(CONTENT_RANGE)
        && ![
            "content-digest",
            "repr-digest",
            "content-md5",
            "signature-input",
        ]
        .iter()
        .any(|&name| fields.contains_key(name))
        && !fields
            .get_all("x-accel-buffering")
            .iter()
            .any(|v| v.as_bytes().trim_ascii().eq_ignore_ascii_case(b"no"))
        && fields.get_all(CACHE_CONTROL).iter().all(may_transform)
}

// A quoted parameter can itself contain commas and escaped quotes.
fn may_transform(value: &HeaderValue) -> bool {
    let mut quoted = false;
    let mut escaped = false;
    let directives = value.as_bytes().split(|&byte| {
        if escaped {
            escaped = false;
        } else if quoted && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        }
        !quoted && byte == b','
    });
    for directive in directives {
        let name = directive.split(|&b| b == b'=').next().unwrap_or_default();
        if name.trim_ascii().eq_ignore_ascii_case(b"no-transform") {
            return false;
        }
    }
    !quoted
}

fn vary(fields: &mut HeaderMap) {
    let named = fields.get_all(VARY).iter().any(|v| {
        v.as_bytes()
            .split(|&b| b == b',')
            .map(<[u8]>::trim_ascii)
            .any(|name| name == b"*" || name.eq_ignore_ascii_case(b"accept-encoding"))
    });
    if !named {
        fields.append(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

fn weaken(fields: &mut HeaderMap) {
    let mut values = fields.get_all(ETAG).iter();
    let Some(value) = values.next() else { return };
    let raw = value.as_bytes();
    let strong = raw.strip_prefix(b"W/").unwrap_or(raw);
    let inside = strong
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""));
    if values.next().is_some()
        || inside.is_none_or(|s| s.iter().any(|&b| b <= 32 || b == b'"' || b == 127))
    {
        // A list cannot be a validator for the new bytes.
        fields.remove(ETAG);
    } else if strong == raw {
        let mut weak = Vec::with_capacity(raw.len() + 2);
        weak.extend_from_slice(b"W/");
        weak.extend_from_slice(raw);
        if let Ok(tag) = HeaderValue::try_from(weak) {
            fields.insert(ETAG, tag);
        }
    }
}

pub(crate) fn encoded(fields: &mut HeaderMap, encoding: Encoding, size: Option<usize>) {
    set_encoding(fields, encoding.name(), size.map(HeaderValue::from));
}

fn set_encoding(fields: &mut HeaderMap, name: &'static str, size: Option<HeaderValue>) {
    fields.remove(ACCEPT_RANGES);
    fields.insert(CONTENT_ENCODING, HeaderValue::from_static(name));
    if let Some(size) = size {
        fields.insert(CONTENT_LENGTH, size);
    } else {
        fields.remove(CONTENT_LENGTH);
    }
}

fn weak_tags(headers: &HeaderMap) -> Option<HeaderValue> {
    let mut lines = headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter(|line| tags(line.as_bytes()).any(|(weak, _)| weak));
    // A clone would keep the whole head of the request until the answer ends.
    let mut joined = lines.next()?.as_bytes().to_vec();
    for line in lines {
        joined.push(b',');
        joined.extend_from_slice(line.as_bytes());
    }
    HeaderValue::try_from(joined).ok()
}

#[cfg(test)]
mod tests;
