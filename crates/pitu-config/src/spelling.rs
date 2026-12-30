//! Spelling corrections for configuration keys and command line options.

/// After the first difference, only one missing, extra, wrong or swapped letter fits.
pub fn one_edit(left: &[u8], right: &[u8]) -> bool {
    let common = left.iter().zip(right).take_while(|(a, b)| a == b).count();
    let (left, right) = (&left[common..], &right[common..]);
    match (left, right) {
        ([_, rest @ ..], _) if left.len() > right.len() => rest == right,
        (_, [_, tail @ ..]) if left.len() < right.len() => left == tail,
        ([a, b, rest @ ..], [c, d, tail @ ..]) if a == d && b == c => rest == tail,
        ([_, rest @ ..], [_, tail @ ..]) => rest == tail,
        _ => false,
    }
}

pub(crate) fn nearest(key: &str, allowed: &'static [&'static str]) -> Option<&'static str> {
    if !key.is_ascii() || key.len() > 64 {
        return None;
    }
    let folded = key.to_ascii_lowercase().replace('-', "_");
    let together = folded.replace('_', "");
    let mut same = allowed
        .iter()
        .filter(|name| name.replace('_', "") == together);
    if let Some(&name) = same.next() {
        return Some(name);
    }
    let mut close = allowed.iter().copied().filter(|name| {
        // One shared letter is too little evidence for a two-letter key.
        name.len() > 2
            && (one_edit(folded.as_bytes(), name.as_bytes())
                || plural(&folded, name)
                || plural(name, &folded))
    });
    let only = close.next()?;
    close.next().is_none().then_some(only)
}

// A final s alone is already one edit.
fn plural(singular: &str, plural: &str) -> bool {
    (singular.ends_with('s') && plural.strip_suffix("es") == Some(singular))
        || singular
            .strip_suffix('y')
            .is_some_and(|stem| plural.strip_suffix("ies") == Some(stem))
}
