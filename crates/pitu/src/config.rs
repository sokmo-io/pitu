//! Typed site configuration shared with the Sokmo agent.
//!
//! Read a complete revision with [`Config::load`] before building routes.

pub use pitu_config::{
    Acme, ApplicationClient, Config, ConfigError, Limits, LoadError, Location, Server, Site,
    VisitorEngine, check_overlap, open_without_waiting,
};
