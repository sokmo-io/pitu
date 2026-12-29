//! What a site adds to an answer.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Field, limits, paths};

/// Headers and compression for answers from the site, including its public folder.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Response {
    /// How many seconds browsers should use HTTPS for this host. The default is one year.
    /// Zero tells them to forget the policy.
    #[serde(deserialize_with = "limits::number")]
    pub hsts_seconds: u32,
    /// Use gzip or zstd for eligible answers. The default is true.
    pub compress: bool,
    /// Path prefixes for files with a hash in the name. The default is /build/assets.
    pub immutable: Vec<String>,
}

impl Default for Response {
    fn default() -> Self {
        Self {
            hsts_seconds: Self::YEAR,
            compress: true,
            immutable: vec![Self::ASSETS.into()],
        }
    }
}

impl Response {
    /// One year in seconds.
    pub const YEAR: u32 = 31_536_000;
    /// Where Vite puts the files of a build.
    pub const ASSETS: &str = "/build/assets";

    pub(super) const HSTS_RANGE: std::ops::RangeInclusive<u32> = 0..=2 * Self::YEAR;

    pub(super) fn check(&self) -> Result<(), (Field, String)> {
        let seconds = ("hsts_seconds", self.hsts_seconds, Self::HSTS_RANGE);
        if let Some((_, problem)) = limits::out_of_range(&[seconds]) {
            return Err((Field::Hsts, problem));
        }
        let mut seen = HashSet::new();
        for (index, prefix) in self.immutable.iter().enumerate() {
            paths::check(prefix).map_err(|problem| (Field::Immutable(index), problem.into()))?;
            if !seen.insert(prefix) {
                return Err((
                    Field::Immutable(index),
                    "This prefix appears twice in immutable. Keep it only once.".into(),
                ));
            }
        }
        Ok(())
    }
}
