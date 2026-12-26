//! Configuration of the servers that Pitu is compared with.
//!
//! The templates in `bench/servers/` explain each setting.

use std::net::SocketAddr;
use std::path::Path;

use pitu::config::Config;

use crate::app::upstream::{IDLE_LIMIT, MAX_IDLE};

/// What a configuration needs to know about one run.
#[derive(Debug, Clone, Copy)]
pub struct Setup<'a> {
    /// Sites with their certificates in `directory`.
    pub sites: &'a Config,
    /// Working directory of the server.
    pub directory: &'a Path,
    /// Address of the TLS listener.
    pub listen: SocketAddr,
    /// Threads or processes that serve traffic.
    pub threads: usize,
    /// The first site's port, which a release switch changes.
    pub active: u16,
}

impl Setup<'_> {
    /// Configuration for nginx.
    pub fn nginx(&self) -> String {
        // nginx shares connections between its processes this way only on Linux.
        let reuseport = if cfg!(target_os = "linux") {
            " reuseport"
        } else {
            ""
        };
        self.render(
            include_str!("../servers/nginx.conf"),
            include_str!("../servers/nginx-site.conf"),
        )
        .replace("@reuseport@", reuseport)
    }

    /// Configuration for Caddy.
    pub fn caddy(&self) -> String {
        self.render(
            include_str!("../servers/Caddyfile"),
            include_str!("../servers/Caddyfile-site"),
        )
    }

    fn render(&self, server: &str, site: &str) -> String {
        let sites: String = (0..)
            .zip(&self.sites.sites)
            .map(|(index, entry)| {
                let port = match entry.port {
                    Some(port) if index > 0 => port,
                    _ => self.active,
                };
                site.replace("@host@", &entry.host)
                    .replace("@port@", &port.to_string())
            })
            .collect();
        server
            .replace("@sites@", &sites)
            .replace("@directory@", &self.directory.display().to_string())
            .replace("@listen@", &self.listen.to_string())
            .replace("@listen_ip@", &self.listen.ip().to_string())
            .replace("@listen_port@", &self.listen.port().to_string())
            .replace("@threads@", &self.threads.to_string())
            .replace("@idle@", &MAX_IDLE.to_string())
            .replace("@idle_seconds@", &IDLE_LIMIT.as_secs().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_complete_and_only_the_first_site_moves() {
        let sites = Config::parse(
            "[[sites]]\nhost = 'example.com'\nport = 8001\n\
             [[sites]]\nhost = 'shop.example.com'\nport = 8002",
        )
        .unwrap();
        let setup = Setup {
            sites: &sites,
            directory: Path::new("/run/bench"),
            listen: "192.0.2.1:8443".parse().unwrap(),
            threads: 2,
            active: 8101,
        };
        for text in [setup.nginx(), setup.caddy()] {
            let comments = |line: &&str| !line.trim_start().starts_with('#');
            assert!(
                text.lines()
                    .filter(comments)
                    .all(|line| !line.contains('@'))
            );
            assert!(text.contains("127.0.0.1:8101") && text.contains("127.0.0.1:8002"));
            assert!(!text.contains("127.0.0.1:8001"));
            assert!(text.contains("/run/bench/shop.example.com.pem"));
        }
    }
}
