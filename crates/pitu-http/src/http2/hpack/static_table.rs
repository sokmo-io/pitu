//! The entries that every connection starts with. See RFC 7541, appendix A.
//!
//! HTTP/3 has a table of its own, with other entries in another order.

/// The entry with this index, which counts from 1.
pub fn get(index: usize) -> Option<(&'static [u8], &'static [u8])> {
    let (name, value) = ENTRIES.get(index.checked_sub(1)?)?;
    Some((name.as_bytes(), value.as_bytes()))
}

/// The index of an entry with this name, and whether it has the value too.
pub fn find(name: &[u8], value: &[u8]) -> Option<(usize, bool)> {
    let mut slot = slot(name);
    let first = loop {
        let index = usize::from(FIRST[slot]);
        if get(index)?.0 == name {
            break index;
        }
        slot = (slot + 1) % FIRST.len();
    };
    let same = ENTRIES[first - 1..].iter();
    let mut same = same.take_while(|(other, _)| other.as_bytes() == name);
    let with_value = same.position(|(_, other)| other.as_bytes() == value);
    Some(with_value.map_or((first, false), |after| (first + after, true)))
}

/// The first entry of each name, at the slot of the name or the next free one after
/// it. Zero is free.
const FIRST: [u8; 128] = {
    let mut first = [0; 128];
    let mut index = 0;
    while index < ENTRIES.len() {
        let name = ENTRIES[index].0.as_bytes();
        let mut slot = slot(name);
        while first[slot] != 0 && !is_same(ENTRIES[first[slot] as usize - 1].0.as_bytes(), name) {
            slot = (slot + 1) % first.len();
        }
        index += 1;
        if first[slot] == 0 {
            #[allow(clippy::cast_possible_truncation, reason = "there are 61 entries")]
            let number = index as u8;
            first[slot] = number;
        }
    }
    first
};

const fn slot(name: &[u8]) -> usize {
    if name.is_empty() {
        return 0;
    }
    let (first, middle) = (name[0] as usize, name[name.len() / 2] as usize);
    (name.len() * 7 + first * 3 + middle * 31 + name[name.len() - 1] as usize) % 128
}

const fn is_same(one: &[u8], other: &[u8]) -> bool {
    let mut at = 0;
    while at < one.len() && at < other.len() && one[at] == other[at] {
        at += 1;
    }
    at == one.len() && at == other.len()
}

/// The number of entries. The dynamic table starts after them.
pub const COUNT: usize = ENTRIES.len();

const ENTRIES: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];
