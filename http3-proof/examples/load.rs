//! Sends requests to the proof, or keeps quiet connections open.
//!
//! ```text
//! load ask 127.0.0.1:8443 shop.crt shop.example.com / 8 16 10
//! load hold 127.0.0.1:8443 shop.crt shop.example.com 1000 30
//! ```
//!
//! `ask` has a path, connections, requests at once for each, and seconds. `hold` has
//! connections, each with one request, and seconds. `bare` is the same without HTTP/3,
//! for the example `quiet`. One thread does all of it, on the same machine as the
//! server, so the numbers only show a direction.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use h3::client::SendRequest;
use h3_quinn::OpenStreams;
use http::Request;
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ClientConfig, Connection, Endpoint, TransportConfig};
use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::task::JoinSet;
use tokio::time::sleep;

type Failure = Box<dyn Error + Send + Sync>;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Failure> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [
            "ask",
            address,
            certificate,
            host,
            path,
            connections,
            streams,
            seconds,
        ] => {
            let target = Target::new(address, certificate, host)?;
            let uri = format!("https://{host}{path}");
            let time = Duration::from_secs(seconds.parse()?);
            ask(&target, &uri, connections.parse()?, streams.parse()?, time).await
        }
        ["hold", address, certificate, host, connections, seconds] => {
            let target = Target::new(address, certificate, host)?;
            let time = Duration::from_secs(seconds.parse()?);
            hold(&target, connections.parse()?, time).await
        }
        ["bare", address, certificate, host, connections, seconds] => {
            let target = Target::new(address, certificate, host)?;
            let mut open = Vec::new();
            for _ in 0..connections.parse()? {
                open.push(target.connect().await?);
            }
            println!("{} open", open.len());
            sleep(Duration::from_secs(seconds.parse()?)).await;
            Ok(())
        }
        _ => Err("see the comment at the start of examples/load.rs".into()),
    }
}

struct Target {
    endpoint: Endpoint,
    address: SocketAddr,
    host: String,
}

impl Target {
    fn new(address: &str, certificate: &str, host: &str) -> Result<Self, Failure> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_file(certificate)?)?;
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        let mut transport = TransportConfig::default();
        transport.max_idle_timeout(Some(Duration::from_secs(120).try_into()?));
        config.transport_config(Arc::new(transport));
        let mut endpoint = Endpoint::client((Ipv4Addr::LOCALHOST, 0).into())?;
        endpoint.set_default_client_config(config);
        Ok(Self {
            endpoint,
            address: address.parse()?,
            host: host.to_owned(),
        })
    }

    async fn connect(&self) -> Result<Connection, Failure> {
        Ok(self.endpoint.connect(self.address, &self.host)?.await?)
    }

    async fn open(&self) -> Result<(Connection, SendRequest<OpenStreams, Bytes>), Failure> {
        let connection = self.connect().await?;
        let quic = h3_quinn::Connection::new(connection.clone());
        let (mut driver, requests) = h3::client::new(quic).await?;
        tokio::spawn(async move { std::future::poll_fn(|cx| driver.poll_close(cx)).await });
        Ok((connection, requests))
    }
}

async fn one(requests: &mut SendRequest<OpenStreams, Bytes>, uri: &str) -> Result<usize, Failure> {
    let mut stream = requests.send_request(Request::get(uri).body(())?).await?;
    stream.finish().await?;
    let status = stream.recv_response().await?.status();
    if status != 200 {
        return Err(format!("the answer was {status}").into());
    }
    let mut bytes = 0;
    while let Some(part) = stream.recv_data().await? {
        bytes += part.remaining();
    }
    Ok(bytes)
}

async fn ask(
    target: &Target,
    uri: &str,
    connections: usize,
    streams: usize,
    time: Duration,
) -> Result<(), Failure> {
    let mut open = Vec::new();
    for _ in 0..connections {
        open.push(target.open().await?);
    }
    let start = Instant::now();
    let mut tasks = JoinSet::new();
    for (_, requests) in &open {
        for _ in 0..streams {
            let (mut requests, uri) = (requests.clone(), uri.to_owned());
            tasks.spawn(async move {
                let (mut count, mut bytes) = (0_u32, 0);
                while start.elapsed() < time {
                    bytes += one(&mut requests, &uri).await?;
                    count += 1;
                }
                Ok::<_, Failure>((count, bytes))
            });
        }
    }
    let (mut count, mut bytes) = (0, 0);
    while let Some(ended) = tasks.join_next().await {
        let ended = ended??;
        count += ended.0;
        bytes += ended.1;
    }
    let seconds = start.elapsed().as_secs_f64();
    #[allow(clippy::cast_precision_loss, reason = "only for people")]
    let mib = bytes as f64 / 1_048_576.0 / seconds;
    println!(
        "{:.0} requests/s, {mib:.1} MiB/s",
        f64::from(count) / seconds
    );
    Ok(())
}

async fn hold(target: &Target, connections: usize, time: Duration) -> Result<(), Failure> {
    let start = Instant::now();
    let mut open = Vec::new();
    let uri = format!("https://{}/", target.host);
    for _ in 0..connections {
        let (connection, mut requests) = target.open().await?;
        one(&mut requests, &uri).await?;
        open.push((connection, requests));
    }
    println!("{connections} open after {:?}", start.elapsed());
    sleep(time).await;
    let lost = open
        .iter()
        .filter(|(connection, _)| connection.close_reason().is_some());
    println!("{} lost", lost.count());
    Ok(())
}
