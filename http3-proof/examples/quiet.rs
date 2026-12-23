//! A server that only keeps QUIC connections, to compare the memory of libraries.
//!
//! ```text
//! quiet pitu.toml certificates 127.0.0.1:8443
//! ```
//!
//! There is no HTTP/3 and none of our own code, and the settings are those of the proof.
//! For noq, add it to the dependencies and write `use noq as quic` below.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::live::Live;
use quinn as quic;
use rustls::ServerConfig;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let mut next = || arguments.next().ok_or("an argument is missing");
    let config = Config::load(&PathBuf::from(next()?))?;
    let folder = Folder::new(next()?.into())?;
    let address = next()?.parse()?;
    let (live, _) = Live::with_certificates(config, folder)?;
    let live = live.current();
    let certificate = live.certificates().of_site("shop");
    let certificate = certificate.ok_or("there is no certificate for `shop`")?;
    let mut tls = ServerConfig::clone(certificate.settings(None));
    tls.alpn_protocols = vec![b"h3".to_vec()];

    let mut transport = quic::TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(100_u32.into())
        .max_concurrent_uni_streams(8_u32.into())
        .stream_receive_window((64 * 1024_u32).into())
        .receive_window((1024 * 1024_u32).into())
        .send_window(1024 * 1024)
        .max_idle_timeout(Some(Duration::from_secs(60).try_into()?))
        .datagram_receive_buffer_size(None);
    let crypto = quic::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut config = quic::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(Arc::new(transport));

    let endpoint = quic::Endpoint::server(config, address)?;
    let mut open = Vec::new();
    while let Some(incoming) = endpoint.accept().await {
        if let Ok(connection) = incoming.await {
            open.push(connection);
        }
    }
    Ok(())
}
