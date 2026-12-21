//! Upstream selection for the planned Pingora proxy.
//!
//! Only the port comes from the site. The request cannot select an address.

use std::net::{Ipv4Addr, SocketAddrV4};

use crate::config::Site;

/// Resolve a validated site to its local application server.
pub fn upstream(site: &Site) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, site.port)
}
