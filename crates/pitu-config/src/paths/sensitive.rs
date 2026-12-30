//! The built-in block list in RFC 0004. Only this comparison ignores ASCII case.

use super::{PROGRAM, behind_host, decode, escape, normal};
use crate::Site;

impl Site {
    // A rule can match after the application name has already been stripped.
    // Testing the reading itself avoids stripping it a second time.
    pub(crate) fn sensitive_reading(&self, path: &[u8], prefix: bool) -> bool {
        let path = path.strip_prefix(b"/").unwrap_or(path);
        self.sensitive_paths
            && if prefix {
                sensitive_subtree(path)
            } else {
                matches_list(path, self.php.is_some())
            }
    }

    /// Check the original path, reusing its normal form when other rules needed it.
    pub fn is_sensitive(&self, raw: &[u8], normalized: Option<&[u8]>) -> bool {
        if !self.sensitive_paths || raw.len() < b"/.hg".len() {
            return false;
        }
        let php = self.php.is_some();
        // A URL parser can split off the host before or after decoding.
        let host = matches!(raw.get(1), Some(b'/' | b'\\'))
            || matches!(raw.strip_prefix(b"/%").and_then(escape), Some(b'/' | b'\\'));
        let check = |path: &[u8]| listed(path, php);
        let full = |path: &[u8]| check(path) || (host && after_host(path).is_some_and(check));
        normalized.map_or_else(|| compare(raw, php, full), full)
            || behind_host(raw)
                .is_some_and(|paths| paths.into_iter().any(|p| compare(p, php, check)))
    }
}

fn after_host(path: &[u8]) -> Option<&[u8]> {
    let host = path.strip_prefix(b"/")?;
    Some(&host[host.iter().position(|&b| b == b'/')?..])
}

fn listed(path: &[u8], php: bool) -> bool {
    let check = |p: &[u8]| matches_list(p.strip_prefix(b"/").unwrap_or(p), php);
    // Some frameworks cut off the program even without a slash after it.
    check(path)
        || path
            .split_at_checked(PROGRAM.len())
            .is_some_and(|(name, rest)| name.eq_ignore_ascii_case(PROGRAM) && check(rest))
}

fn matches_list(path: &[u8], php: bool) -> bool {
    if !php
        && path
            .last_chunk::<4>()
            .is_some_and(|end| end.eq_ignore_ascii_case(b".php"))
    {
        return true;
    }
    if path.eq_ignore_ascii_case(b"composer.json") || path.eq_ignore_ascii_case(b"composer.lock") {
        return true;
    }
    sensitive_subtree(path)
}

fn sensitive_subtree(path: &[u8]) -> bool {
    if let Some((prefix, rest)) = path.split_at_checked(b"storage/logs".len()) {
        if prefix.eq_ignore_ascii_case(b"storage/logs")
            && (rest.is_empty() || rest.starts_with(b"/"))
        {
            return true;
        }
    }
    path.split(|&b| b == b'/').any(|name| {
        name.starts_with(b".")
            && (name.eq_ignore_ascii_case(b".env")
                || name
                    .first_chunk::<5>()
                    .is_some_and(|start| start.eq_ignore_ascii_case(b".env."))
                || name.eq_ignore_ascii_case(b".git")
                || name.eq_ignore_ascii_case(b".svn")
                || name.eq_ignore_ascii_case(b".hg")
                || name.eq_ignore_ascii_case(b".DS_Store"))
    })
}

// Without explicit rules an invalid path still belongs to the application. A broken
// escape stays literal so it cannot swallow the next escape or a separator.
fn compare(raw: &[u8], php: bool, check: impl Fn(&[u8]) -> bool) -> bool {
    // A single trailing slash need not turn a borrowed path into a copy.
    let path = raw.strip_suffix(b"/").unwrap_or(raw);
    if let Some(path) = normal(path) {
        return check(&path);
    }
    let Some(mut path) = decode(raw, Some(b'%')) else {
        return true;
    };
    if let Some(end) = path.iter().position(|&b| b == 0) {
        if with_dots(&path[..end], php, &check) {
            return true;
        }
        path.retain(|&b| b != 0);
    }
    with_dots(&path, php, &check)
}

// Compare both before and after resolving dot segments. Neither spelling
// replaces the request target or takes part in choosing a destination.
fn with_dots(path: &[u8], php: bool, check: &impl Fn(&[u8]) -> bool) -> bool {
    if check(path) || in_any_order(path, php) {
        return true;
    }
    let mut resolved = Vec::with_capacity(path.len());
    for name in path.split(|&b| b == b'/') {
        match name {
            b"" | b"." => {}
            b".." => {
                let end = resolved.iter().rposition(|&b| b == b'/').unwrap_or(0);
                resolved.truncate(end);
            }
            _ => {
                resolved.push(b'/');
                resolved.extend_from_slice(name);
            }
        }
    }
    check(&resolved)
}

// Applications disagree about what comes first: decoding, one slash for several, a slash for a
// backslash, or resolving the dot segments. Each order takes other names away and none adds one,
// so a path with dot segments is refused when the names that are left could be on the list.
fn in_any_order(path: &[u8], php: bool) -> bool {
    let names = || path.split(|&b| b == b'/');
    if !names().any(|name| matches!(name, b"." | b"..")) {
        return false;
    }
    let mut storage = false;
    names().any(|name| {
        let program = &PROGRAM[1..];
        let name = match name.split_at_checked(program.len()) {
            Some((start, rest)) if !rest.is_empty() && start.eq_ignore_ascii_case(program) => rest,
            _ => name,
        };
        let logs = storage && name.eq_ignore_ascii_case(b"logs");
        storage |= name.eq_ignore_ascii_case(b"storage");
        logs || matches_list(name, php)
    })
}
