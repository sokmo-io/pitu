//! The data path built on Pingora, with its rustls back end.

use std::net::Ipv4Addr;
use std::sync::Arc;

use async_trait::async_trait;
use http::{StatusCode, header};
use pingora_core::listeners::tls::TlsSettings;
use pingora_core::server::configuration::ServerConf;
use pingora_core::server::{Server, ShutdownWatch};
use pingora_core::services::background::{BackgroundService, background_service};
use pingora_core::upstreams::peer::{HttpPeer, HttpUpstreamRequestPolicy};
use pingora_core::{Error as PingoraError, ErrorType, Result};
use pingora_http::{RequestHeader, ResponseHeader};
use pingora_proxy::{ProxyHttp, Session, http_proxy_service};

use crate::app::{App, Decision, upstream};
use crate::options::Options;
use crate::releases::Lease;
use crate::request::Rewrite;
use crate::{Error, control, tls};

struct Gateway(Arc<App>);

struct Control(Arc<App>);

/// Serve until the process is stopped.
///
/// # Errors
///
/// Returns an error if the configuration or certificates are invalid.
pub fn run(options: &Options) -> Result<(), Error> {
    tls::install_provider();
    let app = App::load(options)?;
    let configuration = ServerConf {
        threads: options.threads,
        upstream_keepalive_pool_size: upstream::MAX_IDLE,
        ..ServerConf::default()
    };
    let mut server = Server::new_with_opt_and_conf(None, configuration);
    server.bootstrap();

    // The paths are unused once a resolver is set.
    let mut tls = TlsSettings::intermediate("", "")?;
    tls.set_cert_resolver(Arc::clone(&app.certificates) as _);
    tls.enable_h2();
    let mut proxy = http_proxy_service(&server.configuration, Gateway(Arc::clone(&app)));
    proxy.add_tls_with_settings(&options.listen.to_string(), None, tls);

    server.add_service(proxy);
    server.add_service(background_service("control", Control(app)));
    server.run_forever()
}

#[async_trait]
impl BackgroundService for Control {
    async fn start(&self, _shutdown: ShutdownWatch) {
        if let Err(error) = control::serve(Arc::clone(&self.0)).await {
            eprintln!("control socket failed: {error}");
        }
    }
}

#[async_trait]
impl ProxyHttp for Gateway {
    type CTX = Option<(Lease, Rewrite)>;

    fn new_ctx(&self) -> Self::CTX {
        None
    }

    async fn request_filter(&self, session: &mut Session, context: &mut Self::CTX) -> Result<bool> {
        let client = session
            .client_addr()
            .and_then(|address| address.as_inet())
            .ok_or_else(|| PingoraError::explain(ErrorType::InternalError, "no client address"))?
            .ip();
        let request = session.req_header();
        let mut response = match self.0.decide(&request.uri, &request.headers, client) {
            Decision::Proxy(lease, rewrite) => {
                *context = Some((lease, rewrite));
                return Ok(false);
            }
            Decision::Refuse(status) => ResponseHeader::build(status, None)?,
            Decision::Redirect(location) => {
                let mut response = ResponseHeader::build(StatusCode::PERMANENT_REDIRECT, None)?;
                response.insert_header(header::LOCATION, location)?;
                response
            }
        };
        response.set_content_length(0)?;
        session
            .write_response_header(Box::new(response), true)
            .await?;
        Ok(true)
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        context: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let (lease, _) = context
            .as_ref()
            .ok_or_else(|| PingoraError::explain(ErrorType::InternalError, "no release"))?;
        let address = (Ipv4Addr::LOCALHOST, lease.release().port);
        let mut peer = HttpPeer::new(address, false, String::new());
        peer.group_key = lease.release().id;
        peer.options.connection_timeout = Some(upstream::CONNECT_LIMIT);
        peer.options.idle_timeout = Some(upstream::IDLE_LIMIT);
        peer.options.http_upstream_request_policy = HttpUpstreamRequestPolicy::deny_upgrades();
        Ok(Box::new(peer))
    }

    async fn upstream_request_filter(
        &self,
        _session: &mut Session,
        request: &mut RequestHeader,
        context: &mut Self::CTX,
    ) -> Result<()> {
        let Some((_, rewrite)) = context else {
            return Ok(());
        };
        for name in &rewrite.remove {
            request.remove_header(name);
        }
        // A retry runs this filter again, so the values stay in the context.
        for (name, value) in &rewrite.set {
            request.insert_header(name, value)?;
        }
        Ok(())
    }
}
