//! Answers for an issuer that checks who controls a name.

use std::sync::{Arc, PoisonError, RwLock};

use aws_lc_rs::constant_time::verify_slices_are_equal;

/// Where an issuer asks, RFC 8555, section 8.3.
const PREFIX: &str = "/.well-known/acme-challenge/";
/// The longest token that Pitu accepts from an issuer or looks up.
const MAX_TOKEN: usize = 256;

/// The tokens that Pitu waits for right now.
///
/// There is no folder behind them. A path can only match one of these tokens,
/// so it cannot read a file or list what exists.
#[derive(Debug, Default)]
pub struct Challenges(RwLock<Vec<Arc<Challenge>>>);

#[derive(Debug)]
struct Challenge {
    host: String,
    token: String,
    answer: Arc<str>,
}

/// Whether a token has only the characters of base64 for URLs.
pub(crate) fn valid_token(token: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    (1..=MAX_TOKEN).contains(&token.len()) && token.bytes().all(plain)
}

impl Challenges {
    /// Answer for a token until the result is dropped. Returns nothing if the
    /// token could not be a part of a path.
    pub fn wait(&self, host: &str, token: &str, answer: &str) -> Option<Waiting<'_>> {
        let challenge = valid_token(token).then(|| {
            Arc::new(Challenge {
                host: host.to_owned(),
                token: token.to_owned(),
                answer: answer.into(),
            })
        })?;
        let mut waiting = self.0.write().unwrap_or_else(PoisonError::into_inner);
        waiting.push(Arc::clone(&challenge));
        Some(Waiting {
            challenges: self,
            challenge,
        })
    }

    /// The answer for a path, if Pitu waits for its token on this host.
    ///
    /// Every other path returns at once and takes no lock. For a challenge,
    /// the time does not tell how much of a guess was right.
    pub fn find(&self, host: &str, path: &str) -> Option<Arc<str>> {
        let token = path.strip_prefix(PREFIX)?;
        if !valid_token(token) {
            return None;
        }
        let waiting = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let mut found = None;
        for challenge in waiting.iter() {
            let same = verify_slices_are_equal(challenge.token.as_bytes(), token.as_bytes());
            if challenge.host == host && same.is_ok() {
                found = Some(Arc::clone(&challenge.answer));
            }
        }
        found
    }
}

/// Keeps one answer available.
#[derive(Debug)]
pub struct Waiting<'a> {
    challenges: &'a Challenges,
    challenge: Arc<Challenge>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let waiting = &self.challenges.0;
        let mut waiting = waiting.write().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|other| !Arc::ptr_eq(other, &self.challenge));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_only_what_it_waits_for() {
        let challenges = Challenges::default();
        let path = |token: &str| format!("{PREFIX}{token}");
        assert_eq!(challenges.find("example.com", &path("abc-_1")), None);
        let first = challenges.wait("example.com", "abc-_1", "one").unwrap();
        let second = challenges.wait("example.org", "abc-_1", "two").unwrap();
        let find = |host, path: &str| challenges.find(host, path);
        assert_eq!(find("example.com", &path("abc-_1")).as_deref(), Some("one"));
        assert_eq!(find("example.org", &path("abc-_1")).as_deref(), Some("two"));
        for (host, path) in [
            ("example.net", path("abc-_1")),
            ("example.com", path("")),
            ("example.com", path("abc-_")),
            ("example.com", path("abc-_12")),
            ("example.com", path("ABC-_1")),
            ("example.com", path("abc-_1/")),
            ("example.com", path("./abc-_1")),
            ("example.com", path("../abc-_1")),
            ("example.com", path("%61bc-_1")),
            ("example.com", path("abc-_1%00")),
            ("example.com", path("*")),
            ("example.com", "/.well-known/acme-challenge".into()),
            ("example.com", "/.Well-Known/acme-challenge/abc-_1".into()),
            ("example.com", "//.well-known/acme-challenge/abc-_1".into()),
            ("example.com", "/abc-_1".into()),
            ("example.com", String::new()),
        ] {
            assert_eq!(find(host, &path), None, "{host} {path}");
        }
        drop(first);
        assert_eq!(find("example.com", &path("abc-_1")), None);
        assert!(find("example.org", &path("abc-_1")).is_some());
        drop(second);
        assert_eq!(find("example.org", &path("abc-_1")), None);
    }

    #[test]
    fn refuses_tokens_that_are_no_part_of_a_path() {
        let challenges = Challenges::default();
        let long = "a".repeat(MAX_TOKEN + 1);
        for token in ["", "a/b", "..", "a b", "a\n", "a%62", "caf\u{e9}", &long] {
            assert!(
                challenges.wait("example.com", token, "x").is_none(),
                "{token}"
            );
        }
        assert!(challenges.wait("example.com", &long[1..], "x").is_some());
    }
}
