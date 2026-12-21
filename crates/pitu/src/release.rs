//! Planned release switches driven by the Sokmo agent.
//!
//! Start draining the old connection pool while it can still serve traffic.
//! Probe the candidate's /up endpoint before publishing its port. Keep the
//! old release available for rollback until the new route passes verification.
