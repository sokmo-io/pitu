//! The TOML schema shared by Pitu and the Sokmo agent.
//!
//! Use [`Config::load`] for files, [`Config::parse`] for text and
//! [`Config::validate`] for configurations assembled in memory. A configuration
//! describes the entire server.

mod acme;
mod error;
mod limits;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;

use serde::{Deserialize, Serialize};
use toml::de::DeTable;

use limits::{out_of_range, port};

pub use acme::Acme;
pub use error::{ConfigError, LoadError, Location};
pub use limits::{ApplicationClient, Limits, Server, VisitorEngine};

/// One complete configuration revision.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Settings that apply before Pitu knows the site of a request.
    #[serde(default)]
    pub server: Server,
    /// Automatic certificates. Without it, Pitu asks nobody for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme: Option<Acme>,
    /// At least one site must be present.
    pub sites: Vec<Site>,
}

/// A Laravel site served by one application on IPv4 loopback.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    /// Stable name for logs and counters. [`Site::id`] fills in the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Primary DNS name and destination of the redirects.
    pub host: String,
    /// Additional DNS names that serve the same site directly.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// DNS names that redirect to the primary name.
    #[serde(default)]
    pub redirect_from: Vec<String>,
    /// TCP port on 127.0.0.1. The agent cannot select a remote address.
    #[serde(deserialize_with = "port")]
    pub port: u16,
    /// How much and how long a request may take.
    #[serde(default)]
    pub limits: Limits,
}

impl Site {
    /// The `id`, or the host in lower case when the file sets none.
    pub fn id(&self) -> Cow<'_, str> {
        match &self.id {
            Some(id) => Cow::Borrowed(id),
            None => Cow::Owned(self.host.to_ascii_lowercase()),
        }
    }

    /// Names that route directly to the application.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.aliases.iter().map(String::as_str))
    }

    /// Every name of the site, with those that redirect.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.hosts()
            .chain(self.redirect_from.iter().map(String::as_str))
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

    /// Check every number and ensure every name has one unambiguous route.
    ///
    /// # Errors
    ///
    /// Returns a message suitable for display in the Sokmo panel.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.check()
            .map_err(|invalid| ConfigError::new(invalid.message, None))
    }

    /// Check that a running server can move from this revision to `next`.
    ///
    /// # Errors
    ///
    /// Returns an error if the addresses differ. Opening and closing listeners
    /// can fail halfway, so that needs a restart.
    pub fn check_reload(&self, next: &Self) -> Result<(), ConfigError> {
        let sorted = |addresses: &[SocketAddr]| {
            let mut addresses = addresses.to_vec();
            addresses.sort_unstable();
            addresses
        };
        let (old, new) = (&self.server, &next.server);
        for (key, old, new) in [
            ("http", &old.http, &new.http),
            ("https", &old.https, &new.https),
        ] {
            if sorted(old) != sorted(new) {
                let message = format!(
                    "[server]: a reload cannot change the {key} addresses. Restart Pitu to use \
                     the new ones."
                );
                return Err(ConfigError::new(message, None));
            }
        }
        Ok(())
    }

    fn check(&self) -> Result<(), Invalid> {
        self.server.check()?;
        if let Some(acme) = &self.acme {
            acme.check()?;
        }
        if self.sites.is_empty() {
            return Err(Invalid {
                key: Key::Sites,
                message: "Add at least one site using [[sites]].".into(),
            });
        }

        let mut names = HashMap::new();
        let mut ids = HashMap::new();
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
            if let Some((key, problem)) = out_of_range(&site.limits.numbers()) {
                return Err(invalid(Field::Limit(key), problem));
            }
            let aliases = site.aliases.iter().enumerate();
            let redirects = site.redirect_from.iter().enumerate();
            let hosts = std::iter::once((Field::Host, &site.host))
                .chain(aliases.map(|(index, name)| (Field::Alias(index), name)))
                .chain(redirects.map(|(index, name)| (Field::RedirectFrom(index), name)));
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
            // A default comes from the host, so that is the value to change.
            let field = site.id.as_ref().map_or(Field::Host, |_| Field::Id);
            let id = site.id();
            if !valid_id(&id) {
                let problem = format!(
                    "{id:?} is not a valid id. Use 1 to {MAX_NAME} lower-case letters, digits, \
                     hyphens and dots."
                );
                return Err(invalid(field, problem));
            }
            if let Some(owner) = ids.insert(id.into_owned(), number) {
                let id = site.id();
                let problem = format!("the id {id:?} is already in use by site {owner}.");
                return Err(invalid(field, problem));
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
    Server(&'static str),
    /// An address in one of the two lists.
    Address(&'static str, usize),
    Acme(&'static str),
    Sites,
    Site(usize, Field),
}

#[derive(Clone, Copy)]
enum Field {
    Id,
    Host,
    Alias(usize),
    RedirectFrom(usize),
    Port,
    Limit(&'static str),
}

impl Key {
    /// Read the document again to find the value. Only a refused file pays for this.
    fn locate(&self, input: &str) -> Option<Location> {
        let document = DeTable::parse(input).ok()?;
        let document = document.get_ref();
        let site = |index: usize| Some(document.get("sites")?.get_ref().get(index)?.get_ref());
        let value = match *self {
            Self::Server(key) => document.get("server")?.get_ref().get(key)?,
            Self::Address(key, index) => {
                let addresses = document.get("server")?.get_ref().get(key)?;
                addresses.get_ref().get(index)?
            }
            Self::Acme(key) => document.get("acme")?.get_ref().get(key)?,
            Self::Sites => document.get("sites")?,
            Self::Site(index, field) => {
                let site = site(index)?;
                match field {
                    Field::Id => site.get("id")?,
                    Field::Host => site.get("host")?,
                    Field::Alias(name) => site.get("aliases")?.get_ref().get(name)?,
                    Field::RedirectFrom(name) => site.get("redirect_from")?.get_ref().get(name)?,
                    Field::Port => site.get("port")?,
                    Field::Limit(key) => site.get("limits")?.get_ref().get(key)?,
                }
            }
        };
        Location::of(input, &value.span())
    }
}

/// The longest DNS name, and so the longest default id.
const MAX_NAME: usize = 253;

fn valid_id(id: &str) -> bool {
    (1..=MAX_NAME).contains(&id.len())
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'))
}

fn valid_host(name: &str) -> bool {
    name.len() <= MAX_NAME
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
        assert_eq!(config.sites[1].redirect_from, Vec::<String>::new());
        assert_eq!(config.sites[0].id(), "example.com");
        assert_eq!(config.sites[1].id(), "shop");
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
        for field in ["redirect_www", "address"] {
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
    fn all_names_share_one_case_insensitive_namespace() {
        let base =
            "[[sites]]\nhost = 'example.com'\nport = 8000\nredirect_from = ['www.example.com']\n";
        for extra in [
            "aliases = ['EXAMPLE.COM']",
            "aliases = ['shop', 'Shop']",
            "aliases = ['www.example.com']",
            "[[sites]]\nhost = 'WWW.example.com'\nport = 8001",
            "[[sites]]\nhost = 'shop'\nport = 8001\naliases = ['example.com']",
            "[[sites]]\nhost = 'shop'\nport = 8001\nredirect_from = ['Example.com']",
            "[[sites]]\nhost = 'shop'\nport = 8001\nredirect_from = ['www.example.com']",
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
            ("[[sites]]\nhost = 'a'\nport = 70000", 6, 8, "1 and 65535"),
            ("[[sites]]\nhost = 'a'", 4, 1, "port"),
            ("prot = 8001", 4, 1, "prot"),
            ("redirect_from = yes", 4, 17, ""),
            ("redirect_from = ['a', 'EXAMPLE.com']", 4, 23, "site 1"),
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
    }

    #[test]
    fn an_id_defaults_to_the_host_and_is_unique() {
        let base = "[[sites]]\nhost = 'Example.com'\nport = 1\n";
        assert_eq!(Config::parse(base).unwrap().sites[0].id(), "example.com");
        let named = Config::parse(&format!("{base}id = 'shop-1.eu'")).unwrap();
        assert_eq!(named.sites[0].id(), "shop-1.eu");

        let long = "a".repeat(254);
        for id in ["", "Shop", "a b", "a_b", "a/b", "caf\u{e9}", "a\\nb", &long] {
            let error = Config::parse(&format!("{base}id = \"{id}\"")).unwrap_err();
            assert!(error.message().contains("not a valid id"), "{error}");
            assert_eq!(error.location(), Some(Location { line: 4, column: 6 }));
        }
        let second = "[[sites]]\nhost = 'b'\nport = 2\nid = ";
        for (first, second, line) in [
            ("id = 'x'\n", format!("{second}'x'"), 8),
            // The default of one site counts too, in either order.
            ("", format!("{second}'example.com'"), 7),
            ("id = 'b'\n", "[[sites]]\nhost = 'B'\nport = 2".into(), 6),
        ] {
            let error = Config::parse(&format!("{base}{first}{second}")).unwrap_err();
            assert!(error.message().starts_with("Site 2: the id"), "{error}");
            assert!(error.message().ends_with("by site 1."), "{error}");
            assert_eq!(error.location().unwrap().line, line, "{error}");
        }
    }

    #[test]
    fn the_client_for_applications_is_our_own_unless_the_file_says_so() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
        let with =
            |name: &str| Config::parse(&format!("[server]\napplication_client = {name}\n{site}"));
        let config = Config::parse(site).unwrap();
        assert_eq!(
            config.server.application_client,
            ApplicationClient::PituHttp
        );
        assert_eq!(with("'pitu-http'").unwrap(), config);
        // The key goes away again, so a file has it only if it matters.
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("application_client"), "{text}");
        let hyper = with("'hyper'").unwrap();
        assert_eq!(hyper.server.application_client, ApplicationClient::Hyper);
        let text = toml::to_string(&hyper).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), hyper);
        // A reload can go there and back.
        assert!(config.check_reload(&hyper).is_ok() && hyper.check_reload(&config).is_ok());
        for name in ["'Hyper'", "''", "'pitu_http'", "true"] {
            let error = with(name).unwrap_err();
            let location = Location {
                line: 2,
                column: 22,
            };
            assert_eq!(error.location(), Some(location), "{error}");
        }
    }

    #[test]
    fn hyper_reads_visitors_unless_the_file_says_so() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
        let with =
            |name: &str| Config::parse(&format!("[server]\nvisitor_engine = {name}\n{site}"));
        let config = Config::parse(site).unwrap();
        assert_eq!(config.server.visitor_engine, VisitorEngine::Hyper);
        assert_eq!(with("'hyper'").unwrap(), config);
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("visitor_engine"), "{text}");
        let own = with("'pitu-http'").unwrap();
        assert_eq!(own.server.visitor_engine, VisitorEngine::PituHttp);
        // One setting does not change the other.
        let both = with("'pitu-http'\napplication_client = 'hyper'").unwrap();
        assert_eq!(both.server.application_client, ApplicationClient::Hyper);
        assert_eq!(both.server.visitor_engine, VisitorEngine::PituHttp);
        let text = toml::to_string(&own).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), own);
        assert!(config.check_reload(&own).is_ok() && own.check_reload(&config).is_ok());
        for name in ["'Hyper'", "''", "'pitu_http'", "true"] {
            let error = with(name).unwrap_err();
            let location = Location {
                line: 2,
                column: 18,
            };
            assert_eq!(error.location(), Some(location), "{error}");
        }
    }

    #[test]
    fn only_a_restart_changes_the_addresses() {
        for key in ["http", "https"] {
            let with = |list: &str| {
                let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
                Config::parse(&format!("[server]\n{key} = [{list}]\n{site}")).unwrap()
            };
            let current = with("'[::]:81', '127.0.0.1:8080'");
            let reordered = with("'127.0.0.1:8080', '[::]:81'");
            assert!(current.check_reload(&reordered).is_ok());
            for other in ["'[::]:81'", "'[::]:81', '127.0.0.1:8081'"] {
                let error = current.check_reload(&with(other)).unwrap_err();
                assert!(error.message().contains("Restart Pitu"), "{error}");
                assert!(error.message().contains(&format!("the {key} ")), "{error}");
            }
        }
    }

    #[test]
    fn errors_name_the_file_and_position() {
        let missing = Config::load(Path::new("missing.toml")).unwrap_err();
        assert!(missing.to_string().starts_with("missing.toml: "));
        let error = Config::load(Path::new("Cargo.toml")).unwrap_err();
        assert!(error.to_string().starts_with("Cargo.toml:"), "{error}");
        assert!(error.to_string().contains("`sites`"), "{error}");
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
