//! Field boundaries, case and order cannot undo a refusal.
use pitu::compression::accepts_gzip;

pub fn check(input: &[u8]) {
    let lines = || input.split(|&b| b == b'\n');
    let answer = accepts_gzip(lines());
    assert!(!accepts_gzip(lines().chain([&b"gzip;Q=0"[..]])));
    assert!(!accepts_gzip(
        [&b"x-gzip;q=0"[..]].into_iter().chain(lines())
    ));
    if input.len() > 1024 {
        assert!(!answer);
        return;
    }
    let joined = lines().collect::<Vec<_>>().join(&b',');
    assert_eq!(answer, accepts_gzip([joined.as_slice()]));
    assert_eq!(
        answer,
        accepts_gzip([joined.to_ascii_uppercase().as_slice()])
    );
    assert_eq!(answer, accepts_gzip(lines().rev()));
    if answer {
        assert!(
            input.contains(&b'*')
                || input
                    .windows(4)
                    .any(|part| part.eq_ignore_ascii_case(b"gzip"))
        );
    }
}
