//! Reads the head of a request and decides where its body ends.
//!
//! The [visitor](crate::visitor) side uses it. [RFC 0007] has every rule with its paragraph in the
//! standard, and the answer that a visitor gets.
//!
//! What a stranger sends is refused when it has more than one reading. Otherwise the
//! end of one request could be the start of another that nobody checked.
//!
//! [RFC 0007]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0007-http1-for-visitors.md

use bytes::{Buf, Bytes, BytesMut};
use http::header::{self, HeaderMap, HeaderValue};
use http::uri::PathAndQuery;
use http::{Method, Request, StatusCode, Uri, Version};
use memchr::{memchr, memrchr};

use crate::Refusal;
use crate::chunked::Chunks;
use crate::lines::{Lines, has_option, is_token, length, members, split};

/// The longest method. The longest one that is registered has 17 characters.
pub const MOST_METHOD: usize = 32;
/// The longest target, whatever the limit for the head is.
pub const MOST_TARGET: usize = u16::MAX as usize - 1;

/// The longest body. The program behind Pitu may count with a sign.
pub const MOST_LENGTH: u64 = i64::MAX as u64;

/// The part of the first bytes of HTTP/2 that looks like a head. See RFC 9113,
/// section 3.4.
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\n";

/// How much one head may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes, with the first line and the empty one at the end.
    pub head_bytes: usize,
    /// The most headers.
    pub headers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head_bytes: 32 * 1024,
            headers: 100,
        }
    }
}

/// Where the body of a request ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// There is no body.
    Empty,
    /// After this number of bytes, at least one.
    Length(u64),
    /// After the last chunk.
    Chunked,
}

/// The head of a request.
#[derive(Debug)]
pub struct Head {
    /// Method, target, version and headers as the visitor sent them. A length that
    /// was repeated is there once.
    pub request: Request<()>,
    /// Where the body ends.
    pub framing: Framing,
    /// Another request may follow on the connection.
    pub keep: bool,
    /// The visitor may wait for `100 Continue` before it sends the body.
    pub expects_continue: bool,
    /// The visitor would go on with one of the protocols in the Upgrade headers.
    pub upgrade: bool,
}

/// Finds the end of a head that arrives in parts, and reads it once it is complete.
#[derive(Debug, Clone, Default)]
pub struct Reader {
    lines: Lines,
    /// The empty line before the request was dropped.
    skipped: bool,
    /// The method is complete.
    started: bool,
    /// The last request that began is a HEAD. The answer to a refused one has to know.
    pub(crate) is_head: bool,
}

impl Reader {
    /// Take the next head from the start of `bytes`. `None` means that a part of it
    /// is missing: append more and ask again.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the head breaks. The result does not depend on
    /// how the bytes were cut into parts.
    pub fn read(&mut self, bytes: &mut BytesMut, limits: &Limits) -> Result<Option<Head>, Refusal> {
        if !self.skipped && !self.started {
            match bytes[..] {
                [b'\r'] => return Ok(None),
                [b'\r', b'\n', ..] => {
                    bytes.advance(2);
                    self.skipped = true;
                }
                _ => {}
            }
        }
        self.start(bytes)?;
        let most_lines = limits.headers.saturating_add(1);
        let end = match self.lines.end(bytes, limits.head_bytes, most_lines) {
            Err(Refusal::HeadTooLarge) if self.lines.count == 0 => {
                return Err(Refusal::TargetTooLong);
            }
            end => end?,
        };
        let Some(end) = end else {
            return Ok(None);
        };
        let count = self.lines.count;
        *self = Self {
            is_head: self.is_head,
            ..Self::default()
        };
        let bytes = bytes.split_to(end).freeze();
        if bytes == PREFACE {
            return Err(Refusal::Preface);
        }
        let first = |line: &[u8]| request_line(&bytes, line);
        let (request, headers) = split(&bytes, count, false, first)?;
        head(request, headers).map(Some)
    }

    /// Something else than HTTP may never send the end of a line.
    fn start(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        if self.started {
            return Ok(());
        }
        let within = &bytes[..bytes.len().min(MOST_METHOD + 1)];
        self.is_head = within.starts_with(b"HEAD ");
        match within.iter().position(|&byte| !is_token(byte)) {
            Some(end) if end > 0 && within[end] == b' ' => self.started = true,
            Some(0) if within[0] == b'\n' => return Err(Refusal::LineEnd),
            Some(_) => return Err(Refusal::RequestLine),
            None if within.len() > MOST_METHOD => return Err(Refusal::Method),
            None => {}
        }
        Ok(())
    }
}

/// RFC 9112, section 3. `line` is a part of `bytes`.
fn request_line(bytes: &Bytes, line: &[u8]) -> Result<Request<()>, Refusal> {
    let first = memchr(b' ', line).ok_or(Refusal::RequestLine)?;
    // A space too many ends up in the target, which cannot have one.
    let last = memrchr(b' ', line).filter(|&last| last > first);
    let last = last.ok_or(Refusal::RequestLine)?;
    let (method, text) = (&line[..first], &line[first + 1..last]);
    let version = match &line[last + 1..] {
        b"HTTP/1.1" => Version::HTTP_11,
        b"HTTP/1.0" => Version::HTTP_10,
        [b'H', b'T', b'T', b'P', b'/', major, b'.', minor]
            if major.is_ascii_digit() && minor.is_ascii_digit() =>
        {
            return Err(Refusal::Version);
        }
        _ => return Err(Refusal::RequestLine),
    };
    let method = Method::from_bytes(method).map_err(|_| Refusal::RequestLine)?;
    let uri = target(&method, bytes.slice_ref(text))?;
    let mut request = Request::new(());
    *request.method_mut() = method;
    *request.uri_mut() = uri;
    *request.version_mut() = version;
    Ok(request)
}

/// The four forms of RFC 9112, section 3.2.
fn target(method: &Method, text: Bytes) -> Result<Uri, Refusal> {
    if is_path(method, &text) && method != Method::CONNECT {
        return path(method, text).map(Uri::from);
    }
    check_target(&text)?;
    let uri = Uri::from_maybe_shared(text).map_err(|_| Refusal::Target)?;
    let fits = if method == Method::CONNECT {
        uri.scheme().is_none() && uri.port_u16().is_some()
    } else {
        uri.scheme().is_some()
    };
    if fits { Ok(uri) } else { Err(Refusal::Target) }
}

/// The path and the query, which every version of HTTP writes in the same way.
pub(crate) fn path(method: &Method, text: Bytes) -> Result<PathAndQuery, Refusal> {
    check_target(&text)?;
    if !is_path(method, &text) {
        return Err(Refusal::Target);
    }
    PathAndQuery::from_maybe_shared(text).map_err(|_| Refusal::Target)
}

fn is_path(method: &Method, text: &[u8]) -> bool {
    text.starts_with(b"/") || (method == Method::OPTIONS && text == b"*")
}

fn check_target(text: &[u8]) -> Result<(), Refusal> {
    if text.len() > MOST_TARGET {
        return Err(Refusal::TargetTooLong);
    }
    // `http` would drop a fragment without a word.
    if memchr(b'#', text).is_some() {
        return Err(Refusal::Target);
    }
    Ok(())
}

fn head(mut request: Request<()>, mut headers: HeaderMap) -> Result<Head, Refusal> {
    let is_new = request.version() == Version::HTTP_11;
    // HTTP/2 has no such rule, so this is not one of the checks that all share.
    let mut hosts = headers.get_all(header::HOST).iter();
    if (hosts.next().is_none() && is_new) || hosts.next().is_some() {
        return Err(Refusal::Host);
    }
    let framing = framing(is_new, &mut headers)?;
    let has = |name, wanted: &[u8]| {
        members(&headers, name).any(|found| found.eq_ignore_ascii_case(wanted))
    };
    let expects_continue =
        is_new && framing != Framing::Empty && has(header::EXPECT, b"100-continue");
    let upgrade =
        is_new && has_option(&headers, "upgrade") && headers.contains_key(header::UPGRADE);
    // What follows a CONNECT is meant for the tunnel, also when there will be none.
    let keep = request.method() != Method::CONNECT
        && !has_option(&headers, "close")
        && (is_new || has_option(&headers, "keep-alive"));
    *request.headers_mut() = headers;
    Ok(Head {
        request,
        framing,
        keep,
        expects_continue,
        upgrade,
    })
}

/// RFC 9112, section 6.3, without the parts that let a server guess.
fn framing(is_new: bool, headers: &mut HeaderMap) -> Result<Framing, Refusal> {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        if headers.contains_key(header::CONTENT_LENGTH) {
            return Err(Refusal::TwoFramings);
        }
        if !is_new {
            return Err(Refusal::OpenCoding);
        }
        return transfer_coding(members(headers, header::TRANSFER_ENCODING));
    }
    Ok(match stated_length(headers)? {
        None | Some(0) => Framing::Empty,
        Some(length) => Framing::Length(length),
    })
}

fn transfer_coding<'a>(mut codings: impl Iterator<Item = &'a [u8]>) -> Result<Framing, Refusal> {
    let chunked = codings.position(|coding| coding.eq_ignore_ascii_case(b"chunked"));
    match chunked {
        None => Err(Refusal::OpenCoding),
        Some(_) if codings.next().is_some() => Err(Refusal::OpenCoding),
        Some(0) => Ok(Framing::Chunked),
        Some(_) => Err(Refusal::TransferCoding),
    }
}

/// The length that a request states, once in its headers after this. The rule is the
/// same in every version of HTTP.
pub(crate) fn stated_length(headers: &mut HeaderMap) -> Result<Option<u64>, Refusal> {
    // Each line has to be one number. A list in one line is what a program on the
    // way makes out of two lines, and Pitu never accepted it.
    let lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some((length, repeated)) = length(lengths.map(HeaderValue::as_bytes))? else {
        return Ok(None);
    };
    if length > MOST_LENGTH {
        return Err(Refusal::Length);
    }
    if repeated {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    Ok(Some(length))
}

/// The status of the answer to a request that was refused. `None` means that the
/// connection closes without one.
pub fn status(refusal: Refusal) -> Option<StatusCode> {
    Some(match refusal {
        Refusal::Preface => return None,
        Refusal::Method | Refusal::TransferCoding => StatusCode::NOT_IMPLEMENTED,
        Refusal::TargetTooLong => StatusCode::URI_TOO_LONG,
        Refusal::HeadTooLarge | Refusal::TooManyHeaders => {
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE
        }
        Refusal::Version => StatusCode::HTTP_VERSION_NOT_SUPPORTED,
        _ => StatusCode::BAD_REQUEST,
    })
}

/// Reads the body behind a head, however it is cut into parts.
#[derive(Debug, Clone)]
pub enum Body {
    /// What is left of a body with a length.
    Length(u64),
    /// A chunked body.
    Chunked(Chunks),
}

impl Body {
    /// Start at the first byte after the head.
    pub fn new(framing: Framing) -> Self {
        match framing {
            Framing::Empty => Self::Length(0),
            Framing::Length(length) => Self::Length(length),
            Framing::Chunked => Self::Chunked(Chunks::default()),
        }
    }

    /// Whether the body ended. The bytes that are left belong to the next request.
    pub fn is_end(&self) -> bool {
        match self {
            Self::Length(left) => *left == 0,
            Self::Chunked(chunks) => chunks.is_end(),
        }
    }

    /// The next piece of the body in `input`, which moves on behind it. `None`
    /// means that all of `input` was used, or that the body ended.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the body breaks.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<&'a [u8]>, Refusal> {
        match self {
            Self::Chunked(chunks) => chunks.next(input),
            Self::Length(left) => {
                let most = usize::try_from(*left).unwrap_or(usize::MAX);
                let (piece, rest) = input.split_at(input.len().min(most));
                *input = rest;
                *left -= piece.len() as u64;
                Ok(Some(piece).filter(|piece| !piece.is_empty()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_after_chunked_needs_a_list() {
        // The first member after chunked already makes the end ambiguous.
        let mut codings = [b"chunked".as_slice(), b"gzip", b"chunked"].into_iter();
        assert_eq!(transfer_coding(&mut codings), Err(Refusal::OpenCoding));
        assert_eq!(codings.next(), Some(b"chunked".as_slice()));
    }
}
