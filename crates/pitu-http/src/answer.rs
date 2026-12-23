//! Reads the head of an answer and decides where its body ends.
//!
//! An answer with more than one reading is refused, never repaired. Two programs
//! that disagree about the end of a body take the rest of one answer for the start
//! of the next, and that one belongs to somebody else.

use bytes::{Bytes, BytesMut};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Response, StatusCode, Version};
use memchr::memchr;

use crate::{Refusal, Settings};

/// What a request says about the reading of its answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    /// The method was HEAD, so the answer has no body.
    pub head: bool,
    /// The protocols in the Upgrade headers of the request.
    pub protocols: Vec<HeaderValue>,
}

impl Asked {
    /// Look at a request that is about to be sent.
    pub fn new(method: &Method, headers: &HeaderMap) -> Self {
        Self {
            head: method == Method::HEAD,
            protocols: headers.get_all(header::UPGRADE).iter().cloned().collect(),
        }
    }
}

/// Where the body of an answer ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// There is no body.
    Empty,
    /// After this number of bytes.
    Length(u64),
    /// After the last chunk. See [`Chunks`](crate::chunked::Chunks).
    Chunked,
    /// When the application closes the connection.
    Close,
    /// Nowhere. The connection belongs to another protocol from here on.
    Tunnel,
}

/// The head of an answer.
#[derive(Debug)]
pub struct Head {
    /// Status, version and headers, as the application sent them. A length that
    /// was repeated is there once.
    pub response: Response<()>,
    /// Where the body ends.
    pub framing: Framing,
    /// Another request may follow on the connection.
    pub keep: bool,
}

/// The reason in a status line, as an extension of a response. It is only there
/// when it is not the usual one for the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason(HeaderValue);

impl Reason {
    /// The text. It has no control characters except tabs.
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

const START: &[u8] = b"HTTP/1.";

/// Finds the end of a head that arrives in parts, and looks at every byte once.
#[derive(Debug, Clone, Default)]
pub struct Reader {
    /// Where the search goes on.
    searched: usize,
    /// Where the current line starts.
    line: usize,
    lines: usize,
}

impl Reader {
    /// Take the next head, interim or final, from the start of `bytes`. `None`
    /// means that a part of it is missing: append more and ask again.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the head breaks. The result does not depend on
    /// how the bytes were cut into parts.
    pub fn read(
        &mut self,
        bytes: &mut BytesMut,
        asked: &Asked,
        settings: &Settings,
    ) -> Result<Option<Head>, Refusal> {
        let Some(end) = self.end(bytes, settings)? else {
            return Ok(None);
        };
        let lines = std::mem::take(self).lines;
        let bytes = bytes.split_to(end).freeze();
        parse(&bytes, lines, asked, settings.separate_values).map(Some)
    }

    /// The length of the head, once all of it is there.
    fn end(&mut self, bytes: &[u8], settings: &Settings) -> Result<Option<usize>, Refusal> {
        // Something else than HTTP may never send the end of a head.
        let known = bytes.len().min(START.len());
        if bytes[..known] != START[..known] {
            return Err(Refusal::StatusLine);
        }
        let within = &bytes[..bytes.len().min(settings.head_bytes)];
        while let Some(found) = memchr(b'\n', &within[self.searched..]) {
            let feed = self.searched + found;
            let line = within[self.line..feed].strip_suffix(b"\r");
            let line = line.ok_or(Refusal::LineEnd)?;
            self.searched = feed + 1;
            self.line = self.searched;
            if line.is_empty() {
                return Ok(Some(self.searched));
            }
            self.lines += 1;
            if self.lines - 1 > settings.headers {
                return Err(Refusal::TooManyHeaders);
            }
        }
        self.searched = within.len();
        if within.len() == settings.head_bytes {
            return Err(Refusal::HeadTooLarge);
        }
        Ok(None)
    }
}

/// Read a complete head of `lines` lines and the empty one after them.
///
/// Not with httparse, which also ends a line at a line feed alone. To refuse that,
/// every line would have to be searched again. `benches/head.rs` compares the two.
fn parse(bytes: &Bytes, lines: usize, asked: &Asked, separate: bool) -> Result<Head, Refusal> {
    let mut at = 0;
    // Every line feed has a carriage return before it, or the end was not found.
    let mut next = || {
        let start = at;
        let end = start + memchr(b'\n', &bytes[start..])?;
        at = end + 1;
        Some(start..end - 1)
    };
    let line = next().ok_or(Refusal::StatusLine)?;
    let mut response = status_line(&bytes[line])?;
    let most = lines.saturating_sub(1);
    let mut headers = HeaderMap::try_with_capacity(most).map_err(|_| Refusal::TooManyHeaders)?;
    while let Some(line) = next().filter(|line| !line.is_empty()) {
        let text = &bytes[line.clone()];
        let colon = memchr(b':', text).ok_or(Refusal::HeaderLine)?;
        // This also refuses a space before the colon or at the start of a line.
        let name = HeaderName::from_bytes(&text[..colon]).map_err(|_| Refusal::HeaderLine)?;
        let value = trim(&text[colon + 1..]);
        let value = if separate {
            HeaderValue::from_bytes(value)
        } else {
            HeaderValue::from_maybe_shared(bytes.slice_ref(value))
        };
        let value = value.map_err(|_| Refusal::HeaderLine)?;
        let added = headers.try_append(name, value);
        added.map_err(|_| Refusal::TooManyHeaders)?;
    }
    let (framing, keep) = decide(response.status(), response.version(), &mut headers, asked)?;
    *response.headers_mut() = headers;
    Ok(Head {
        response,
        framing,
        keep,
    })
}

fn status_line(line: &[u8]) -> Result<Response<()>, Refusal> {
    let rest = line.strip_prefix(START).ok_or(Refusal::StatusLine)?;
    let (version, rest) = match rest {
        [b'0', b' ', rest @ ..] => (Version::HTTP_10, rest),
        [b'1', b' ', rest @ ..] => (Version::HTTP_11, rest),
        _ => return Err(Refusal::StatusLine),
    };
    let (code, reason) = rest.split_at_checked(3).ok_or(Refusal::StatusLine)?;
    let status = StatusCode::from_bytes(code).map_err(|_| Refusal::StatusLine)?;
    // Many programs leave out the space when they have no reason to give.
    let reason = match reason {
        [] => reason,
        [b' ', reason @ ..] => reason,
        _ => return Err(Refusal::StatusLine),
    };
    let mut response = Response::new(());
    *response.status_mut() = status;
    *response.version_mut() = version;
    if status.canonical_reason().map(str::as_bytes) != Some(reason) {
        // A reason and the value of a header allow the same characters.
        let reason = HeaderValue::from_bytes(reason).map_err(|_| Refusal::StatusLine)?;
        response.extensions_mut().insert(Reason(reason));
    }
    Ok(response)
}

/// Without the spaces and tabs around it. `trim_ascii` would also hide control
/// characters.
fn trim(mut text: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] | [rest @ .., b' ' | b'\t'] = text {
        text = rest;
    }
    text
}

/// The members of a header that is a list, over all of its lines.
fn members(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &[u8]> {
    let values = headers.get_all(name).iter();
    values.flat_map(|value| value.as_bytes().split(|&byte| byte == b',').map(trim))
}

/// Whether the Connection header has this option.
pub(crate) fn has_option(headers: &HeaderMap, option: &str) -> bool {
    members(headers, header::CONNECTION).any(|found| found.eq_ignore_ascii_case(option.as_bytes()))
}

/// RFC 9112, section 6.3, without the parts that let a client guess. Also returns
/// whether another request may follow.
fn decide(
    status: StatusCode,
    version: Version,
    headers: &mut HeaderMap,
    asked: &Asked,
) -> Result<(Framing, bool), Refusal> {
    let announced = announced(version, headers)?;
    let has_body = !matches!(announced, Framing::Length(0) | Framing::Close);
    let old = version == Version::HTTP_10;
    let keep = !has_option(headers, "close") && (!old || has_option(headers, "keep-alive"));
    if status == StatusCode::SWITCHING_PROTOCOLS {
        if has_body {
            return Err(Refusal::InterimBody);
        }
        if old || !accepts(headers, &asked.protocols) {
            return Err(Refusal::Upgrade);
        }
        return Ok((Framing::Tunnel, false));
    }
    if status.is_informational() {
        // The next bytes are read as an answer at once, so they must be one.
        if has_body {
            return Err(Refusal::InterimBody);
        }
        return Ok((Framing::Empty, keep));
    }
    if asked.head || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED) {
        // An application that sends the body all the same may do so late, when the
        // next request is already on its way. Its answer would be that body.
        return Ok((Framing::Empty, keep && !has_body));
    }
    Ok((announced, keep && announced != Framing::Close))
}

/// The body that the headers announce, whether the answer has one or not.
fn announced(version: Version, headers: &mut HeaderMap) -> Result<Framing, Refusal> {
    let mut codings = headers.get_all(header::TRANSFER_ENCODING).iter();
    if let Some(coding) = codings.next() {
        if headers.contains_key(header::CONTENT_LENGTH) {
            return Err(Refusal::TwoFramings);
        }
        let chunked = coding.as_bytes().eq_ignore_ascii_case(b"chunked");
        return if chunked && codings.next().is_none() && version == Version::HTTP_11 {
            Ok(Framing::Chunked)
        } else {
            Err(Refusal::TransferCoding)
        };
    }
    let mut members = members(headers, header::CONTENT_LENGTH);
    let Some(first) = members.next() else {
        return Ok(Framing::Close);
    };
    let length = number(first).ok_or(Refusal::Length)?;
    let mut repeated = false;
    for member in members {
        if number(member) != Some(length) {
            return Err(Refusal::Length);
        }
        repeated = true;
    }
    if repeated {
        // RFC 9110, section 8.6. Whoever reads the answer next sees one length.
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    Ok(Framing::Length(length))
}

/// A number of digits only. `parse` alone would accept a plus sign.
pub(crate) fn number(text: &[u8]) -> Option<u64> {
    let digits = text.iter().all(u8::is_ascii_digit);
    let text = std::str::from_utf8(text).ok().filter(|_| digits)?;
    text.parse().ok()
}

/// Whether the application switches to a protocol that the request offered.
fn accepts(headers: &HeaderMap, offered: &[HeaderValue]) -> bool {
    let is_offered = |protocol: &[u8]| {
        let mut offers = offered
            .iter()
            .flat_map(|value| value.as_bytes().split(|&byte| byte == b',').map(trim));
        !protocol.is_empty() && offers.any(|offer| offer.eq_ignore_ascii_case(protocol))
    };
    let mut protocols = members(headers, header::UPGRADE).peekable();
    protocols.peek().is_some() && protocols.all(is_offered)
}
