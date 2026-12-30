//! What to answer about a file that exists. See RFC 9110, sections 13 and 14.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::time::{Duration, UNIX_EPOCH};

use http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderName, IF_MATCH,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE, LAST_MODIFIED, RANGE,
};
use http::{HeaderMap, HeaderValue, StatusCode};

use super::path::Wanted;
use super::{Question, kind};

/// The headers of a request that this module reads.
pub(super) const ASKED: [HeaderName; 6] = [
    IF_MATCH,
    IF_UNMODIFIED_SINCE,
    IF_NONE_MATCH,
    IF_MODIFIED_SINCE,
    IF_RANGE,
    RANGE,
];
/// The last second that a header can name, in the year 9999.
const LAST: u64 = 253_402_300_799;

/// What the disk says about an open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Facts {
    /// Its size in bytes.
    pub length: u64,
    /// The second in which its content changed, since 1970. Absent if that is in the future
    /// or before 1970.
    pub modified: Option<u64>,
    /// When its content changed, in seconds and nanoseconds, whatever the clock says now.
    pub written: (i64, i64),
    /// When anything about it changed, in the same way. Nobody can set this.
    pub changed: (i64, i64),
    /// Its device and its number there. The clock of a disk makes steps, so two releases can
    /// have files of the same length that changed at the same time.
    pub id: (u64, u64),
}

impl Facts {
    fn tag(&self) -> String {
        // Mixed, because the numbers of a disk are not for visitors.
        let mut id = DefaultHasher::new();
        self.id.hash(&mut id);
        let (id, (seconds, nanoseconds)) = (id.finish(), self.changed);
        format!("\"{id:x}-{seconds:x}-{nanoseconds:x}-{:x}\"", self.length)
    }

    fn date(&self) -> Option<String> {
        let second = self.modified.filter(|&second| second <= LAST)?;
        Some(httpdate::fmt_http_date(
            UNIX_EPOCH + Duration::from_secs(second),
        ))
    }
}

/// The answer about a file, without its bytes.
#[derive(Debug)]
pub struct Head {
    /// 200, 206, 304, 412 or 416.
    pub status: StatusCode,
    /// File headers, before the site defaults and date.
    pub headers: HeaderMap,
    /// Which bytes follow. It is empty after `HEAD` too.
    pub bytes: Range<u64>,
    /// Whether the 200 behind this 206 or 304 can vary by content coding.
    pub(crate) varies: bool,
}

/// Which part of a file a request gets.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Whole,
    Some(Range<u64>),
    /// It has a current copy.
    NotModified,
    /// It is about another version of the file.
    OtherVersion,
    /// The file ends before the range begins.
    OutOfRange,
}

/// The gateway applies the site's cache policy to all answers together.
pub fn describe(wanted: &Wanted, question: &Question, facts: &Facts) -> Head {
    let part = part(question, facts);
    let length = facts.length;
    let mut headers = HeaderMap::new();
    let mut set = |name, value: &str| {
        // Digits, hyphens and names of this module are always allowed.
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    };
    let (status, bytes) = match part {
        Part::Whole => (StatusCode::OK, 0..length),
        Part::Some(range) => {
            let (first, last) = (range.start, range.end.saturating_sub(1));
            set(CONTENT_RANGE, &format!("bytes {first}-{last}/{length}"));
            (StatusCode::PARTIAL_CONTENT, range)
        }
        Part::NotModified => (StatusCode::NOT_MODIFIED, 0..0),
        Part::OtherVersion => (StatusCode::PRECONDITION_FAILED, 0..0),
        Part::OutOfRange => {
            set(CONTENT_RANGE, &format!("bytes */{length}"));
            (StatusCode::RANGE_NOT_SATISFIABLE, 0..0)
        }
    };
    if status.is_success() {
        set(CONTENT_TYPE, kind::media_type(wanted.name()));
        set(ACCEPT_RANGES, "bytes");
        set(CONTENT_LENGTH, &(bytes.end - bytes.start).to_string());
    }
    if status.is_success() || status == StatusCode::NOT_MODIFIED {
        set(ETAG, &facts.tag());
        if let Some(date) = facts.date() {
            set(LAST_MODIFIED, &date);
        }
    }
    let bytes = if question.is_head { 0..0 } else { bytes };
    Head {
        status,
        headers,
        bytes,
        varies: matches!(
            status,
            StatusCode::PARTIAL_CONTENT | StatusCode::NOT_MODIFIED
        ) && crate::compression::file_varies(kind::media_type(wanted.name()), length),
    }
}

/// The conditions in the order of RFC 9110, section 13.2.2.
fn part(question: &Question, facts: &Facts) -> Part {
    let Question { is_head, headers } = question;
    // The headers of most requests have none of this.
    if headers.is_empty() {
        return Part::Whole;
    }
    let tag = facts.tag();
    let asked = |name: &HeaderName| {
        let mut values = headers.get_all(name).iter();
        let value = values.next().filter(|_| values.next().is_none());
        value.and_then(|value| value.to_str().ok())
    };
    let date = |name| {
        let date = httpdate::parse_http_date(asked(name)?).ok()?;
        date.duration_since(UNIX_EPOCH).ok().map(|at| at.as_secs())
    };

    if headers.contains_key(IF_MATCH) {
        if !names_tag(headers, &IF_MATCH, &tag, false) {
            return Part::OtherVersion;
        }
    } else if let (Some(date), Some(modified)) = (date(&IF_UNMODIFIED_SINCE), facts.modified) {
        if modified > date {
            return Part::OtherVersion;
        }
    }
    if headers.contains_key(IF_NONE_MATCH) {
        if names_tag(headers, &IF_NONE_MATCH, &tag, true) {
            return Part::NotModified;
        }
    } else if let Some(date) = date(&IF_MODIFIED_SINCE) {
        // Not "or later". After a way back to an old release, its file is older than the copy
        // of the browser, and still another one.
        if facts.modified == Some(date) {
            return Part::NotModified;
        }
    }

    // A range is for GET only. A date in `If-Range` can stand for two versions of the same
    // second, so only the tag counts.
    let is_same = !headers.contains_key(IF_RANGE) || asked(&IF_RANGE) == Some(&*tag);
    if *is_head || !is_same {
        return Part::Whole;
    }
    let range = asked(&RANGE).map(|range| read_range(range, facts.length));
    range.unwrap_or(Part::Whole)
}

/// Whether a list of tags has this one, or is `*` and nothing else. A weak one names a file
/// that is as good, but can differ in its bytes.
fn names_tag(headers: &HeaderMap, name: &HeaderName, tag: &str, allows_weak: bool) -> bool {
    let lines = || headers.get_all(name).iter().map(HeaderValue::as_bytes);
    if lines().map(<[u8]>::trim_ascii).eq([b"*"]) {
        return true;
    }
    lines().flat_map(tags).any(|(is_weak, listed)| {
        // Both have their quotation marks.
        listed == tag.as_bytes() && (allows_weak || !is_weak)
    })
}

/// The tags of a list, and whether each is a weak one. A tag of somebody else can have a comma
/// or a `*` inside. The list ends where it is broken.
pub(crate) fn tags(mut list: &[u8]) -> impl Iterator<Item = (bool, &[u8])> {
    std::iter::from_fn(move || {
        while let [b',' | b' ' | b'\t', rest @ ..] = list {
            list = rest;
        }
        let strong = list.strip_prefix(b"W/");
        let quoted = strong.unwrap_or(list);
        let inside = quoted.strip_prefix(b"\"")?;
        let end = inside.iter().position(|&byte| byte == b'"')?;
        let (tag, rest) = quoted.split_at(end + 2);
        list = rest.trim_ascii_start();
        let is_whole = matches!(list, [] | [b',', ..]);
        is_whole.then_some((strong.is_some(), tag))
    })
}

/// Read one range of a file. Anything else than one range is the whole file, which RFC 9110
/// allows for each of them.
fn read_range(text: &str, length: u64) -> Part {
    let one = |text: &str| -> Option<Part> {
        let (unit, range) = text.split_once('=')?;
        if !unit.trim().eq_ignore_ascii_case("bytes") || length == 0 {
            return None;
        }
        let (first, last) = range.trim().split_once('-')?;
        if first.is_empty() {
            // The last bytes, as many as this.
            let count = number(last)?.min(length);
            return Some(match count {
                0 => Part::OutOfRange,
                _ => Part::Some(length - count..length),
            });
        }
        let first = number(first)?;
        let last = if last.is_empty() {
            u64::MAX
        } else {
            number(last)?
        };
        if last < first {
            return None;
        }
        Some(if first >= length {
            Part::OutOfRange
        } else {
            Part::Some(first..last.saturating_add(1).min(length))
        })
    };
    one(text).unwrap_or(Part::Whole)
}

/// Read digits only. A number that does not fit is larger than every file.
fn number(text: &str) -> Option<u64> {
    let is_number = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then(|| text.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use http::Method;
    use http::header::CACHE_CONTROL;

    use super::*;
    use crate::files::path;
    use crate::response::FOREVER;

    const FACTS: Facts = Facts {
        length: 1000,
        // Sun, 06 Nov 1994 08:49:37 GMT
        modified: Some(784_111_777),
        written: (784_111_777, 0),
        changed: (0x10, 0x20),
        id: (1, 2),
    };
    const TAG: &str = "\"fb058313e6201d48-10-20-3e8\"";
    const DATE: &str = "Sun, 06 Nov 1994 08:49:37 GMT";
    const EARLIER: &str = "Sun, 06 Nov 1994 08:49:36 GMT";
    const LATER: &str = "Sun, 06 Nov 1994 08:49:38 GMT";

    fn ask(method: &Method, headers: &[(HeaderName, &str)], facts: &Facts) -> Head {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(name, value.parse().unwrap());
        }
        let wanted = path::find("/a.css", false).unwrap();
        describe(&wanted, &Question::new(method, &map), facts)
    }

    fn get(headers: &[(HeaderName, &str)]) -> (u16, Range<u64>) {
        let head = ask(&Method::GET, headers, &FACTS);
        (head.status.as_u16(), head.bytes)
    }

    #[test]
    fn a_plain_question_gets_the_whole_file_with_its_facts() {
        let head = ask(&Method::GET, &[], &FACTS);
        assert_eq!((head.status.as_u16(), head.bytes), (200, 0..1000));
        for (name, value) in [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            (CONTENT_LENGTH, "1000"),
            (ETAG, TAG),
            (LAST_MODIFIED, DATE),
            (ACCEPT_RANGES, "bytes"),
        ] {
            assert_eq!(head.headers[&name], value, "{name}");
        }
        assert_eq!(head.headers.len(), 5, "{:?}", head.headers);
    }

    #[test]
    fn a_file_with_a_hash_is_kept_for_a_year() {
        let path = "/build/assets/app-BkX3f9aZ.js";
        let wanted = path::find(path, false).unwrap();
        let policy = crate::response::Headers {
            hsts: None,
            immutable: crate::response::immutable(
                &crate::config::Response::default(),
                &Method::GET,
                path,
                None,
            ),
            source: crate::response::Source::File,
        };
        for (tag, status) in [("\"x\"", 200), (TAG, 304)] {
            let mut headers = HeaderMap::new();
            headers.insert(IF_NONE_MATCH, tag.parse().unwrap());
            let question = Question::new(&Method::GET, &headers);
            let head = describe(&wanted, &question, &FACTS);
            assert_eq!(head.status.as_u16(), status);
            let mut answer = http::Response::new(());
            *answer.status_mut() = head.status;
            *answer.headers_mut() = head.headers;
            policy.apply(&mut answer);
            assert_eq!(answer.headers()[CACHE_CONTROL], FOREVER);
            assert_eq!(
                answer.headers()[http::header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
        }
    }

    #[test]
    fn head_has_the_headers_of_get_and_no_bytes() {
        let range = [(RANGE, "bytes=0-9")];
        for headers in [&[][..], &range] {
            let head = ask(&Method::HEAD, headers, &FACTS);
            assert_eq!((head.status.as_u16(), head.bytes), (200, 0..0));
            assert_eq!(head.headers[CONTENT_LENGTH], "1000");
        }
    }

    #[test]
    fn conditions_are_read_in_the_order_of_the_rfc() {
        let other = &TAG.replace("3e8", "3e9");
        let bare = TAG.trim_matches('"');
        let weak = &format!("W/{TAG}");
        let list = &format!("\"a\", {weak} ,\"b\"");
        let broken = &format!("\"a,{TAG}");
        let whole = (200, 0..1000);
        let (same, refused) = ((304, 0..0), (412, 0..0));
        let none = &IF_NONE_MATCH;
        for (headers, expected) in [
            (vec![(none, TAG)], &same),
            (vec![(none, weak)], &same),
            (vec![(none, list)], &same),
            (vec![(none, "*")], &same),
            (vec![(none, other), (none, TAG)], &same),
            (vec![(none, other)], &whole),
            (vec![(none, bare)], &whole),
            (vec![(none, "")], &whole),
            // Tags of somebody else, with everything in them that they may have.
            (vec![(none, broken)], &whole),
            (vec![(none, "\"old,*,version\"")], &whole),
            (vec![(none, "\"*\"")], &whole),
            (vec![(none, "\"a,b\", W/\"c, *\""), (none, weak)], &same),
            (vec![(none, "\"a\" \"b\""), (none, TAG)], &same),
            // `*` is no member of a list.
            (vec![(none, " * ")], &same),
            (vec![(none, "*, \"a\"")], &whole),
            (vec![(none, "\"a\", *")], &whole),
            (vec![(none, "*"), (none, "\"a\"")], &whole),
            (vec![(none, "W/*")], &whole),
            // The tag decides alone.
            (vec![(none, other), (&IF_MODIFIED_SINCE, DATE)], &whole),
            (vec![(&IF_MODIFIED_SINCE, DATE)], &same),
            (vec![(&IF_MODIFIED_SINCE, EARLIER)], &whole),
            // The copy is from a release that is not there any more.
            (vec![(&IF_MODIFIED_SINCE, LATER)], &whole),
            (vec![(&IF_MODIFIED_SINCE, "yesterday")], &whole),
            (
                vec![(&IF_MODIFIED_SINCE, DATE), (&IF_MODIFIED_SINCE, DATE)],
                &whole,
            ),
            (vec![(&IF_MATCH, TAG)], &whole),
            (vec![(&IF_MATCH, "*")], &whole),
            (vec![(&IF_MATCH, weak)], &refused),
            (vec![(&IF_MATCH, other)], &refused),
            (vec![(&IF_MATCH, "\"old,*,version\"")], &refused),
            (vec![(&IF_MATCH, "*, \"a\"")], &refused),
            (vec![(&IF_MATCH, "\"a,b\""), (&IF_MATCH, TAG)], &whole),
            (vec![(&IF_MATCH, other), (none, TAG)], &refused),
            (vec![(&IF_MATCH, TAG), (none, TAG)], &same),
            (vec![(&IF_UNMODIFIED_SINCE, EARLIER)], &refused),
            (vec![(&IF_UNMODIFIED_SINCE, DATE)], &whole),
            (vec![(&IF_UNMODIFIED_SINCE, LATER)], &whole),
            (vec![(&IF_UNMODIFIED_SINCE, "soon")], &whole),
            (
                vec![(&IF_MATCH, TAG), (&IF_UNMODIFIED_SINCE, EARLIER)],
                &whole,
            ),
            // Only the tag counts, whatever the date says.
            (
                vec![(&IF_MATCH, other), (&IF_UNMODIFIED_SINCE, LATER)],
                &refused,
            ),
            // A copy that is current needs no part of the file.
            (vec![(none, TAG), (&RANGE, "bytes=0-1")], &same),
        ] {
            let headers: Vec<_> = headers
                .into_iter()
                .map(|(name, value)| (name.clone(), value))
                .collect();
            assert_eq!(&get(&headers), expected, "{headers:?}");
        }
    }

    #[test]
    fn one_range_is_a_part_and_everything_else_the_whole_file() {
        let whole = (200, 0..1000);
        for (range, expected) in [
            ("bytes=0-0", (206, 0..1)),
            ("bytes=0-", (206, 0..1000)),
            ("bytes=10-19", (206, 10..20)),
            ("BYTES=10-19", (206, 10..20)),
            ("bytes=999-", (206, 999..1000)),
            ("bytes=990-5000", (206, 990..1000)),
            ("bytes=-1", (206, 999..1000)),
            ("bytes=-5000", (206, 0..1000)),
            ("bytes=5-18446744073709551615", (206, 5..1000)),
            ("bytes=5-99999999999999999999999", (206, 5..1000)),
            ("bytes=1000-", (416, 0..0)),
            ("bytes=99999999999999999999999-", (416, 0..0)),
            ("bytes=-0", (416, 0..0)),
            ("bytes=0-1,5-6", whole.clone()),
            ("bytes=9-1", whole.clone()),
            ("bytes=-", whole.clone()),
            ("bytes=", whole.clone()),
            ("bytes", whole.clone()),
            ("bytes=+1-2", whole.clone()),
            ("bytes=1-2-3", whole.clone()),
            ("bytes=a-b", whole.clone()),
            ("items=0-1", whole.clone()),
            ("", whole.clone()),
        ] {
            assert_eq!(get(&[(RANGE, range)]), expected, "{range}");
        }
        assert_eq!(get(&[(RANGE, "bytes=0-1"), (RANGE, "bytes=0-1")]), whole);

        let head = ask(&Method::GET, &[(RANGE, "bytes=10-19")], &FACTS);
        assert_eq!(head.headers[CONTENT_RANGE], "bytes 10-19/1000");
        assert_eq!(head.headers[CONTENT_LENGTH], "10");
        let head = ask(&Method::GET, &[(RANGE, "bytes=1000-")], &FACTS);
        assert_eq!(head.headers[CONTENT_RANGE], "bytes */1000");
        // Nothing can be cut out of an empty file.
        let empty = Facts { length: 0, ..FACTS };
        let head = ask(&Method::GET, &[(RANGE, "bytes=0-")], &empty);
        assert_eq!((head.status.as_u16(), head.bytes), (200, 0..0));
    }

    #[test]
    fn a_range_keeps_the_vary_of_the_whole_file() {
        use crate::compression::Offer;
        use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, VARY};

        for (length, varies) in [(511, false), (512, true), (1000, true)] {
            let facts = Facts { length, ..FACTS };
            for accept in ["gzip", "identity", "*;q=0"] {
                let request = http::Request::get("/a.css").header(ACCEPT_ENCODING, accept);
                let request = request.header(RANGE, "bytes=0-0").body(()).unwrap();
                let offer = Offer::file(&request.into_parts().0, false).unwrap();
                let mut head = ask(&Method::GET, &[(RANGE, "bytes=0-0")], &facts);
                let whole = ask(&Method::GET, &[], &facts);
                assert!(offer.prepare_file(&mut head).is_none());
                assert_eq!((head.status.as_u16(), head.bytes), (206, 0..1));
                assert_eq!(head.headers[CONTENT_LENGTH], "1");
                assert!(!head.headers.contains_key(CONTENT_ENCODING));
                for name in [ETAG, LAST_MODIFIED, CONTENT_TYPE] {
                    assert_eq!(head.headers[&name], whole.headers[&name]);
                }
                let vary = head.headers.get(VARY).map(HeaderValue::as_bytes);
                assert_eq!(vary, varies.then_some(&b"Accept-Encoding"[..]), "{length}");
            }
        }
    }

    #[test]
    fn a_part_of_another_version_is_never_sent() {
        let range = (RANGE, "bytes=0-9");
        for (version, expected) in [
            (TAG, (206, 0..10)),
            ("\"other\"", (200, 0..1000)),
            (&format!("W/{TAG}"), (200, 0..1000)),
            (DATE, (200, 0..1000)),
        ] {
            let headers = [range.clone(), (IF_RANGE, version)];
            assert_eq!(get(&headers), expected, "{version}");
        }
    }

    /// The same length, and written in the same step of the clock.
    #[test]
    fn files_of_two_releases_never_have_the_same_tag() {
        for id in [(1, 3), (2, 2), (2, 1)] {
            let next = Facts { id, ..FACTS };
            let head = ask(&Method::GET, &[(IF_NONE_MATCH, TAG)], &next);
            assert_eq!((head.status.as_u16(), head.bytes), (200, 0..1000));
            let part = [(RANGE, "bytes=5-"), (IF_RANGE, TAG)];
            let head = ask(&Method::GET, &part, &next);
            assert_eq!((head.status.as_u16(), head.bytes), (200, 0..1000));
        }
    }

    #[test]
    fn revalidation_accepts_all_three_http_dates_and_omits_the_length() {
        for date in [
            DATE,
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            for method in [Method::GET, Method::HEAD] {
                let head = ask(&method, &[(IF_MODIFIED_SINCE, date)], &FACTS);
                assert_eq!((head.status.as_u16(), head.bytes), (304, 0..0), "{date}");
                assert_eq!(head.headers[LAST_MODIFIED], DATE);
                assert_eq!(head.headers[ETAG], TAG);
                for name in [CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE] {
                    assert!(!head.headers.contains_key(name));
                }
            }
        }
    }

    #[test]
    fn a_matching_tag_on_head_needs_no_file_bytes() {
        for tag in [TAG, "*", &format!("W/{TAG}")] {
            let headers = [(IF_NONE_MATCH, tag), (RANGE, "bytes=0-1")];
            let head = ask(&Method::HEAD, &headers, &FACTS);
            assert_eq!((head.status.as_u16(), head.bytes), (304, 0..0));
            assert_eq!(head.headers[ETAG], TAG);
            assert!(!head.headers.contains_key(CONTENT_LENGTH));
        }
    }

    #[test]
    fn preconditions_precede_even_an_unsatisfiable_range() {
        let range = (RANGE, "bytes=1000-");
        for (condition, expected) in [
            ((IF_MATCH, "W/\"other\""), 412),
            ((IF_UNMODIFIED_SINCE, EARLIER), 412),
            ((IF_NONE_MATCH, "*"), 304),
            ((IF_MODIFIED_SINCE, DATE), 304),
            ((IF_RANGE, DATE), 200),
            ((IF_RANGE, TAG), 416),
        ] {
            assert_eq!(get(&[condition, range.clone()]).0, expected);
        }
        assert_eq!(get(&[(IF_RANGE, TAG)]), (200, 0..1000));
        let repeated = [
            (IF_UNMODIFIED_SINCE, EARLIER),
            (IF_UNMODIFIED_SINCE, EARLIER),
        ];
        assert_eq!(get(&repeated), (200, 0..1000));
        let unknown = Facts {
            modified: None,
            ..FACTS
        };
        let head = ask(&Method::GET, &[(IF_UNMODIFIED_SINCE, EARLIER)], &unknown);
        assert_eq!(head.status, StatusCode::OK);
    }

    #[test]
    fn a_date_that_cannot_be_right_is_left_out() {
        for modified in [None, Some(u64::MAX)] {
            let facts = Facts { modified, ..FACTS };
            let head = ask(&Method::GET, &[(IF_MODIFIED_SINCE, DATE)], &facts);
            assert_eq!(head.status.as_u16(), 200);
            assert!(!head.headers.contains_key(LAST_MODIFIED));
        }
    }
}
