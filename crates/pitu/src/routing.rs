//! Exact host routing for a single configuration revision.

use std::borrow::Cow;
use std::collections::HashMap;
use std::net::IpAddr;

use http::HeaderValue;

use crate::authority::Authority;
use crate::config::{Config, ConfigError, Network, Server, Site};
use crate::rate::Rules;

/// A decision for a recognised HTTP authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route<'a> {
    /// Forward to this site's loopback port.
    Proxy(&'a Site),
    /// Redirect to the primary host of this site, preserving the path and query.
    Redirect(&'a Site),
}

/// An immutable index of the names in one configuration.
#[derive(Debug)]
pub struct Router<'a> {
    config: Cow<'a, Config>,
    names: HashMap<String, Target>,
    /// The trusted proxies of every site.
    proxies: Vec<Network>,
    hsts: Vec<HeaderValue>,
    rates: Vec<Rules>,
}

/// What a name selects, by position in the configuration.
#[derive(Debug, Clone, Copy)]
enum Target {
    Site(usize),
    Redirect(usize),
}

impl<'a> Router<'a> {
    /// Build the index for a complete revision.
    ///
    /// # Errors
    ///
    /// Returns the validation error if a site is invalid or names overlap.
    pub fn new(config: &'a Config) -> Result<Self, ConfigError> {
        Self::index(Cow::Borrowed(config), None)
    }

    fn index(config: Cow<'a, Config>, last: Option<&Router<'_>>) -> Result<Self, ConfigError> {
        config.validate()?;
        let mut names = HashMap::new();
        for (index, site) in config.sites.iter().enumerate() {
            for host in site.hosts() {
                names.insert(host.to_ascii_lowercase(), Target::Site(index));
            }
            for host in &site.redirect_from {
                names.insert(host.to_ascii_lowercase(), Target::Redirect(index));
            }
        }
        let proxies = config.proxies();
        let hsts = config
            .sites
            .iter()
            .map(|site| crate::response::hsts(site.response.hsts_seconds))
            .collect();
        let rates = Rules::index(&config, last.map(|r| (r.config(), r.rates.as_slice())));
        Ok(Self {
            config,
            names,
            proxies,
            hsts,
            rates,
        })
    }

    /// The complete revision behind the routes.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Settings that do not depend on the site.
    pub fn server(&self) -> &Server {
        &self.config.server
    }

    /// Whether any site trusts this address as a proxy. A connection has no site yet when
    /// Pitu accepts it.
    pub fn is_proxy(&self, address: IpAddr) -> bool {
        self.proxies.iter().any(|range| range.contains(address))
    }

    /// Resolve the text of a Host header. Unknown and malformed names return
    /// `None`, so they can never fall through to another site.
    pub fn resolve(&self, authority: &str) -> Option<Route<'_>> {
        self.route(&Authority::parse(authority)?)
    }

    /// Resolve an authority that was already parsed. Its port is ignored.
    pub fn route(&self, authority: &Authority<'_>) -> Option<Route<'_>> {
        self.with_rules(authority).map(|(route, ..)| route)
    }

    pub(crate) fn with_rules(
        &self,
        authority: &Authority<'_>,
    ) -> Option<(Route<'_>, &HeaderValue, &Rules)> {
        let target = *self.names.get(authority.host())?;
        let (Target::Site(index) | Target::Redirect(index)) = target;
        let site = self.config.sites.get(index)?;
        let route = match target {
            Target::Site(_) => Route::Proxy(site),
            Target::Redirect(_) => Route::Redirect(site),
        };
        Some((route, self.hsts.get(index)?, self.rates.get(index)?))
    }
}

impl Router<'static> {
    /// Build an index that keeps its configuration, for use across threads.
    ///
    /// # Errors
    ///
    /// Returns the validation error if a site is invalid or names overlap.
    pub fn owned(config: Config) -> Result<Self, ConfigError> {
        Self::index(Cow::Owned(config), None)
    }

    pub(crate) fn replacing(config: Config, last: &Self) -> Result<Self, ConfigError> {
        Self::index(Cow::Owned(config), Some(last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::Destination;

    #[test]
    fn routes_primary_names_and_aliases_to_the_configured_port() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        for name in ["example.com", "EXAMPLE.org.:443", "Example.Com:80"] {
            assert_eq!(router.resolve(name), Some(Route::Proxy(&config.sites[0])));
        }
        let Some(Route::Proxy(site)) = router.resolve("shop.example.com") else {
            panic!("expected the shop site");
        };
        assert_eq!(
            Destination::from(site).upstream().unwrap().to_string(),
            "127.0.0.1:8002"
        );
    }

    #[test]
    fn redirects_only_the_configured_names() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        assert_eq!(
            router.resolve("WWW.example.com:443"),
            Some(Route::Redirect(&config.sites[0]))
        );
        assert_eq!(router.resolve("www.example.org"), None);
        assert_eq!(router.resolve("www.shop.example.com"), None);
    }

    #[test]
    fn no_implicit_default_site() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        for name in [
            "",
            "other.example.com",
            "example.com:0",
            "example.com:",
            "example.com:+80",
            "example.com:65536",
            "example.com:80:80",
            "example.com/path",
            "user@example.com",
        ] {
            assert_eq!(router.resolve(name), None, "{name}");
        }
    }

    #[test]
    fn validates_in_memory_changes_before_indexing() {
        let mut config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        config.sites[1].host = "EXAMPLE.org".into();
        assert!(Router::new(&config).is_err());
    }
}
