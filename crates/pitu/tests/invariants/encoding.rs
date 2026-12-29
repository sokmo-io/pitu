//! Field boundaries, case and order cannot undo a refusal.
use pitu::compression::{Encoding, accepts_gzip, preferred};

pub fn check(input: &[u8]) {
    let lines = || input.split(|&b| b == b'\n');
    let answer = preferred(lines());
    let gzip = accepts_gzip(lines());
    assert!(!accepts_gzip(lines().chain([&b"gzip;Q=0"[..]])));
    assert!(!accepts_gzip(
        [&b"x-gzip;q=0"[..]].into_iter().chain(lines())
    ));
    if gzip {
        assert!(
            input.contains(&b'*')
                || input
                    .windows(4)
                    .any(|part| part.eq_ignore_ascii_case(b"gzip"))
        );
    }
    for encoding in Encoding::ALL {
        let refusal = format!("{};Q=0", encoding.name());
        assert_ne!(
            preferred(lines().chain([refusal.as_bytes()])),
            Some(encoding)
        );
        assert_ne!(
            preferred([refusal.as_bytes()].into_iter().chain(lines())),
            Some(encoding)
        );
    }
    assert_ne!(
        preferred([&b"x-gzip;q=0"[..]].into_iter().chain(lines())),
        Some(Encoding::Gzip)
    );
    if input.len() > 1024 {
        assert!(answer.is_none() && !gzip);
        return;
    }
    let joined = lines().collect::<Vec<_>>().join(&b',');
    assert_eq!(gzip, accepts_gzip([joined.as_slice()]));
    assert_eq!(gzip, accepts_gzip([joined.to_ascii_uppercase().as_slice()]));
    assert_eq!(gzip, accepts_gzip(lines().rev()));
    assert_eq!(answer, preferred([joined.as_slice()]));
    assert_eq!(answer, preferred([joined.to_ascii_uppercase().as_slice()]));
    assert_eq!(answer, preferred(lines().rev()));
    if let Some(encoding) = answer {
        let name = encoding.name().as_bytes();
        assert!(
            input.contains(&b'*')
                || input
                    .windows(name.len())
                    .any(|part| part.eq_ignore_ascii_case(name))
        );
    }
}
