//! The lines of a head, which requests and answers have in common.

use bytes::Bytes;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use memchr::memchr;

use crate::Refusal;

/// Finds the end of a head that arrives in parts, and looks at every byte once.
#[derive(Debug, Clone, Default)]
pub(crate) struct Lines {
    /// Where the search goes on.
    searched: usize,
    /// Where the current line starts.
    line: usize,
    /// Complete lines, without the empty one at the end.
    pub(crate) count: usize,
}

impl Lines {
    /// The length of the head, once all of it is there. The first line counts too.
    pub(crate) fn end(
        &mut self,
        bytes: &[u8],
        most_bytes: usize,
        most_lines: usize,
    ) -> Result<Option<usize>, Refusal> {
        let within = &bytes[..bytes.len().min(most_bytes)];
        while let Some(found) = memchr(b'\n', &within[self.searched..]) {
            let feed = self.searched + found;
            let line = within[self.line..feed].strip_suffix(b"\r");
            let line = line.ok_or(Refusal::LineEnd)?;
            self.searched = feed + 1;
            self.line = self.searched;
            if line.is_empty() {
                return Ok(Some(self.searched));
            }
            self.count += 1;
            if self.count > most_lines {
                return Err(Refusal::TooManyHeaders);
            }
        }
        self.searched = within.len();
        if within.len() == most_bytes {
            return Err(Refusal::HeadTooLarge);
        }
        Ok(None)
    }
}

/// Take a complete head of `count` lines apart: the first line, and the headers.
///
/// Not with httparse, which also ends a line at a line feed alone. To refuse that,
/// every line would have to be searched again. `benches/head.rs` compares the two.
pub(crate) fn split<T>(
    bytes: &Bytes,
    count: usize,
    separate: bool,
    first: impl FnOnce(&[u8]) -> Result<T, Refusal>,
) -> Result<(T, HeaderMap), Refusal> {
    // Every line feed has a carriage return before it, or the end was not found.
    let end = memchr(b'\n', bytes).unwrap_or_default();
    let first = first(&bytes[..end.saturating_sub(1)])?;
    let headers = fields(bytes, end + 1, count.saturating_sub(1), separate)?;
    Ok((first, headers))
}

/// Read `count` headers of a complete head, from the byte `at` on.
pub(crate) fn fields(
    bytes: &Bytes,
    mut at: usize,
    count: usize,
    separate: bool,
) -> Result<HeaderMap, Refusal> {
    let mut next = || {
        let start = at;
        let end = start + memchr(b'\n', bytes.get(start..)?)?;
        at = end + 1;
        Some(start..end - 1)
    };
    let mut headers = HeaderMap::try_with_capacity(count).map_err(|_| Refusal::TooManyHeaders)?;
    while let Some(line) = next().filter(|line| !line.is_empty()) {
        let text = &bytes[line];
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
    Ok(headers)
}

/// Without the spaces and tabs around it. `trim_ascii` would also hide control
/// characters.
pub(crate) fn trim(mut text: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] | [rest @ .., b' ' | b'\t'] = text {
        text = rest;
    }
    text
}

/// The members of a header that is a list, over all of its lines.
pub(crate) fn members(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &[u8]> {
    let values = headers.get_all(name).iter();
    values.flat_map(|value| value.as_bytes().split(|&byte| byte == b',').map(trim))
}

/// Whether the Connection header has this option.
pub(crate) fn has_option(headers: &HeaderMap, option: &str) -> bool {
    let mut options = members(headers, http::header::CONNECTION);
    options.any(|found| found.eq_ignore_ascii_case(option.as_bytes()))
}

/// The one length that all of `texts` state, and whether there was more than one.
/// See RFC 9110, section 8.6.
pub(crate) fn length<'a>(
    mut texts: impl Iterator<Item = &'a [u8]>,
) -> Result<Option<(u64, bool)>, Refusal> {
    let Some(first) = texts.next() else {
        return Ok(None);
    };
    let length = number(first).ok_or(Refusal::Length)?;
    let mut repeated = false;
    for text in texts {
        if number(text) != Some(length) {
            return Err(Refusal::Length);
        }
        repeated = true;
    }
    Ok(Some((length, repeated)))
}

/// A number of digits only. `parse` alone would accept a plus sign.
pub(crate) fn number(text: &[u8]) -> Option<u64> {
    let digits = text.iter().all(u8::is_ascii_digit);
    let text = std::str::from_utf8(text).ok().filter(|_| digits)?;
    text.parse().ok()
}

/// What the name of a header and a method may have. See RFC 9110, section 5.6.2.
pub(crate) fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}
