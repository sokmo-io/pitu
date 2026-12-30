//! A site can answer without its application until the next change of configuration.

use crate::{ConfigError, Field, Location, limits};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A site in maintenance mode.
#[derive(Debug, Clone, Deserialize, Serialize, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Maintenance {
    /// An HTML file under /var/lib/pitu/pages/. Leave it out for a short text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<PathBuf>,
    /// Seconds before the visitor should try again. The default is 300.
    #[serde(deserialize_with = "limits::number")]
    pub retry_after_seconds: u32,
    #[serde(skip)]
    pub(crate) at: Option<Location>,
}

// A line number is not a setting.
impl PartialEq for Maintenance {
    fn eq(&self, other: &Self) -> bool {
        self.page == other.page && self.retry_after_seconds == other.retry_after_seconds
    }
}

impl Default for Maintenance {
    fn default() -> Self {
        Self {
            page: None,
            retry_after_seconds: 300,
            at: None,
        }
    }
}

impl Maintenance {
    /// Only the pages folder can supply a visitor's answer.
    pub const FOLDER: &str = "/var/lib/pitu/pages/";
    pub(super) const RETRY: std::ops::RangeInclusive<u32> = 1..=86_400;

    pub(super) fn check(&self) -> Result<(), (Field, String)> {
        let retry = ("retry_after_seconds", self.retry_after_seconds, Self::RETRY);
        if let Some((key, problem)) = limits::out_of_range(&[retry]) {
            return Err((Field::Maintenance(key), problem));
        }
        if let Some(path) = &self.page {
            let relative = path
                .to_str()
                .and_then(|path| path.strip_prefix(Self::FOLDER));
            if !relative.is_some_and(|name| {
                name.split('/')
                    .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
            }) {
                return Err((
                    Field::Maintenance("page"),
                    format!(
                        "page must name a file under {}. Write the whole path without . or .. folders.",
                        Self::FOLDER
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Report a read error at the page in the configuration file.
    pub fn page_error(&self, problem: String) -> ConfigError {
        ConfigError::new(problem, self.at)
    }
}

// A sequence has no keys. In particular, [] must never close a site.
pub(super) fn table<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Maintenance>, D::Error> {
    struct Table;
    impl<'de> serde::de::Visitor<'de> for Table {
        type Value = Option<Maintenance>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a maintenance table")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            Maintenance::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    input.deserialize_map(Table)
}
