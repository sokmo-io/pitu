//! Makes a request of the fields that HTTP/2 and HTTP/3 send. See RFC 9113, section 8,
//! and RFC 9114, section 4.
//!
//! A list of fields with more than one reading is refused, as in
//! [`request`](crate::request) for HTTP/1.1. What every version has in common, such as
//! the host, is not checked here.

use std::ops::Range;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::uri::{self, Authority, Scheme};
use http::{Method, Request, Uri, Version};

use crate::Refusal;
use crate::request::{MOST_METHOD, path, stated_length};

/// The most headers in one request. The parts of a cookie are one header here.
pub const MOST_HEADERS: usize = 100;

/// What one entry of a [`HeaderMap`] takes: the name, the value, a hash and two links.
const ENTRY: usize = size_of::<HeaderName>() + size_of::<HeaderValue>() + 4 * size_of::<usize>();

/// Gathers the fields of one request. It can be used again after
/// [`finish`](Self::finish), so one for each thread is enough.
#[derive(Debug, Default)]
pub struct Gather {
    /// Every value behind the one before.
    text: Vec<u8>,
    fields: Vec<Field>,
    first_cookie: Option<Range<usize>>,
    /// Only further parts need joining. See RFC 9113, section 8.2.3.
    more_cookie: Vec<u8>,
    is_cookie_secret: bool,
    method: Option<Method>,
    /// Whether the method is HEAD. It is known for one that is refused, too.
    is_head: Option<bool>,
    scheme: Option<Range<usize>>,
    authority: Option<Range<usize>>,
    path: Option<Range<usize>>,
    /// The first rule that is broken.
    refusal: Option<Refusal>,
}

#[derive(Debug)]
struct Field {
    name: HeaderName,
    value: Range<usize>,
    is_secret: bool,
}

/// The head of a request.
#[derive(Debug)]
pub struct Head {
    /// Method, target, version and headers. A target with an authority also has its
    /// scheme.
    pub request: Request<()>,
    /// The length of the body, if the request states it.
    pub length: Option<u64>,
    /// The visitor may wait for 100 before it sends the body.
    pub expects_continue: bool,
    /// About how many bytes it takes on the heap.
    pub memory: usize,
}

impl Gather {
    /// Take the next field. A secret stays one for whoever gets the request.
    pub fn add(&mut self, name: &[u8], value: &[u8], is_secret: bool) {
        if self.refusal.is_none() {
            self.refusal = self.read(name, value, is_secret).err();
        }
    }

    fn read(&mut self, name: &[u8], value: &[u8], is_secret: bool) -> Result<(), Refusal> {
        if let Some(name) = name.strip_prefix(b":") {
            return self.read_pseudo(name, value);
        }
        let name = check(name, value)?;
        if name == header::COOKIE {
            if self.first_cookie.is_some() {
                self.more_cookie.extend_from_slice(b"; ");
                self.more_cookie.extend_from_slice(value);
            } else {
                self.first_cookie = Some(self.keep(value));
            }
            self.is_cookie_secret |= is_secret;
            return Ok(());
        }
        let value = self.keep(value);
        self.fields.push(Field {
            name,
            value,
            is_secret,
        });
        Ok(())
    }

    /// RFC 9113, section 8.3. `:protocol` belongs here when there are tunnels.
    fn read_pseudo(&mut self, name: &[u8], value: &[u8]) -> Result<(), Refusal> {
        if !self.fields.is_empty() || self.first_cookie.is_some() {
            return Err(Refusal::Pseudo);
        }
        if name == b"method" {
            self.is_head = Some(value == b"HEAD");
            if value.len() > MOST_METHOD {
                return Err(Refusal::Method);
            }
            let method = Method::from_bytes(value).map_err(|_| Refusal::Pseudo)?;
            return match self.method.replace(method) {
                None => Ok(()),
                Some(_) => Err(Refusal::Pseudo),
            };
        }
        let value = self.keep(value);
        let place = match name {
            b"scheme" => &mut self.scheme,
            b"authority" => &mut self.authority,
            b"path" => &mut self.path,
            _ => return Err(Refusal::Pseudo),
        };
        match place.replace(value) {
            None => Ok(()),
            Some(_) => Err(Refusal::Pseudo),
        }
    }

    fn keep(&mut self, value: &[u8]) -> Range<usize> {
        let start = self.text.len();
        self.text.extend_from_slice(value);
        start..self.text.len()
    }

    /// Make the request, and forget its fields.
    ///
    /// # Errors
    ///
    /// Returns a rule that the fields break.
    pub fn finish(&mut self, version: Version) -> Result<Head, Refusal> {
        let head = self.head(version);
        self.clear();
        head
    }

    /// Forget everything that was added.
    pub fn clear(&mut self) {
        self.text.clear();
        self.fields.clear();
        self.more_cookie.clear();
        *self = Self {
            text: std::mem::take(&mut self.text),
            fields: std::mem::take(&mut self.fields),
            more_cookie: std::mem::take(&mut self.more_cookie),
            ..Self::default()
        };
    }

    /// Whether the method is HEAD, until [`clear`](Self::clear). `None` when it did not
    /// arrive, such as in a head that is too large before it.
    pub(crate) fn is_head(&self) -> Option<bool> {
        self.is_head
    }

    fn join_cookie(&mut self) {
        let Some(mut value) = self.first_cookie.take() else {
            return;
        };
        // Join once, even when other fields came between the parts.
        if !self.more_cookie.is_empty() {
            let extra = self.more_cookie.len();
            self.text.extend_from_slice(&self.more_cookie);
            self.text[value.end..].rotate_right(extra);
            for field in &mut self.fields {
                if field.value.start >= value.end {
                    field.value.start += extra;
                    field.value.end += extra;
                }
            }
            value.end += extra;
        }
        self.fields.push(Field {
            name: header::COOKIE,
            value,
            is_secret: self.is_cookie_secret,
        });
    }

    fn head(&mut self, version: Version) -> Result<Head, Refusal> {
        if let Some(refusal) = self.refusal {
            return Err(refusal);
        }
        self.join_cookie();
        if self.fields.len() > MOST_HEADERS {
            return Err(Refusal::TooManyHeaders);
        }
        // One piece of memory for all values.
        let text = Bytes::copy_from_slice(&self.text);
        let method = self.method.take().ok_or(Refusal::Pseudo)?;
        let uri = self.uri(&method, &text)?;
        let memory = text.len() + memory(self.fields.len());
        let headers = HeaderMap::try_with_capacity(self.fields.len());
        let mut headers = headers.map_err(|_| Refusal::TooManyHeaders)?;
        for field in self.fields.drain(..) {
            let value = HeaderValue::from_maybe_shared(text.slice(field.value));
            let mut value = value.map_err(|_| Refusal::HeaderLine)?;
            value.set_sensitive(field.is_secret);
            let added = headers.try_append(field.name, value);
            added.map_err(|_| Refusal::TooManyHeaders)?;
        }
        let length = stated_length(&mut headers)?;
        let expects = headers.get_all(header::EXPECT).iter();
        let mut expects = expects.map(HeaderValue::as_bytes);
        let expects_continue = expects.any(|value| value.eq_ignore_ascii_case(b"100-continue"));
        let mut request = Request::new(());
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        *request.version_mut() = version;
        *request.headers_mut() = headers;
        Ok(Head {
            request,
            length,
            expects_continue,
            memory,
        })
    }

    /// RFC 9113, sections 8.3.1 and 8.5.
    fn uri(&self, method: &Method, text: &Bytes) -> Result<Uri, Refusal> {
        let authority = self.authority.clone().map(|range| {
            Authority::from_maybe_shared(text.slice(range)).map_err(|_| Refusal::Target)
        });
        let mut parts = uri::Parts::default();
        parts.authority = authority.transpose()?;
        match (&self.scheme, &self.path) {
            (None, None) if *method == Method::CONNECT => {
                let has_port = |authority: &Authority| authority.port_u16().is_some();
                if !parts.authority.as_ref().is_some_and(has_port) {
                    return Err(Refusal::Target);
                }
            }
            (Some(scheme), Some(path_range)) if *method != Method::CONNECT => {
                let scheme = &text[scheme.clone()];
                if scheme.is_empty() {
                    return Err(Refusal::Target);
                }
                let scheme = Scheme::try_from(scheme).map_err(|_| Refusal::Target)?;
                parts.path_and_query = Some(path(method, text.slice(path_range.clone()))?);
                // Without an authority there is no way to write the scheme down, and nobody
                // else could refuse another one.
                if parts.authority.is_some() {
                    parts.scheme = Some(scheme);
                } else if ![Scheme::HTTP, Scheme::HTTPS].contains(&scheme) {
                    return Err(Refusal::Target);
                }
            }
            _ => return Err(Refusal::Pseudo),
        }
        Uri::from_parts(parts).map_err(|_| Refusal::Target)
    }
}

/// Check a field behind the body, which nobody needs.
///
/// # Errors
///
/// Returns the rule that it breaks.
pub fn check_trailer(name: &[u8], value: &[u8]) -> Result<(), Refusal> {
    check(name, value).map_err(|_| Refusal::Trailer)?;
    HeaderValue::from_bytes(value).map_err(|_| Refusal::Trailer)?;
    Ok(())
}

/// RFC 9113, sections 8.2.1 and 8.2.2. The characters of the value come later.
fn check(name: &[u8], value: &[u8]) -> Result<HeaderName, Refusal> {
    // This also refuses a colon and capital letters.
    let name = HeaderName::from_lowercase(name).map_err(|_| Refusal::HeaderLine)?;
    if let [b' ' | b'\t', ..] | [.., b' ' | b'\t'] = value {
        return Err(Refusal::HeaderLine);
    }
    let of_connection = [
        "connection",
        "keep-alive",
        "proxy-connection",
        "transfer-encoding",
        "upgrade",
    ];
    let is_other_te = name == header::TE && !value.eq_ignore_ascii_case(b"trailers");
    if is_other_te || of_connection.contains(&name.as_str()) {
        return Err(Refusal::ConnectionHeader);
    }
    Ok(name)
}

/// The bytes of a [`HeaderMap`] that was made for so many headers.
fn memory(headers: usize) -> usize {
    if headers == 0 {
        return 0;
    }
    let places = (headers + headers / 3).next_power_of_two();
    places * 4 + (places - places / 4) * ENTRY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_cookie_needs_no_join_buffer() {
        let mut gather = Gather::default();
        let cookie = format!("session={}", "a".repeat(592));
        for value in ["", &cookie] {
            gather.add(b":method", b"GET", false);
            gather.add(b":scheme", b"https", false);
            gather.add(b":path", b"/", false);
            gather.add(b"cookie", value.as_bytes(), true);
            gather.add(b"accept", b"*/*", false);
            let head = gather.finish(Version::HTTP_2).unwrap();
            let field = &head.request.headers()[header::COOKIE];
            assert_eq!(field, value);
            assert!(field.is_sensitive());
            // Only a second field needs space outside the other values.
            assert_eq!(gather.more_cookie.capacity(), 0);
        }
    }

    #[test]
    fn one_secret_part_makes_the_whole_cookie_secret() {
        for secrets in [[true, false], [false, true]] {
            let mut gather = Gather::default();
            gather.add(b":method", b"GET", false);
            gather.add(b":scheme", b"https", false);
            gather.add(b":path", b"/", false);
            for (value, is_secret) in ["a=1", "b=2"].into_iter().zip(secrets) {
                gather.add(b"cookie", value.as_bytes(), is_secret);
            }
            let head = gather.finish(Version::HTTP_2).unwrap();
            assert!(head.request.headers()[header::COOKIE].is_sensitive());
        }
    }

    #[test]
    fn joining_cookies_keeps_every_other_field_in_place() {
        let mut gather = Gather::default();
        for first in ["", "a=1"] {
            for last in ["", "b=2"] {
                for (name, value) in [
                    (":method", "GET"),
                    (":scheme", "https"),
                    (":path", "/orders"),
                    ("accept", "*/*"),
                    ("cookie", first),
                    ("content-length", "42"),
                    ("cookie", ""),
                    ("x-empty", ""),
                    ("cookie", last),
                    ("x-after", "value"),
                ] {
                    gather.add(name.as_bytes(), value.as_bytes(), name == "x-after");
                }
                let head = gather.finish(Version::HTTP_2).unwrap();
                let fields = head.request.headers();
                assert_eq!(head.length, Some(42));
                assert_eq!(fields["accept"], "*/*");
                assert_eq!(fields["x-empty"], "");
                assert_eq!(fields["x-after"], "value");
                assert!(fields["x-after"].is_sensitive());
                assert_eq!(fields["cookie"], format!("{first}; ; {last}"));
                assert!(!fields["cookie"].is_sensitive());
                assert_eq!(fields.keys().last(), Some(&header::COOKIE));
            }
        }
    }
}
