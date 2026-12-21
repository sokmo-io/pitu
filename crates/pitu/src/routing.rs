//! Exact host routing for a single configuration revision.

use std::collections::HashMap;

use crate::config::{Config, Site};

/// A decision for a recognised HTTP authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route<'a> {
    /// Forward to this site's loopback port.
    Proxy(&'a Site),
    /// Redirect to the configured primary host, preserving the path and query.
    Redirect(&'a str),
}

/// An immutable index that borrows the sites in a configuration.
#[derive(Debug)]
pub struct Router<'a> {
    routes: HashMap<String, Route<'a>>,
}

impl<'a> Router<'a> {
    /// Build the index for a complete revision.
    ///
    /// # Errors
    ///
    /// Returns the validation error if a site is invalid or names overlap.
    pub fn new(config: &'a Config) -> Result<Self, String> {
        config.validate()?;
        let mut routes = HashMap::new();
        for site in &config.sites {
            for host in site.hosts() {
                routes.insert(host.to_ascii_lowercase(), Route::Proxy(site));
            }
            if let Some(www) = site.www_host() {
                routes.insert(www.to_ascii_lowercase(), Route::Redirect(&site.host));
            }
        }
        Ok(Self { routes })
    }

    /// Resolve a Host header or HTTP authority. Unknown and malformed names
    /// return `None`, so they can never fall through to another site.
    pub fn resolve(&self, authority: &str) -> Option<Route<'a>> {
        let host = match authority.split_once(':') {
            Some((host, port)) => {
                if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
                    return None;
                }
                host
            }
            None => authority,
        };
        let host = host.strip_suffix('.').unwrap_or(host);
        // Most authorities are already lower case. Avoid allocating on that path.
        if host.bytes().any(|b| b.is_ascii_uppercase()) {
            self.routes.get(&host.to_ascii_lowercase()).copied()
        } else {
            self.routes.get(host).copied()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::upstream;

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
        assert_eq!(upstream(site).to_string(), "127.0.0.1:8002");
    }

    #[test]
    fn redirects_only_the_configured_www_name() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        let router = Router::new(&config).unwrap();
        assert_eq!(
            router.resolve("WWW.example.com:443"),
            Some(Route::Redirect("example.com"))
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
