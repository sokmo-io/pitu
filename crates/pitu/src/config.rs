//! Typed site configuration shared with the Sokmo agent.
//!
//! Read a complete revision with [`Config::load`] before building routes.

pub use pitu_config::{
    Access, Acme, ApplicationClient, Config, ConfigError, Limits, LoadError, Location, Maintenance,
    Network, PathRule, Php, ProxyHeader, Rate, Response, Server, Site, Source, TrustedProxies,
    VisitorEngine, check_overlap, counted, is_near, open_without_waiting, paths,
};

/// All maintenance page problems, in site order, for an ordinary file check.
pub fn page_problems(config: &Config) -> Vec<ConfigError> {
    crate::maintenance::Pages::load(config).problems
}

/// Read the same pages that a start or reload needs.
///
/// # Errors
///
/// A page cannot be read safely or exceeds the size limit.
pub fn check_pages(config: &Config) -> Result<(), ConfigError> {
    crate::maintenance::Pages::load(config)
        .require_all()
        .map(drop)
}
