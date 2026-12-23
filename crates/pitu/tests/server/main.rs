//! The server on real sockets, between plain test clients and applications.
//!
//! Neither side uses an HTTP library, so a mistake in the engine or in how
//! Pitu uses it cannot hide itself. `server_pitu_http` runs the same tests with
//! the other client for applications.

include!("modules.rs");
