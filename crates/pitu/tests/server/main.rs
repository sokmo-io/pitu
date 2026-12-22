//! The server on real sockets, between plain test clients and applications.
//!
//! Neither side uses an HTTP library, so a mistake in the engine or in how
//! Pitu uses it cannot hide itself.

mod command;
mod cores;
mod failures;
mod limits;
mod raw;
mod shutdown;
mod streaming;
mod support;
mod waiting;
