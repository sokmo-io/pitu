//! One spelling for path rules, independent of the HTTP engine and the file system.

mod sensitive;

use std::borrow::Cow;

const PROGRAM: &[u8] = b"/index.php";

pub(super) fn check(path: &str) -> Result<(), &'static str> {
    if path.contains(['?', '#']) || normal(path.as_bytes()).as_deref() != Some(path.as_bytes()) {
        return Err(
            "write the path in normal form, starting with / and without a query or fragment.",
        );
    }
    Ok(())
}

/// Compare only the path, without the query. Escapes can represent arbitrary bytes.
/// A broken escape, zero byte or dot segment has no normal form.
pub fn normal(path: &[u8]) -> Option<Cow<'_, [u8]>> {
    path.strip_prefix(b"/")?;
    let rewrite = (path.len() > 1 && path.ends_with(b"/"))
        || path
            .windows(2)
            .any(|pair| matches!(pair, b"//" | [_, b'%' | b'\\']));
    let path = if rewrite {
        Cow::Owned(decode(path, None)?)
    } else {
        Cow::Borrowed(path)
    };
    if path.contains(&0)
        || path
            .split(|&b| b == b'/')
            .any(|part| matches!(part, b"." | b".."))
    {
        return None;
    }
    Some(path)
}

/// Every path that an application may take this one for, each in normal form, and first the normal form itself.
/// `None` when it has none.
pub fn readings(path: &[u8]) -> Option<Vec<Cow<'_, [u8]>>> {
    let mut readings = vec![normal(path)?];
    if let Some(rests) = behind_host(path) {
        for rest in rests {
            readings.push(if rest.starts_with(b"/") {
                normal(rest)?
            } else {
                Cow::Owned(normal(&[b"/", &rest[1..]].concat())?.into_owned())
            });
        }
    }
    for index in 0..readings.len() {
        if let Some(rest) = behind_program(&readings[index]).map(Cow::into_owned) {
            readings.push(Cow::Owned(rest));
        }
    }
    Some(readings)
}

// A URL parser takes the first name in //name/path for a host.
// Browsers and Node.js end the host at a backslash too, and PHP does not.
fn behind_host(path: &[u8]) -> Option<[&[u8]; 2]> {
    let slash = |byte: &u8| matches!(byte, b'/' | b'\\');
    if !path.get(1).is_some_and(slash) {
        return None;
    }
    let host = &path[path.iter().position(|b| !slash(b)).unwrap_or(path.len())..];
    Some(
        [
            host.iter().position(|&b| b == b'/'),
            host.iter().position(slash),
        ]
        .map(|end| end.map_or(&b"/"[..], |end| &host[end..])),
    )
}

/// What a PHP framework takes for the path when it starts with the program that runs. Symfony, and so
/// Laravel, reads `/index.php/internal` as `/internal`.
fn behind_program(path: &[u8]) -> Option<Cow<'_, [u8]>> {
    let rest = path.strip_prefix(PROGRAM)?;
    Some(if rest.starts_with(b"/") {
        Cow::Borrowed(rest)
    } else {
        // To be safe, for a program that cuts the name off without looking for a slash.
        Cow::Owned([b"/", rest].concat())
    })
}

fn escape(bytes: &[u8]) -> Option<u8> {
    let [high, low, ..] = bytes else { return None };
    let digit = |byte: u8| char::from(byte).to_digit(16);
    u8::try_from(digit(*high)? * 16 + digit(*low)?).ok()
}

fn decode(path: &[u8], broken: Option<u8>) -> Option<Vec<u8>> {
    let mut result = Vec::with_capacity(path.len());
    let mut bytes = path.iter();
    while let Some(&byte) = bytes.next() {
        let byte = if byte != b'%' {
            byte
        } else if let Some(value) = escape(bytes.as_slice()) {
            bytes.nth(1);
            value
        } else {
            broken?
        };
        if matches!(byte, b'/' | b'\\') {
            if result.last() != Some(&b'/') {
                result.push(b'/');
            }
        } else {
            result.push(byte);
        }
    }
    if result.len() > 1 && result.last() == Some(&b'/') {
        result.pop();
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_paths_are_borrowed() {
        for path in [
            "/",
            "/a",
            "/a/b",
            "/.well-known/t",
            "/a..b",
            "/.../é",
            &format!("/{}", "a".repeat(256 * 1024)),
        ] {
            assert!(
                matches!(normal(path.as_bytes()), Some(Cow::Borrowed(bytes)) if bytes == path.as_bytes())
            );
        }
    }

    #[test]
    fn one_decode_before_comparing_segments() {
        for (path, expected) in [
            ("///", "/"),
            ("/a//b///", "/a/b"),
            ("/a%2Fb%2f", "/a/b"),
            (r"/a\b%5C%5c/c", "/a/b/c"),
            ("/%2eenv", "/.env"),
            ("/%252f%255C%252E%2500", "/%2f%5C%2E%00"),
            ("/%25", "/%"),
            ("/%C3%A9", "/é"),
            ("/a%3Fb", "/a?b"),
        ] {
            assert_eq!(
                normal(path.as_bytes()).as_deref(),
                Some(expected.as_bytes()),
                "{path}"
            );
        }
        assert_eq!(normal(b"/%FF").as_deref(), Some(&b"/\xff"[..]));
        assert_eq!(
            normal("/%2F".repeat(65536).as_bytes()).as_deref(),
            Some(&b"/"[..])
        );
    }

    #[test]
    fn the_program_in_front_is_no_part_of_the_path() {
        for (path, expected) in [
            ("/index.php", Some("/")),
            ("/index.php/a/b", Some("/a/b")),
            ("/index.phpa", Some("/a")),
            ("/index.php/index.php/a", Some("/index.php/a")),
            ("/a/index.php/b", None),
            ("/INDEX.PHP/a", None),
            ("/a", None),
        ] {
            assert_eq!(
                behind_program(path.as_bytes()).as_deref(),
                expected.map(str::as_bytes),
                "{path}"
            );
        }
    }

    #[test]
    fn a_host_in_front_is_no_part_of_the_path() {
        for (path, expected) in [
            ("/a/b", &["/a/b"][..]),
            ("/a//x/b", &["/a/x/b"]),
            ("//x/a", &["/x/a", "/a", "/a"]),
            (r"/\x/a", &["/x/a", "/a", "/a"]),
            (r"//x\y/a", &["/x/y/a", "/a", "/y/a"]),
            ("//x%2Fy/a", &["/x/y/a", "/a", "/a"]),
            ("///", &["/", "/", "/"]),
            ("//x", &["/x", "/", "/"]),
            (
                "//x/index.php/a",
                &["/x/index.php/a", "/index.php/a", "/index.php/a", "/a", "/a"],
            ),
        ] {
            let expected: Vec<_> = expected.iter().map(|path| path.as_bytes()).collect();
            assert_eq!(readings(path.as_bytes()).unwrap(), expected, "{path}");
        }
        assert!(readings(b"//x/../a").is_none());
    }

    #[test]
    fn bad_escapes_zero_and_dot_segments_are_refused() {
        for path in [
            "/%",
            "/%2",
            "/%0x",
            "/%g0",
            "/%%61",
            "/%00",
            "/a\0",
            "/.",
            "/..",
            "/a/../b",
            "/%2E",
            "/a/.%2e/",
            "/%2e%2E%2f",
            r"/a\..\b",
            "/a%5c.%2Fb",
            &format!("/{}%", "x".repeat(256 * 1024)),
        ] {
            assert!(normal(path.as_bytes()).is_none(), "{path}");
        }
    }
}
