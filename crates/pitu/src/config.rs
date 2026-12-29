//! Typed site configuration shared with the Sokmo agent.
//!
//! Read a complete revision with [`Config::load`] before building routes.

pub use pitu_config::{
    Access, Acme, ApplicationClient, Config, ConfigError, Limits, LoadError, Location, Network,
    PathRule, Php, ProxyHeader, Rate, Response, Server, Site, Source, TrustedProxies,
    VisitorEngine, check_overlap, counted, is_near, open_without_waiting, paths,
};
