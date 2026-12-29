//! An address can pass one rule and still be refused by another.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::{Config, Field, Network};

/// Addresses, ranges and names from the networks table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    /// Refuse these clients before checking allow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<Source>>,
    /// When present, only these clients can pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<Source>>,
}

/// Keep names as references. Many paths can share a large list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(from = "String", into = "String")]
pub struct Source {
    // Keep the original spelling to detect a name that also reads as a range.
    text: String,
    range: Option<Network>,
}

impl From<String> for Source {
    fn from(text: String) -> Self {
        Self {
            range: Network::try_from(text.clone()).ok(),
            text,
        }
    }
}

impl From<Source> for String {
    fn from(source: Source) -> Self {
        source.text
    }
}

impl Source {
    /// The name of the list this rule depends on, if any.
    pub fn name(&self) -> Option<&str> {
        self.range.is_none().then_some(&self.text)
    }

    fn check(&self, config: &Config) -> Result<(), String> {
        let name = &self.text;
        match (self.range, config.networks.contains_key(name)) {
            (_, true) if self.range.is_some() || reads_as_address(name) => {
                Err("this name in [networks] reads like an address. Rename the list.".into())
            }
            (None, false) if name.contains(['/', ':']) => Network::try_from(name.clone()).map(drop),
            (None, false) => Err(format!("there is no list {name:?} in [networks].")),
            _ => Ok(()),
        }
    }

    fn contains(&self, config: &Config, address: IpAddr) -> bool {
        match self.range {
            Some(range) => range.contains(address),
            None => config
                .networks
                .get(&self.text)
                .is_some_and(|list| list.iter().any(|range| range.contains(address))),
        }
    }
}

/// Whether somebody could take the name of a list for an address or a range.
fn reads_as_address(name: &str) -> bool {
    name.contains(['/', ':']) || name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

impl Access {
    pub(super) fn check(
        &self,
        config: &Config,
        path: Option<usize>,
    ) -> Result<(), (Field, String)> {
        if self.allow.is_none() && self.deny.is_none() {
            return Err((
                Field::Access(path, None),
                "give allow or deny in access.".into(),
            ));
        }
        for (key, entries) in [("deny", &self.deny), ("allow", &self.allow)] {
            let Some(entries) = entries else { continue };
            let field = |index| Field::Access(path, Some((key, index)));
            if entries.is_empty() {
                return Err((
                    field(None),
                    format!("access.{key} needs at least one address, range or network name."),
                ));
            }
            for (i, source) in entries.iter().enumerate() {
                source
                    .check(config)
                    .map_err(|problem| (field(Some(i)), problem))?;
            }
        }
        Ok(())
    }

    /// Whether the visitor passes this rule. An unspecified address names nobody, so no
    /// allow takes it in, even one for every address.
    pub fn permits(&self, config: &Config, address: IpAddr) -> bool {
        let matches =
            |entries: &Vec<Source>| entries.iter().any(|entry| entry.contains(config, address));
        if self.deny.as_ref().is_some_and(matches) {
            return false;
        }
        self.allow
            .as_ref()
            .is_none_or(|list| !address.to_canonical().is_unspecified() && matches(list))
    }
}
