//! What must hold for any request to a site with a public folder.

use http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE};
use http::request::Parts;
use http::{HeaderMap, Response, StatusCode, header};
use pitu::files::answer::{Facts, describe};
use pitu::files::path::Wanted;
use pitu::files::{Question, wanted};
use pitu::response::{Headers, Source, immutable};

const YEAR: &str = "public, max-age=31536000, immutable";

/// Check which file a request is for, and the answer about one.
///
/// The first line gives size, modification time and optionally an application status.
/// Use the request headers as possible application headers too, even on a file miss.
pub fn check_file(input: &[u8]) -> Option<bool> {
    // The seed files end in a newline, which is not another header.
    let input = input.strip_suffix(b"\n").unwrap_or(input);
    let end = input.iter().position(|&byte| byte == b'\n')?;
    let line = std::str::from_utf8(&input[..end]).ok()?;
    let facts = facts(line);
    let status = line
        .split(' ')
        .nth(2)
        .and_then(|code| code.parse().ok())
        .unwrap_or(StatusCode::OK);
    let (request, ()) = super::read(&input[end + 1..])?.into_parts();
    check_application(&request, status);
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

fn apply(request: &Parts, source: Source, status: StatusCode, headers: HeaderMap) -> HeaderMap {
    let settings = pitu::config::Response::default();
    let policy = Headers {
        hsts: None,
        immutable: immutable(&settings, &request.method, request.uri.path(), None),
        source,
    };
    let mut answer = Response::new(());
    *answer.status_mut() = status;
    *answer.headers_mut() = headers;
    policy.apply(&mut answer);
    answer.into_parts().0.headers
}

fn check_application(request: &Parts, status: StatusCode) {
    let before = &request.headers;
    if before.len() > pitu::request::MOST_HEADERS {
        return;
    }
    let after = apply(request, Source::Application, status, before.clone());
    if before.contains_key(CACHE_CONTROL) {
        assert!(
            before
                .get_all(CACHE_CONTROL)
                .iter()
                .eq(after.get_all(CACHE_CONTROL))
        );
        return;
    }
    let Some(policy) = after.get(CACHE_CONTROL) else {
        return;
    };
    assert_eq!(policy, YEAR);
    let path = pitu::config::paths::normal(request.uri.path().as_bytes()).unwrap();
    assert!(path.starts_with(b"/build/assets/"));
    assert!(request.method == "GET" || request.method == "HEAD");
    assert!(matches!(status.as_u16(), 200 | 206));
    for name in [header::SET_COOKIE, header::EXPIRES, header::PRAGMA] {
        assert!(!before.contains_key(&name), "{name}");
    }
    assert!(before.contains_key(header::CONTENT_TYPE));
    for value in before.get_all(header::CONTENT_TYPE) {
        let lower = String::from_utf8_lossy(value.as_bytes()).to_ascii_lowercase();
        for part in lower.split(',') {
            let media = part.split(';').next().unwrap().trim_ascii();
            assert!(!matches!(media, "" | "text/html" | "application/xhtml+xml"));
        }
    }
}

fn check_answer(request: &Parts, wanted: &Wanted, facts: &Facts) {
    let question = Question::new(&request.method, &request.headers);
    let head = describe(wanted, &question, facts);
    let headers = apply(request, Source::File, head.status, head.headers);
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let (start, end) = (head.bytes.start, head.bytes.end);
    assert!(start <= end && end <= facts.length);
    let text = |name| headers.get(name).map(|value| value.to_str().unwrap());
    let length: Option<u64> = text(CONTENT_LENGTH).map(|value| value.parse().unwrap());
    let is_get = request.method == "GET";
    if let Some(policy) = text(CACHE_CONTROL) {
        assert_eq!(policy, YEAR);
        assert!(matches!(head.status.as_u16(), 200 | 206 | 304));
        let path = decode(request.uri.path());
        assert!(path.starts_with(b"/build/assets/"));
        assert_ne!(wanted.name(), b"manifest.json");
        assert!(!wanted.in_storage);
    }
    assert_eq!(
        headers.contains_key(CONTENT_RANGE),
        matches!(head.status.as_u16(), 206 | 416)
    );
    assert_eq!(
        headers.contains_key(header::ETAG),
        matches!(head.status.as_u16(), 200 | 206 | 304)
    );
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
