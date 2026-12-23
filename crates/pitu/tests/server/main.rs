//! The server on real sockets, between plain test clients and applications.
//!
//! Neither side uses an HTTP library, so a mistake in the engine or in how
//! Pitu uses it cannot hide itself. Three other programs run the same tests:
//! `server_pitu_http` with the other client for applications, `server_visitor` with the
//! other engine for visitors, and `server_visitor_pitu_http` with both.

include!("modules.rs");
