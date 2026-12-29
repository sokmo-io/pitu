//! A checked path entry has one selector and always blocks.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Field, Site, paths};

/// A path that answers with 404.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "Entry", into = "Entry")]
pub enum PathRule {
    /// This path and every path below it.
    Prefix(String),
    /// Only this path.
    Exact(String),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Block this path and everything below it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Block only this path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact: Option<String>,
    /// Set to true to answer with 404.
    pub block: bool,
}

impl TryFrom<Entry> for PathRule {
    type Error = &'static str;

    fn try_from(entry: Entry) -> Result<Self, Self::Error> {
        if !entry.block {
            return Err("in [[sites.paths]], write block = true.");
        }
        match (entry.prefix, entry.exact) {
            (Some(path), None) => Ok(Self::Prefix(path)),
            (None, Some(path)) => Ok(Self::Exact(path)),
            _ => Err("in [[sites.paths]], give exactly one of prefix or exact."),
        }
    }
}

impl From<PathRule> for Entry {
    fn from(rule: PathRule) -> Self {
        let (prefix, exact) = match rule {
            PathRule::Prefix(path) => (Some(path), None),
            PathRule::Exact(path) => (None, Some(path)),
        };
        Self {
            prefix,
            exact,
            block: true,
        }
    }
}

impl PathRule {
    /// Whether this rule blocks a path in normal form.
    pub fn blocks(&self, path: &[u8]) -> bool {
        match self {
            Self::Exact(exact) => path == exact.as_bytes(),
            Self::Prefix(prefix) => path
                .strip_prefix(prefix.as_bytes())
                .is_some_and(|rest| prefix == "/" || rest.is_empty() || rest.starts_with(b"/")),
        }
    }
}

impl Site {
    /// Whether a rule blocks a path in normal form.
    pub fn blocks(&self, path: &[u8]) -> bool {
        let any = |path: &[u8]| self.paths.iter().any(|rule| rule.blocks(path));
        any(path)
            || self.php.is_some() && paths::behind_program(path).is_some_and(|rest| any(&rest))
    }

    pub(super) fn check_paths(&self) -> Result<(), (Field, &'static str)> {
        let mut seen = HashSet::new();
        for (index, rule) in self.paths.iter().enumerate() {
            let (key, path) = match rule {
                PathRule::Prefix(path) => ("prefix", path),
                PathRule::Exact(path) => ("exact", path),
            };
            let field = Field::Path(index, key);
            if path.contains(['?', '#'])
                || paths::normal(path.as_bytes()).as_deref() != Some(path.as_bytes())
            {
                return Err((
                    field,
                    "write the path in normal form, starting with / and without a query or fragment.",
                ));
            }
            if !seen.insert(path) {
                return Err((
                    field,
                    "this site already has a rule for this path. Keep only one.",
                ));
            }
        }
        Ok(())
    }
}
