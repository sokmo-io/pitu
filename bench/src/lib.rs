//! Phase 0 prototypes of Pitu's data path on two engines.
//!
//! This crate is experimental and is never published. [`hyper_engine`] and
//! [`pingora_engine`] serve the same configuration with the same certificates,
//! routing decisions and release state, so a benchmark compares the engines
//! and not the features around them.

pub mod app;
pub mod backend;
pub mod client;
pub mod control;
pub mod health;
pub mod hyper_engine;
pub mod load;
pub mod machine;
pub mod options;
pub mod pingora_engine;
pub mod process;
pub mod releases;
pub mod remote;
pub mod request;
pub mod servers;
pub mod tls;

/// Any failure while starting a prototype or running a scenario.
pub type Error = Box<dyn std::error::Error + Send + Sync>;
