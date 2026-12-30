//! Requests from visitors that break the rules, and the same bytes for hyper and nginx.

mod against_hyper;
#[cfg(unix)]
mod against_nginx;
mod connection;
mod hostile;
mod invariants;
mod rfc9112;
mod rules;
