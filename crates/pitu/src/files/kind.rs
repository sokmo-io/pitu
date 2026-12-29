//! What the name of a file says about it.

/// So many signs a hash has at least. Vite writes exactly these.
const HASH: usize = 8;

/// Endings and their types, in the order of the endings.
const TYPES: &[(&str, &str)] = &[
    ("7z", "application/x-7z-compressed"),
    ("aac", "audio/aac"),
    ("apng", "image/apng"),
    ("atom", "application/atom+xml"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("br", "application/x-brotli"),
    ("css", "text/css; charset=utf-8"),
    ("csv", "text/csv; charset=utf-8"),
    ("doc", "application/msword"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("eot", "application/vnd.ms-fontobject"),
    ("epub", "application/epub+zip"),
    ("flac", "audio/flac"),
    ("gif", "image/gif"),
    ("gz", "application/gzip"),
    ("htm", "text/html; charset=utf-8"),
    ("html", "text/html; charset=utf-8"),
    ("ico", "image/x-icon"),
    ("ics", "text/calendar; charset=utf-8"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("js", "text/javascript; charset=utf-8"),
    ("json", "application/json"),
    ("jsonld", "application/ld+json"),
    ("jxl", "image/jxl"),
    ("m4a", "audio/mp4"),
    ("m4v", "video/mp4"),
    ("map", "application/json"),
    ("md", "text/markdown; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("oga", "audio/ogg"),
    ("ogg", "audio/ogg"),
    ("ogv", "video/ogg"),
    ("opus", "audio/ogg"),
    ("otf", "font/otf"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("ppt", "application/vnd.ms-powerpoint"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("rss", "application/rss+xml"),
    ("svg", "image/svg+xml"),
    ("tar", "application/x-tar"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("ttf", "font/ttf"),
    ("txt", "text/plain; charset=utf-8"),
    ("vtt", "text/vtt; charset=utf-8"),
    ("wasm", "application/wasm"),
    ("wav", "audio/wav"),
    ("webm", "video/webm"),
    ("webmanifest", "application/manifest+json"),
    ("webp", "image/webp"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("xml", "text/xml; charset=utf-8"),
    ("xsl", "text/xml; charset=utf-8"),
    ("zip", "application/zip"),
    ("zst", "application/zstd"),
];

/// What follows the last dot of a name.
pub(super) fn ending(name: &[u8]) -> Option<&[u8]> {
    let dot = name.iter().rposition(|&byte| byte == b'.')?;
    Some(&name[dot + 1..]).filter(|ending| !ending.is_empty())
}

/// The value of `Content-Type`. A file that nobody knows is only a row of bytes, so a browser
/// saves it.
pub fn media_type(name: &[u8]) -> &'static str {
    let known = ending(name)
        .and_then(|ending| std::str::from_utf8(ending).ok())
        .map(str::to_ascii_lowercase)
        .and_then(|ending| {
            let place = TYPES.binary_search_by(|(known, _)| (*known).cmp(ending.as_str()));
            TYPES.get(place.ok()?)
        });
    known.map_or("application/octet-stream", |(_, kind)| kind)
}

/// Whether PHP could run it, or an editor could have saved a copy of such a file. Its text can
/// hold passwords, so nobody gets it.
pub(super) fn is_php(name: &[u8]) -> bool {
    let has = |part: &[u8]| {
        let mut places = name.windows(part.len());
        places.any(|place| place.eq_ignore_ascii_case(part))
    };
    // The last one is the beginning of `.phtml` too.
    has(b".php") || has(b".phar") || has(b".pht")
}

/// Whether the normal path lies below a configured prefix and ends in a hashed name.
/// The same rule covers public files and answers from an application or PHP.
///
/// A name with an ordinary word behind the last hyphen, such as `date-calendar.js`, has none.
/// So a hash without a capital letter and without a digit is not found, which is rare and
/// only means that a browser asks again.
pub(crate) fn is_hashed(path: &[u8], prefixes: &[impl AsRef<str>]) -> bool {
    let path = path.strip_prefix(b"/").unwrap_or(path);
    let under = |prefix: &str| {
        let prefix = prefix.strip_prefix('/').unwrap_or(prefix);
        prefix.is_empty()
            || path
                .strip_prefix(prefix.as_bytes())
                .is_some_and(|rest| rest.starts_with(b"/"))
    };
    if !prefixes.iter().any(|prefix| under(prefix.as_ref())) {
        return false;
    }
    // The build can write folders of its own there.
    let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
    let Some(dot) = name.iter().position(|&byte| byte == b'.') else {
        return false;
    };
    // `app-BkX3f9aZ.js.map` has the hash in front of the first dot, and
    // `app.3f9ab12c44.js` behind it.
    let (stem, rest) = name.split_at(dot);
    let second = rest[1..].split(|&byte| byte == b'.').next();
    let has_more = rest[1..].contains(&b'.');
    ends_with_hash(stem) || second.is_some_and(|part| has_more && is_hash(part))
}

fn is_hash(text: &[u8]) -> bool {
    text.len() >= HASH
        && text
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && text
            .iter()
            .any(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
}

/// Whether a hash stands behind a hyphen at the end. The hash of Vite can have hyphens itself,
/// so its length finds it.
fn ends_with_hash(stem: &[u8]) -> bool {
    let of_vite = stem.len().checked_sub(HASH + 1);
    let of_vite = of_vite.filter(|&hyphen| stem[hyphen] == b'-');
    if of_vite.is_some_and(|hyphen| is_hash(&stem[hyphen + 1..])) {
        return true;
    }
    let hyphen = stem.iter().rposition(|&byte| byte == b'-');
    hyphen.is_some_and(|hyphen| is_hash(&stem[hyphen + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_types_are_in_order_so_that_each_is_found() {
        assert!(TYPES.is_sorted_by(|(one, _), (next, _)| one < next));
        for (ending, kind) in TYPES {
            assert_eq!(media_type(format!("a.{ending}").as_bytes()), *kind);
            let large = ending.to_ascii_uppercase();
            assert_eq!(media_type(format!("a.b.{large}").as_bytes()), *kind);
        }
    }

    #[test]
    fn an_unknown_name_is_a_row_of_bytes() {
        for name in ["a", "a.", "a.unknown", "css", "a.css ", ".css.x"] {
            let kind = media_type(name.as_bytes());
            assert_eq!(kind, "application/octet-stream", "{name}");
        }
        assert_eq!(media_type(b"a.\xff"), "application/octet-stream");
    }

    #[test]
    fn a_hash_is_told_from_a_word() {
        let is_hashed = |path: &[u8]| super::is_hashed(path, &[crate::config::Response::ASSETS]);
        for (name, expected) in [
            ("app-BkX3f9aZ.js", true),
            ("app-BkX3f9aZ.js.map", true),
            // The hash has hyphens and underscores.
            ("app-B-X3_9aZ.js", true),
            ("app--kX3f9aZ.js", true),
            ("my-page-4sz9Tq_1.css", true),
            ("sub/app-BkX3f9aZ.js", true),
            // Longer ones of other tools.
            ("app-3f9ab12c44de.js", true),
            ("app.3f9ab12c44de.js", true),
            ("app.js", false),
            ("app.min.js", false),
            ("date-calendar.js", false),
            ("date-calendars.js", false),
            ("inter-latin-400-normal.woff2", false),
            ("app-Bk3.js", false),
            ("BkX3f9aZ.js", false),
            ("app-BkX3f9aZ", false),
            ("app.BkX3f9aZ", false),
        ] {
            let path = format!("build/assets/{name}");
            assert_eq!(is_hashed(path.as_bytes()), expected, "{name}");
            let path = format!("assets/{name}");
            assert!(!is_hashed(path.as_bytes()), "{path}");
        }
    }

    #[test]
    fn code_is_known_by_its_name() {
        for name in ["a.php", "a.PHP7", "a.php.bak", "a.phtml", "a.phar", "a.pht"] {
            assert!(is_php(name.as_bytes()), "{name}");
        }
        for name in [
            "php.txt",
            "a.ph",
            "aphp.css",
            "a.p.hp",
            "photo.png",
            "a.phone",
        ] {
            assert!(!is_php(name.as_bytes()), "{name}");
        }
    }
}
