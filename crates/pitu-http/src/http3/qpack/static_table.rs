//! The entries that every connection has. See RFC 9204, appendix A.
//!
//! HTTP/2 has a table of its own, with other entries in another order.

use std::cmp::Ordering;

/// The entry with this index, which counts from 0.
pub fn get(index: u64) -> Option<(&'static [u8], &'static [u8])> {
    let (name, value) = ENTRIES.get(usize::try_from(index).ok()?)?;
    Some((name.as_bytes(), value.as_bytes()))
}

/// The index of an entry with this name, and whether it has the value too.
pub fn find(name: &[u8], value: &[u8]) -> Option<(u64, bool)> {
    let entry = |place: usize| {
        let index = SORTED.get(place)?;
        let (name, value) = ENTRIES[usize::from(*index)];
        Some((u64::from(*index), name.as_bytes(), value.as_bytes()))
    };
    let place = SORTED.partition_point(|&index| {
        let (other, with) = ENTRIES[usize::from(index)];
        (other.as_bytes(), with.as_bytes()) < (name, value)
    });
    match entry(place) {
        Some((index, other, with)) if other == name => Some((index, with == value)),
        // All entries with this name have a smaller value.
        _ => entry(place.checked_sub(1)?)
            .filter(|&(_, other, _)| other == name)
            .map(|(index, ..)| (index, false)),
    }
}

/// The indexes in the order of name and value.
static SORTED: [u8; ENTRIES.len()] = {
    let mut sorted = [0; ENTRIES.len()];
    let mut count = 0;
    while count < ENTRIES.len() {
        let mut place = count;
        while place > 0 && is_before(count, sorted[place - 1] as usize) {
            sorted[place] = sorted[place - 1];
            place -= 1;
        }
        #[allow(clippy::cast_possible_truncation, reason = "there are 99 entries")]
        let index = count as u8;
        sorted[place] = index;
        count += 1;
    }
    sorted
};

const fn is_before(one: usize, other: usize) -> bool {
    match compare(ENTRIES[one].0, ENTRIES[other].0) {
        Ordering::Less => true,
        Ordering::Equal => matches!(compare(ENTRIES[one].1, ENTRIES[other].1), Ordering::Less),
        Ordering::Greater => false,
    }
}

const fn compare(one: &str, other: &str) -> Ordering {
    let (one, other) = (one.as_bytes(), other.as_bytes());
    let mut at = 0;
    while at < one.len() && at < other.len() {
        if one[at] != other[at] {
            return if one[at] < other[at] {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        at += 1;
    }
    if one.len() < other.len() {
        Ordering::Less
    } else if one.len() == other.len() {
        Ordering::Equal
    } else {
        Ordering::Greater
    }
}

const ENTRIES: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_found() {
        for index in 0..99 {
            let (name, value) = get(index).unwrap();
            assert_eq!(find(name, value), Some((index, true)));
            for other in [&b""[..], b"!", b"other", b"~"] {
                let (found, has_value) = find(name, other).unwrap();
                assert_eq!(get(found).unwrap().0, name);
                assert_eq!(has_value, get(found).unwrap().1 == other);
            }
        }
        assert_eq!(get(99), None);
        assert_eq!(get(u64::MAX), None);
        for name in [
            &b""[..],
            b"a",
            b"x-frame-option",
            b"x-frame-optionss",
            b"zz",
        ] {
            assert_eq!(find(name, b""), None);
        }
    }
}
