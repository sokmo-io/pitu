//! The TOML schema shared by Pitu and the Sokmo agent.
//!
//! Use [`Config::parse`] for files and [`Config::validate`] for configurations
//! assembled in memory. A configuration describes the entire server.

use std::collections::HashSet;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

/// All sites in one configuration revision.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// At least one site must be present.
    pub sites: Vec<Site>,
}

/// A Laravel site served by one application on IPv4 loopback.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    /// Primary DNS name and destination of the optional www redirect.
    pub host: String,
    /// Additional DNS names that serve the same site directly.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Reserve `www.<host>` and redirect it to the primary name.
    #[serde(default)]
    pub redirect_www: bool,
    /// TCP port on 127.0.0.1. The agent cannot select a remote address.
    pub port: u16,
}

impl Site {
    /// Names that route directly to the application.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.aliases.iter().map(String::as_str))
    }

    /// Additional name reserved for redirection, if enabled.
    pub fn www_host(&self) -> Option<String> {
        self.redirect_www.then(|| format!("www.{}", self.host))
    }
}

impl Config {
    /// Read and validate a complete TOML document.
    ///
    /// # Errors
    ///
    /// Returns the TOML diagnostic or the first validation error.
    pub fn parse(input: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(input).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    /// Check each upstream and ensure every name has one unambiguous route.
    ///
    /// # Errors
    ///
    /// Returns a message suitable for display in the Sokmo panel.
    pub fn validate(&self) -> Result<(), String> {
        if self.sites.is_empty() {
            return Err("Add at least one site using [[sites]].".into());
        }

        let mut names = HashSet::new();
        for (index, site) in self.sites.iter().enumerate() {
            let number = index + 1;
            if site.port == 0 {
                return Err(format!("Site {number}: choose a port between 1 and 65535."));
            }
            let www = site.www_host();
            for host in site.hosts().chain(www.as_deref()) {
                if !valid_host(host) {
                    return Err(format!(
                        "Site {number}: {host:?} is not a valid DNS name. Use a name such as example.com."
                    ));
                }
                if !names.insert(host.to_ascii_lowercase()) {
                    return Err(format!(
                        "Site {number}: the name {host:?} is already in use."
                    ));
                }
            }
        }
        Ok(())
    }
}

fn valid_host(name: &str) -> bool {
    name.len() <= 253
        && name.parse::<Ipv4Addr>().is_err()
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_can_round_trip_the_example() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        assert_eq!(config.sites.len(), 2);
        assert_eq!(config.sites[1].aliases, Vec::<String>::new());
        assert!(!config.sites[1].redirect_www);
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn rejects_missing_sites_and_invalid_ports() {
        assert!(
            Config::parse("sites = []")
                .unwrap_err()
                .contains("[[sites]]")
        );
        for port in ["0", "-1", "65536", "'8000'"] {
            let input = format!("[[sites]]\nhost = 'example.com'\nport = {port}");
            assert!(Config::parse(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn rejects_misspelt_options_and_remote_upstreams() {
        for field in ["redirect_ww", "address"] {
            let input = format!("[[sites]]\nhost = 'example.com'\nport = 8000\n{field} = 'remote'");
            assert!(Config::parse(&input).unwrap_err().contains(field));
        }
    }

    #[test]
    fn rejects_invalid_names() {
        for host in [
            "",
            "a..b",
            "bad name",
            "127.0.0.1",
            "[::1]",
            "-a",
            "b-",
            "a:80",
            "a/b",
            "*.example.com",
            "café",
            &"a".repeat(64),
            &"abc.".repeat(64),
        ] {
            let input = format!("[[sites]]\nhost = '{host}'\nport = 8000");
            assert!(Config::parse(&input).unwrap_err().contains("DNS"), "{host}");
        }
    }

    #[test]
    fn generated_redirect_must_fit_the_dns_length_limit() {
        let host = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ]
        .join(".");
        let input = format!("[[sites]]\nhost = '{host}'\nport = 65535");
        let mut config = Config::parse(&input).unwrap();
        config.sites[0].redirect_www = true;
        assert!(config.validate().unwrap_err().contains("www."));
    }

    #[test]
    fn all_names_share_one_case_insensitive_namespace() {
        let base = "[[sites]]\nhost = 'example.com'\nport = 8000\nredirect_www = true\n";
        for extra in [
            "aliases = ['EXAMPLE.COM']",
            "aliases = ['shop', 'Shop']",
            "aliases = ['www.example.com']",
            "[[sites]]\nhost = 'WWW.example.com'\nport = 8001",
            "[[sites]]\nhost = 'shop'\nport = 8001\naliases = ['example.com']",
        ] {
            assert!(
                Config::parse(&format!("{base}{extra}"))
                    .unwrap_err()
                    .contains("already in use")
            );
        }
    }
}
