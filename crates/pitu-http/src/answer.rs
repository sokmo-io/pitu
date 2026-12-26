//! Reads the head of an answer and decides where its body ends.
//!
//! An answer with more than one reading is refused, never repaired. Two programs
//! that disagree about the end of a body take the rest of one answer for the start
//! of the next, and that one belongs to somebody else.

use bytes::BytesMut;
use http::header::{self, HeaderMap, HeaderValue};
use http::{Method, Response, StatusCode, Version};

use crate::lines::{Lines, length, members, split, trim};
pub(crate) use crate::lines::{has_option, number};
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
    /// Any value of a header can be a reason, because both allow the same characters.
    pub fn new(text: HeaderValue) -> Self {
        Self(text)
    }

    /// The text. It has no control characters except tabs.
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

const START: &[u8] = b"HTTP/1.";

/// Finds the end of a head that arrives in parts, and looks at every byte once.
#[derive(Debug, Clone, Default)]
pub struct Reader(Lines);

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
        // Something else than HTTP may never send the end of a head.
        let known = bytes.len().min(START.len());
        if bytes[..known] != START[..known] {
            return Err(Refusal::StatusLine);
        }
        let most_lines = settings.headers.saturating_add(1);
        let end = self.0.end(bytes, settings.head_bytes, most_lines)?;
        let Some(end) = end else {
            return Ok(None);
        };
        let lines = std::mem::take(self).0.count;
        let bytes = bytes.split_to(end).freeze();
        let separate = settings.separate_values;
        let (mut response, mut headers) = split(&bytes, lines, separate, status_line)?;
        let (framing, keep) = decide(response.status(), response.version(), &mut headers, asked)?;
        *response.headers_mut() = headers;
        Ok(Some(Head {
            response,
            framing,
            keep,
        }))
    }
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
        return Ok((Framing::Empty, keep && ends_with_head(asked.head, headers)));
    }
    Ok((announced, keep && announced != Framing::Close))
}

/// Whether nothing follows an answer that has no body, so that its connection can take
/// another request.
///
/// An application that sends the body all the same may do so late, when the next request
/// is already on its way. Its answer would be that body. A 204 or 304 without a length is
/// normal, but for `HEAD` that length was left open.
pub fn ends_with_head(head: bool, headers: &HeaderMap) -> bool {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return false;
    }
    match length(members(headers, header::CONTENT_LENGTH)) {
        Ok(Some((length, _))) => length == 0,
        Ok(None) => !head,
        Err(_) => false,
    }
}

/// The length that an answer states, once in its headers after this. Whoever reads the answer
/// next sees one length.
///
/// # Errors
///
/// Returns an error if it is no number, or if there are several.
pub fn one_length(headers: &mut HeaderMap) -> Result<Option<u64>, Refusal> {
    let Some((length, repeated)) = length(members(headers, header::CONTENT_LENGTH))? else {
        return Ok(None);
    };
    if repeated {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    Ok(Some(length))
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
    Ok(one_length(headers)?.map_or(Framing::Close, Framing::Length))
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
