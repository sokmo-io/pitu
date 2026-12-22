//! The TOML schema shared by Pitu and the Sokmo agent.
//!
//! Use [`Config::load`] for files, [`Config::parse`] for text and
//! [`Config::validate`] for configurations assembled in memory. A configuration
//! describes the entire server.

mod error;

use std::collections::HashMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use toml::de::DeTable;

pub use error::{ConfigError, LoadError, Location};

/// All sites in one configuration revision.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// At least one site must be present.
    pub sites: Vec<Site>,
}

/// A Laravel site served by one application on IPv4 loopback.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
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
    /// Read and validate a configuration file.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or its content is invalid.
    pub fn load(path: &Path) -> Result<Self, LoadError> {
        let input = fs::read_to_string(path).map_err(|error| LoadError::read(path, error))?;
        Self::parse(&input).map_err(|error| LoadError::config(path, error))
    }

    /// Read and validate a complete TOML document.
    ///
    /// # Errors
    ///
    /// Returns the first syntax or validation error, with its location.
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        let config: Self =
            toml::from_str(input).map_err(|error| ConfigError::from_toml(input, &error))?;
        match config.check() {
            Ok(()) => Ok(config),
            Err(invalid) => {
                let location = invalid.key.locate(input);
                Err(ConfigError::new(invalid.message, location))
            }
        }
    }

    /// Check each upstream and ensure every name has one unambiguous route.
    ///
    /// # Errors
    ///
    /// Returns a message suitable for display in the Sokmo panel.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.check()
            .map_err(|invalid| ConfigError::new(invalid.message, None))
    }

    fn check(&self) -> Result<(), Invalid> {
        if self.sites.is_empty() {
            return Err(Invalid {
                key: Key::Sites,
                message: "Add at least one site using [[sites]].".into(),
            });
        }

        let mut names = HashMap::new();
        for (index, site) in self.sites.iter().enumerate() {
            let number = index + 1;
            let invalid = |field, problem| Invalid {
                key: Key::Site(index, field),
                message: format!("Site {number}: {problem}"),
            };
            if site.port == 0 {
                let problem = "choose a port between 1 and 65535.".into();
                return Err(invalid(Field::Port, problem));
            }
            let www = site.www_host();
            let aliases = site.aliases.iter().enumerate();
            let hosts = std::iter::once((Field::Host, site.host.as_str()))
                .chain(aliases.map(|(index, alias)| (Field::Alias(index), alias.as_str())))
                .chain(www.as_deref().map(|www| (Field::RedirectWww, www)));
            for (field, host) in hosts {
                if !valid_host(host) {
                    let problem = format!(
                        "{host:?} is not a valid DNS name. Use a name such as example.com."
                    );
                    return Err(invalid(field, problem));
                }
                if let Some(owner) = names.insert(host.to_ascii_lowercase(), number) {
                    let problem = format!("the name {host:?} is already in use by site {owner}.");
                    return Err(invalid(field, problem));
                }
            }
        }
        Ok(())
    }
}

/// A validation error and the key that caused it.
struct Invalid {
    key: Key,
    message: String,
}

enum Key {
    Sites,
    Site(usize, Field),
}

#[derive(Clone, Copy)]
enum Field {
    Host,
    Alias(usize),
    RedirectWww,
    Port,
}

impl Key {
    /// Read the document again to find the value. Only a refused file pays for this.
    fn locate(&self, input: &str) -> Option<Location> {
        let document = DeTable::parse(input).ok()?;
        let sites = document.get_ref().get("sites")?;
        let value = match *self {
            Self::Sites => sites,
            Self::Site(index, field) => {
                let site = sites.get_ref().get(index)?.get_ref();
                match field {
                    Field::Host => site.get("host")?,
                    Field::Alias(alias) => site.get("aliases")?.get_ref().get(alias)?,
                    Field::RedirectWww => site.get("redirect_www")?,
                    Field::Port => site.get("port")?,
                }
            }
        };
        Location::of(input, &value.span())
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
                .message()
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
            assert!(Config::parse(&input).unwrap_err().message().contains(field));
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
            let error = Config::parse(&input).unwrap_err();
            assert!(error.message().contains("DNS"), "{host}");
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
        assert!(config.validate().unwrap_err().message().contains("www."));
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
                    .message()
                    .contains("already in use by site 1")
            );
        }
    }

    #[test]
    fn errors_point_at_the_value_to_fix() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        for (extra, line, column, message) in [
            ("aliases = ['a', 'b c']", 4, 17, "\"b c\""),
            ("[[sites]]\nhost = 'EXAMPLE.com'\nport = 1", 5, 8, "site 1"),
            ("[[sites]]\nhost = 'a'\nport = 0", 6, 8, "Site 2"),
            ("[[sites]]\nhost = 'a'\nport = 70000", 6, 8, "70000"),
            ("[[sites]]\nhost = 'a'", 4, 1, "port"),
            ("prot = 8001", 4, 1, "prot"),
            ("redirect_www = yes", 4, 16, ""),
            // Columns count characters, so an editor lands on the right one.
            ("aliases = ['é']", 4, 12, "DNS"),
            ("aliases = [ # é\n'www']\nport = 2", 6, 1, "duplicate"),
        ] {
            let input = format!("{site}{extra}");
            let error = Config::parse(&input).unwrap_err();
            assert_eq!(error.location(), Some(Location { line, column }), "{error}");
            assert!(error.message().contains(message), "{error}");
            assert!(!error.message().contains('\n'), "{error}");
        }

        let long = [63, 63, 63, 61].map(|length| "a".repeat(length)).join(".");
        let input = format!("sites = [{{ host = '{long}', port = 1, redirect_www = true }}]");
        let column = input.find("true").unwrap() + 1;
        let location = Config::parse(&input).unwrap_err().location();
        assert_eq!(location, Some(Location { line: 1, column }));
    }

    #[test]
    fn errors_name_the_file_and_position() {
        let missing = Config::load(Path::new("missing.toml")).unwrap_err();
        assert!(missing.to_string().starts_with("missing.toml: "));
        let error = Config::load(Path::new("Cargo.toml")).unwrap_err();
        assert!(error.to_string().starts_with("Cargo.toml:"), "{error}");
        assert!(error.to_string().contains("expected `sites`"), "{error}");
    }

    #[test]
    fn nesting_cannot_exhaust_the_stack() {
        for open in ["[", "{a=", "[{a="] {
            let input = format!("sites = {}", open.repeat(100_000));
            assert!(Config::parse(&input).is_err());
        }
        assert!(Config::parse(&format!("{}a = 1", "a.".repeat(100_000))).is_err());
    }
}
