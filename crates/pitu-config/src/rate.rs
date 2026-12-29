//! Limits on requests from one client.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::Field;
use crate::limits::{number, out_of_range};

/// A per-client rate and the extra requests allowed at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rate {
    /// Requests replenished in each period.
    #[serde(deserialize_with = "number")]
    pub requests: u32,
    /// Length of the period in seconds.
    #[serde(deserialize_with = "number")]
    pub per_seconds: u32,
    /// Extra requests allowed at once.
    #[serde(deserialize_with = "number")]
    pub burst: u32,
}

impl Rate {
    pub(super) const REQUESTS: RangeInclusive<u32> = 1..=1_000_000;
    pub(super) const PER_SECONDS: RangeInclusive<u32> = 1..=3_600;
    pub(super) const BURST: RangeInclusive<u32> = 0..=1_000_000;

    pub(super) fn check(self, path: Option<usize>) -> Result<(), (Field, String)> {
        let numbers = [
            ("requests", self.requests, Self::REQUESTS),
            ("per_seconds", self.per_seconds, Self::PER_SECONDS),
            ("burst", self.burst, Self::BURST),
        ];
        if let Some((key, problem)) = out_of_range(&numbers) {
            return Err((Field::Rate(path, key), problem));
        }
        Ok(())
    }
}

// A derived struct also accepts [1, 60, 5]. The three numbers need names.
pub(super) fn table<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Rate>, D::Error> {
    struct Table;

    impl<'de> serde::de::Visitor<'de> for Table {
        type Value = Option<Rate>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a rate table with requests, per_seconds and burst")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            Rate::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }

    input.deserialize_map(Table)
}
