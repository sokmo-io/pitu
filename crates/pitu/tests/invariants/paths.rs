//! Escaping a byte cannot change the segments a block protects.

use pitu::config::{PathRule, paths::normal, paths::readings};

pub fn check_path(input: &[u8]) {
    let all = readings(input);
    assert_eq!(all.as_ref().map(|all| &all[0]), normal(input).as_ref());
    for path in all.iter().flatten() {
        assert!(path.starts_with(b"/") && path.len() <= input.len());
        assert!(!path.contains(&b'\\') && !path.windows(2).any(|pair| pair == b"//"));
    }
    if let Some(path) = normal(input) {
        assert!(path.len() <= input.len());
        assert!(path.starts_with(b"/"));
        assert!(!path.contains(&0) && !path.contains(&b'\\'));
        if path != &b"/"[..] {
            for part in path[1..].split(|&b| b == b'/') {
                assert!(!matches!(part, b"" | b"." | b".."));
            }
        }
        let prefix = PathRule::Prefix("/a".into());
        let exact = PathRule::Exact("/a".into());
        assert_eq!(
            prefix.blocks(&path),
            path == &b"/a"[..] || path.starts_with(b"/a/")
        );
        assert_eq!(exact.blocks(&path), path == &b"/a"[..]);
    }

    // Start with decoded bytes, including literal percent signs. Quoting them all
    // must give exactly the same names, or the same refusal for a forbidden name.
    let mut escaped = vec![b'/'];
    let hex = b"0123456789ABCDEF";
    for &byte in input {
        escaped.extend([
            b'%',
            hex[usize::from(byte >> 4)],
            hex[usize::from(byte & 15)],
        ]);
    }
    let parts = input
        .split(|b| matches!(b, b'/' | b'\\'))
        .filter(|part| !part.is_empty());
    let actual = normal(&escaped);
    if input.contains(&0) || parts.clone().any(|part| matches!(part, b"." | b"..")) {
        assert!(actual.is_none());
    } else {
        let path = actual.unwrap();
        assert!(path.starts_with(b"/"));
        assert!(
            path[1..]
                .split(|&b| b == b'/')
                .filter(|part| !part.is_empty())
                .eq(parts)
        );
    }
}
