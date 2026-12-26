//! What must hold for any request to a site with a public folder.

use http::StatusCode;
use http::header::{CONTENT_LENGTH, CONTENT_RANGE};
use http::request::Parts;
use pitu::files::answer::{Facts, head};
use pitu::files::path::Wanted;
use pitu::files::{Question, wanted};

/// Check which file a request is for, and the answer about one.
///
/// The first line is the size of the file and the second in which it changed. The others are
/// a request. Returns whether it can be for a file.
pub fn check_file(input: &[u8]) -> Option<bool> {
    let end = input.iter().position(|&byte| byte == b'\n')?;
    let facts = facts(std::str::from_utf8(&input[..end]).ok()?);
    let (request, ()) = super::read(&input[end + 1..])?.into_parts();
    let mut is_file = false;
    for has_storage in [false, true] {
        assert_eq!(wanted(&request, true, has_storage), None);
        let Some(wanted) = wanted(&request, false, has_storage) else {
            continue;
        };
        is_file = true;
        assert!(has_storage || !wanted.in_storage);
        check_way(&request, &wanted);
        check_answer(&request, &wanted, &facts);
    }
    Some(is_file)
}

fn facts(line: &str) -> Facts {
    let mut numbers = line.split(' ').map(|number| number.parse().ok());
    let mut number = || numbers.next().flatten();
    Facts {
        length: number().unwrap_or(0),
        modified: number(),
        written: (1, 2),
        changed: (1, 2),
        id: (1, 2),
    }
}

/// Whoever puts the names behind the folder stays inside it, and finds nothing hidden and no
/// code.
fn check_way(request: &Parts, wanted: &Wanted) {
    let names: Vec<_> = wanted.names().collect();
    assert!((1..=32).contains(&names.len()));
    assert_eq!(names.last().copied(), Some(wanted.name()));
    assert!(wanted.in_storage || names[0] != b"storage", "{names:?}");
    for (index, name) in names.iter().enumerate() {
        assert!((1..=255).contains(&name.len()), "{names:?}");
        let is_plain = |byte: &u8| !byte.is_ascii_control() && !b"/\\".contains(byte);
        assert!(name.iter().all(is_plain), "{names:?}");
        let is_well_known = index == 0 && !wanted.in_storage && *name == b".well-known";
        assert!(name[0] != b'.' || is_well_known, "{names:?}");
        let name = name.to_ascii_lowercase();
        assert!(!name.windows(4).any(|part| part == b".php"), "{names:?}");
        assert!(!name.ends_with(b".phar") && !name.ends_with(b".phtml"));
    }
    // Nothing was repaired: written again, the names are the path that came.
    let mut decoded = if wanted.in_storage {
        b"/storage".to_vec()
    } else {
        Vec::new()
    };
    for name in names {
        decoded.push(b'/');
        decoded.extend(name);
    }
    assert_eq!(decoded, decode(request.uri.path()));
}

/// Decode every escape at once, in a deliberately simple way.
fn decode(path: &str) -> Vec<u8> {
    let mut parts = path.split('%');
    let mut decoded = parts.next().unwrap().as_bytes().to_vec();
    for part in parts {
        decoded.push(u8::from_str_radix(&part[..2], 16).unwrap());
        decoded.extend(&part.as_bytes()[2..]);
    }
    decoded
}

fn check_answer(request: &Parts, wanted: &Wanted, facts: &Facts) {
    let question = Question::new(&request.method, &request.headers);
    let head = head(wanted, &question, facts);
    let (start, end) = (head.bytes.start, head.bytes.end);
    assert!(start <= end && end <= facts.length);
    let text = |name| head.headers.get(name).map(|value| value.to_str().unwrap());
    let length: Option<u64> = text(CONTENT_LENGTH).map(|value| value.parse().unwrap());
    let is_get = request.method == "GET";
    match head.status {
        StatusCode::OK => {
            assert_eq!(length, Some(facts.length));
            assert!(!is_get || (start, end) == (0, facts.length));
        }
        StatusCode::PARTIAL_CONTENT => {
            assert!(is_get && start < end);
            assert_eq!(length, Some(end - start));
            let range = format!("bytes {start}-{}/{}", end - 1, facts.length);
            assert_eq!(text(CONTENT_RANGE), Some(&*range));
        }
        StatusCode::NOT_MODIFIED
        | StatusCode::PRECONDITION_FAILED
        | StatusCode::RANGE_NOT_SATISFIABLE => assert_eq!((start, end, length), (0, 0, None)),
        status => panic!("{status}"),
    }
    assert!(is_get || start == end);
}
