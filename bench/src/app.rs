//! Everything the two engines share: configuration, decisions and release state.

use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use http::uri::PathAndQuery;
use http::{HeaderMap, StatusCode, Uri};
use pitu::config::Config;
use pitu::routing::{Route, Router};
use rustls::server::ResolvesServerCertUsingSni;

use crate::Error;
use crate::health::Health;
use crate::options::Options;
use crate::releases::{Lease, Outcome, Releases};
use crate::request::{Rewrite, authority};
use crate::tls;

const HEALTH_LIMIT: Duration = Duration::from_secs(2);

/// Upstream settings that both engines apply, so neither benefits from its defaults.
pub mod upstream {
    use std::time::Duration;

    /// Limit for a loopback connection.
    pub const CONNECT_LIMIT: Duration = Duration::from_secs(2);
    /// How long an unused connection stays open.
    pub const IDLE_LIMIT: Duration = Duration::from_secs(30);
    /// Unused connections to keep.
    pub const MAX_IDLE: usize = 1024;
}

/// What to do with one request.
#[derive(Debug)]
pub enum Decision {
    /// Answer with an empty response.
    Refuse(StatusCode),
    /// Send the client to this URL.
    Redirect(String),
    /// Send the request to the leased release after changing its headers.
    Proxy(Lease, Rewrite),
}

/// State for one prototype process.
#[derive(Debug)]
pub struct App {
    router: Router<'static>,
    releases: Releases,
    health: Health,
    port: u16,
    drain: Duration,
    /// Unix socket for release switches.
    pub control: PathBuf,
    /// Certificates by server name.
    pub certificates: Arc<ResolvesServerCertUsingSni>,
}

impl App {
    /// Load the configuration and certificates.
    ///
    /// # Errors
    ///
    /// Returns an error if a file is missing or invalid.
    pub fn load(options: &Options) -> Result<Arc<Self>, Error> {
        // The router borrows the configuration, which lasts as long as the process.
        let config: &'static Config = Box::leak(Box::new(Config::parse(&fs::read_to_string(
            &options.config,
        )?)?));
        Ok(Arc::new(Self {
            router: Router::new(config)?,
            releases: Releases::new(config),
            health: Health {
                listen: options.listen,
                tls: tls::client_config(config, &options.certificates, b"http/1.1")?,
                limit: HEALTH_LIMIT,
            },
            port: options.listen.port(),
            drain: options.drain,
            control: options.control.clone(),
            certificates: tls::certificates(config, &options.certificates)?,
        }))
    }

    /// Route one request.
    pub fn decide(&self, uri: &Uri, headers: &HeaderMap, client: IpAddr) -> Decision {
        let authority = match authority(uri, headers) {
            Ok(authority) => authority,
            Err(status) => return Decision::Refuse(status),
        };
        match self.router.resolve(authority) {
            None => Decision::Refuse(StatusCode::MISDIRECTED_REQUEST),
            Some(Route::Redirect(site)) => {
                let path = uri
                    .path_and_query()
                    .map(PathAndQuery::as_str)
                    .filter(|path| path.starts_with('/'))
                    .unwrap_or("/");
                Decision::Redirect(format!("https://{}{path}", site.host))
            }
            Some(Route::Proxy(site)) => match Rewrite::new(headers, authority, client, self.port) {
                Ok(rewrite) => self
                    .releases
                    .lease(&site.host)
                    .map_or(Decision::Refuse(StatusCode::BAD_GATEWAY), |lease| {
                        Decision::Proxy(lease, rewrite)
                    }),
                Err(status) => Decision::Refuse(status),
            },
        }
    }

    /// Switch a site to the application on `port`.
    pub async fn switch(&self, host: &str, port: u16) -> Outcome {
        self.releases
            .switch(host, port, &self.health, self.drain)
            .await
    }
}
