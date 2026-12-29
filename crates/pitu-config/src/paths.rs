//! One spelling for path rules, independent of the HTTP engine and the file system.

use std::borrow::Cow;

/// Compare only the path, without the query. Escapes can represent arbitrary bytes.
/// A broken escape, zero byte or dot segment has no normal form.
pub fn normal(path: &[u8]) -> Option<Cow<'_, [u8]>> {
    path.strip_prefix(b"/")?;
    let rewrite = (path.len() > 1 && path.ends_with(b"/"))
        || path
            .windows(2)
            .any(|pair| matches!(pair, b"//" | [_, b'%' | b'\\']));
    let path = if rewrite {
        Cow::Owned(decode(path)?)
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

/// What a PHP framework takes for the path when it starts with the only program that runs. Symfony, and so
/// Laravel, reads `/index.php/internal` as `/internal`.
pub fn behind_program(path: &[u8]) -> Option<Cow<'_, [u8]>> {
    let rest = path.strip_prefix(b"/index.php")?;
    Some(if rest.starts_with(b"/") {
        Cow::Borrowed(rest)
    } else {
        // Older versions also cut the name off without a slash behind it.
        Cow::Owned([b"/", rest].concat())
    })
}

fn decode(path: &[u8]) -> Option<Vec<u8>> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let mut result = Vec::with_capacity(path.len());
    let mut bytes = path.iter().copied();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let (high, low) = (digit(bytes.next()?)?, digit(bytes.next()?)?);
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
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
