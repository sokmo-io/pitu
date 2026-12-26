//! The names and values that PHP gets as `$_SERVER`.

use std::borrow::Cow;
use std::fmt;

use http::header::{self, HeaderMap, HeaderName};

use super::{BEGIN, HEADER, MOST, PARAMS, header};
use crate::lines::trim;

/// PHP answers one request as a web server expects it, and closes the connection after it.
const RESPONDER: [u8; 8] = [0, 1, 0, 0, 0, 0, 0, 0];
/// From this length on, FastCGI writes a length in four bytes.
const LONG: usize = 128;

/// The start of a request: every name with its value.
///
/// PHP closes the connection when a name and its value do not stand in one record, although
/// FastCGI allows that. So a record ends before a pair that has no room in it any more.
#[derive(Debug, Clone)]
pub struct Params {
    records: Vec<u8>,
    /// Where the last record starts. Its length is written when it ends.
    last: usize,
}

/// A name and its value have no room in one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLong;

impl fmt::Display for TooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a name with its value is too long for one record")
    }
}

impl std::error::Error for TooLong {}

impl Default for Params {
    fn default() -> Self {
        Self::new()
    }
}

impl Params {
    /// Begin a request without any name.
    pub fn new() -> Self {
        let mut records = Vec::with_capacity(2048);
        records.extend_from_slice(&header(BEGIN, RESPONDER.len()));
        records.extend_from_slice(&RESPONDER);
        let last = records.len();
        records.extend_from_slice(&header(PARAMS, 0));
        Self { records, last }
    }

    /// Add a name with its value. The caller chooses the name, so nothing of a visitor may
    /// become one here.
    ///
    /// # Errors
    ///
    /// Returns an error if both have no room in one record.
    pub fn add(&mut self, name: &[u8], value: &[u8]) -> Result<(), TooLong> {
        let size = room(name) + room(value);
        if size > MOST {
            return Err(TooLong);
        }
        if self.open() + size > MOST {
            self.close();
            self.last = self.records.len();
            self.records.extend_from_slice(&header(PARAMS, 0));
        }
        self.length(name.len());
        self.length(value.len());
        self.records.extend_from_slice(name);
        self.records.extend_from_slice(value);
        Ok(())
    }

    /// Add each header of a request as `HTTP_…`, once.
    ///
    /// - `Proxy` is left out. Many programs take `HTTP_PROXY` for a setting of their own.
    /// - So is a name with `_`, which PHP could not tell from the one with `-`.
    /// - `Content-Type` and `Content-Length` have names without `HTTP_`. The length is up to
    ///   the caller, who knows how long the body really is.
    ///
    /// # Errors
    ///
    /// Returns an error if a header has no room in one record.
    pub fn add_headers(&mut self, headers: &HeaderMap) -> Result<(), TooLong> {
        let mut name = Vec::new();
        for key in headers.keys() {
            let text = key.as_str();
            if text == "proxy" || text.contains('_') || key == header::CONTENT_LENGTH {
                continue;
            }
            name.clear();
            if key != header::CONTENT_TYPE {
                name.extend_from_slice(b"HTTP_");
            }
            name.extend(text.bytes().map(|byte| match byte {
                b'-' => b'_',
                byte => byte.to_ascii_uppercase(),
            }));
            self.add(&name, &joined(headers, key))?;
        }
        Ok(())
    }

    /// All records, with the empty one that ends them.
    pub(super) fn finish(mut self) -> Vec<u8> {
        if self.open() > 0 {
            self.close();
            self.records.extend_from_slice(&header(PARAMS, 0));
        }
        self.records
    }

    /// The bytes in the last record.
    fn open(&self) -> usize {
        self.records.len() - self.last - HEADER
    }

    /// Write the length of the last record.
    fn close(&mut self) {
        let start = header(PARAMS, self.open());
        self.records[self.last..self.last + HEADER].copy_from_slice(&start);
    }

    fn length(&mut self, length: usize) {
        // Longer ones were refused.
        let [.., third, second, first] = length.to_be_bytes();
        if length < LONG {
            self.records.push(first);
        } else {
            self.records
                .extend_from_slice(&[0x80, third, second, first]);
        }
    }
}

/// How many bytes a name or a value takes, with its length.
fn room(text: &[u8]) -> usize {
    text.len() + if text.len() < LONG { 1 } else { 4 }
}

/// The value of a header, with the values of all its lines.
fn joined<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Cow<'a, [u8]> {
    let mut values = headers.get_all(name).iter();
    let mut values = values.by_ref().map(|value| trim(value.as_bytes()));
    let first = values.next().unwrap_or_default();
    let Some(second) = values.next() else {
        return first.into();
    };
    // See RFC 6265, section 4.2.1. A comma can be a part of a cookie.
    let between: &[u8] = if name == header::COOKIE { b"; " } else { b", " };
    let mut joined = first.to_vec();
    for value in std::iter::once(second).chain(values) {
        joined.extend_from_slice(between);
        joined.extend_from_slice(value);
    }
    joined.into()
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    /// The pairs in each record, read as PHP does it.
    fn read(records: &[u8]) -> Vec<Vec<(String, String)>> {
        let mut rest = records;
        let mut all = Vec::new();
        assert_eq!(rest[..16], [1, 1, 0, 1, 0, 8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        rest = &rest[16..];
        loop {
            let (start, after) = rest.split_at(8);
            assert_eq!((&start[..4], &start[6..]), (&[1, 4, 0, 1][..], &[0, 0][..]));
            let size = usize::from(u16::from_be_bytes([start[4], start[5]]));
            let (mut content, after) = after.split_at(size);
            rest = after;
            if size == 0 {
                assert_eq!(rest, b"", "something follows the end");
                return all;
            }
            let length = |content: &mut &[u8]| {
                let first = content[0];
                if first < 128 {
                    *content = &content[1..];
                    return usize::from(first);
                }
                let four = [first & 0x7f, content[1], content[2], content[3]];
                *content = &content[4..];
                usize::try_from(u32::from_be_bytes(four)).unwrap()
            };
            let mut pairs = Vec::new();
            while !content.is_empty() {
                let (name, value) = (length(&mut content), length(&mut content));
                let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
                pairs.push((text(&content[..name]), text(&content[name..name + value])));
                content = &content[name + value..];
            }
            all.push(pairs);
        }
    }

    #[test]
    fn lengths_have_one_byte_up_to_127_and_four_from_128() {
        for name in [0, 1, 127, 128, 255, 256, 5000] {
            for value in [0, 1, 127, 128, 129, 255, 256, 16_383, 16_384, 60_000] {
                let pair = ("n".repeat(name), "v".repeat(value));
                let mut params = Params::new();
                params.add(pair.0.as_bytes(), pair.1.as_bytes()).unwrap();
                params.add(b"NEXT", b"1").unwrap();
                let records = params.finish();
                let short = |length: usize| length <= 127;
                let at = 16 + 8;
                assert_eq!(records[at] < 128, short(name));
                let second = at + if short(name) { 1 } else { 4 };
                assert_eq!(records[second] < 128, short(value));
                let next = ("NEXT".to_owned(), "1".to_owned());
                assert_eq!(read(&records), [vec![pair, next]], "{name} {value}");
            }
        }
    }

    #[test]
    fn a_name_and_its_value_never_cross_two_records() {
        // The next pair has 1 + 1 + 1 + 1 bytes. The first ends right before it, at the last
        // place where it has room, or one byte later.
        for (value, records) in [(65_535 - 6 - 4, 1), (65_535 - 6 - 3, 2), (65_535 - 6, 2)] {
            let mut params = Params::new();
            params.add(b"A", "v".repeat(value).as_bytes()).unwrap();
            params.add(b"B", b"w").unwrap();
            let read = read(&params.finish());
            assert_eq!(read.len(), records, "{value}");
            let pairs: Vec<_> = read.into_iter().flatten().collect();
            assert_eq!(pairs[0].1.len(), value);
            assert_eq!(pairs[1], ("B".into(), "w".into()));
        }
        let mut params = Params::new();
        let long = "v".repeat(65_535 - 5);
        assert_eq!(params.add(b"A", long.as_bytes()), Err(TooLong));
        // Nothing of it stays.
        params.add(b"B", b"w").unwrap();
        assert_eq!(read(&params.finish()), [[("B".into(), "w".into())]]);
        assert_eq!(read(&Params::new().finish()), Vec::<Vec<_>>::new());
    }

    #[test]
    fn many_pairs_fill_as_many_records_as_they_need() {
        let mut params = Params::new();
        let value = "v".repeat(1000);
        for number in 0..500 {
            params
                .add(format!("HTTP_{number}").as_bytes(), value.as_bytes())
                .unwrap();
        }
        let read = read(&params.finish());
        assert!(read.len() > 7, "{}", read.len());
        let names: Vec<_> = read.into_iter().flatten().map(|(name, _)| name).collect();
        let expected: Vec<_> = (0..500).map(|number| format!("HTTP_{number}")).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn headers_become_names_that_no_visitor_can_choose() {
        for (lines, expected) in [
            (
                &[("host", "example.com")][..],
                &[("HTTP_HOST", "example.com")][..],
            ),
            (&[("x-a-b", "1")], &[("HTTP_X_A_B", "1")]),
            // Settings of PHP and of the program that the request asks for.
            (&[("php-value", "x")], &[("HTTP_PHP_VALUE", "x")]),
            (
                &[("script-filename", "/x")],
                &[("HTTP_SCRIPT_FILENAME", "/x")],
            ),
            (&[("http-host", "x")], &[("HTTP_HTTP_HOST", "x")]),
            (&[("proxy", "http://evil.example")], &[]),
            (&[("x_real_ip", "1.1.1.1"), ("php_admin_value", "x")], &[]),
            (
                &[("content-type", "text/plain")],
                &[("CONTENT_TYPE", "text/plain")],
            ),
            // Whoever knows the body says how long it is.
            (&[("content-length", "5")], &[]),
            (&[("x-empty", "")], &[("HTTP_X_EMPTY", "")]),
            (
                &[("accept", "a"), ("accept", "b")],
                &[("HTTP_ACCEPT", "a, b")],
            ),
            (
                &[("cookie", "a=1"), ("cookie", "b=2"), ("cookie", "c=3")],
                &[("HTTP_COOKIE", "a=1; b=2; c=3")],
            ),
            // What is around a value goes before the values meet.
            (
                &[("accept", " \ta \t"), ("accept", "\tb"), ("accept", " ")],
                &[("HTTP_ACCEPT", "a, b, ")],
            ),
            (
                &[("cookie", " a=1 "), ("cookie", "\tb=2")],
                &[("HTTP_COOKIE", "a=1; b=2")],
            ),
        ] {
            let mut headers = HeaderMap::new();
            for (name, value) in lines {
                headers.append(*name, HeaderValue::from_static(value));
            }
            let mut params = Params::new();
            params.add_headers(&headers).unwrap();
            let read: Vec<_> = read(&params.finish()).into_iter().flatten().collect();
            let expected: Vec<_> = expected
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            assert_eq!(read, expected, "{lines:?}");
        }
    }
}
