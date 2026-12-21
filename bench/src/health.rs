//! The `/up` checks a release must pass.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use http::{Method, StatusCode};
use rustls::ClientConfig;
use tokio::time::timeout;

use crate::Error;
use crate::client::{Connection, Target, empty};
use crate::releases::Checks;

/// Checks releases over loopback, trusting only the sites' own certificates.
#[derive(Debug)]
pub struct Health {
    /// Public listener of this server.
    pub listen: SocketAddr,
    /// Trusts the certificates in use.
    pub tls: Arc<ClientConfig>,
    /// Limit for one check, including the connection.
    pub limit: Duration,
}

impl Health {
    async fn check(&self, target: Target, host: &str) -> Result<(), String> {
        let request = async {
            let mut connection = Connection::open(&target).await?;
            let request = connection
                .request(&Method::GET, host, "/up")
                .body(empty())?;
            Ok::<_, Error>(connection.send(request).await?.status())
        };
        match timeout(self.limit, request).await {
            Ok(Ok(StatusCode::OK)) => Ok(()),
            Ok(Ok(status)) => Err(format!("/up returned {status}")),
            Ok(Err(error)) => Err(format!("/up failed: {error}")),
            Err(_) => Err(format!("/up took longer than {:?}", self.limit)),
        }
    }
}

impl Checks for Health {
    async fn candidate(&self, host: &str, port: u16) -> Result<(), String> {
        let target = Target::plain(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        self.check(target, host).await
    }

    async fn route(&self, host: &str) -> Result<(), String> {
        let target = Target::tls(self.listen, host, &self.tls).map_err(|e| e.to_string())?;
        self.check(target, host).await
    }
}
