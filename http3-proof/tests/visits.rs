//! Visits over real sockets, with another HTTP/3 client than our own.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, Bytes};
use h3::client::SendRequest;
use h3_quinn::OpenStreams;
use http::Request;
use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::live::Live;
use pitu_http::http3::Code;
use pitu_http::http3::frame::write_headers;
use pitu_http::http3::qpack::Section;
use pitu_http3_proof::{MOST_UNPROVEN, Server, Settings};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ClientConfig, Connection, ConnectionError, Endpoint, VarInt};
use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::CertificateDer;
use tokio::time::timeout;

#[allow(dead_code, reason = "these tests need one kind of certificate")]
#[path = "../../crates/pitu/tests/issue/mod.rs"]
mod issue;

const CONFIG: &str = r#"
    [server]
    http = ["127.0.0.1:8080"]
    https = ["127.0.0.1:8443"]

    [[sites]]
    id = "shop"
    host = "shop.example.com"
    port = 8001

    [[sites]]
    id = "blog"
    host = "blog.example.com"
    port = 8002
"#;

/// A folder with certificates that is removed at the end.
struct Site {
    folder: PathBuf,
    live: Arc<Live>,
}

impl Site {
    fn new(name: &str) -> (Self, Vec<u8>) {
        let folder = std::env::temp_dir().join(format!("pitu-http3-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("pitu.toml"), CONFIG).unwrap();
        let certificate = write_certificate(&folder);
        let config = Config::parse(CONFIG).unwrap();
        let read = Folder::new(folder.clone()).unwrap();
        let (live, _) = Live::with_certificates(config, read).unwrap();
        let live = Arc::new(live);
        (Self { folder, live }, certificate)
    }

    fn serve(&self, cores: u8, most_unproven: usize) -> Server {
        let address = (Ipv4Addr::LOCALHOST, 0).into();
        let settings = Settings {
            cores,
            most_unproven,
        };
        Server::start(address, &self.live, settings).unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn write_certificate(folder: &std::path::Path) -> Vec<u8> {
    let (der, certificate, key) = issue::issue(&issue::KINDS[0], &["shop.example.com"]);
    let file = folder.join("shop.key");
    fs::write(&file, key).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(folder.join("shop.crt"), certificate).unwrap();
    der
}

fn local() -> UdpSocket {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

/// A client that trusts one certificate.
fn client(certificate: Vec<u8>) -> Endpoint {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(certificate)).unwrap();
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
    let mut endpoint = Endpoint::client((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    endpoint.set_default_client_config(config);
    endpoint
}

struct Visitor {
    connection: Connection,
    requests: SendRequest<OpenStreams, Bytes>,
}

impl Visitor {
    async fn open(endpoint: &Endpoint, address: SocketAddr) -> Self {
        let connecting = endpoint.connect(address, "shop.example.com").unwrap();
        let connection = connecting.await.unwrap();
        let quic = h3_quinn::Connection::new(connection.clone());
        let (mut driver, requests) = h3::client::new(quic).await.unwrap();
        tokio::spawn(async move { std::future::poll_fn(|cx| driver.poll_close(cx)).await });
        Self {
            connection,
            requests,
        }
    }

    async fn ask(&mut self, uri: &str, body: &[u8]) -> (u16, String) {
        let request = Request::post(uri).header("cookie", "a=b").body(()).unwrap();
        let mut stream = self.requests.send_request(request).await.unwrap();
        if !body.is_empty() {
            stream
                .send_data(Bytes::copy_from_slice(body))
                .await
                .unwrap();
        }
        stream.finish().await.unwrap();
        let status = stream.recv_response().await.unwrap().status();
        let mut text = Vec::new();
        while let Some(mut part) = stream.recv_data().await.unwrap() {
            text.extend_from_slice(&part.copy_to_bytes(part.remaining()));
        }
        (status.as_u16(), String::from_utf8(text).unwrap())
    }
}

/// The core that served a request, from its text.
fn core(text: &str) -> &str {
    text.lines().last().unwrap()
}

#[tokio::test]
async fn a_request_with_a_body() {
    let (site, certificate) = Site::new("request");
    let server = site.serve(1, MOST_UNPROVEN);
    let mut visitor = Visitor::open(&client(certificate), server.address()).await;
    let body = vec![7; 300_000];
    let (status, text) = visitor.ask("https://shop.example.com/up?a=1", &body).await;
    assert_eq!(status, 200);
    let own = visitor.connection.local_ip();
    assert!(own.is_none_or(|own| own.is_loopback()));
    assert!(text.starts_with("POST shop.example.com/up?a=1\nbody 300000 from 127.0.0.1:"));

    let (status, text) = visitor
        .ask("https://shop.example.com/bytes/3000000", b"")
        .await;
    assert_eq!((status, text.len()), (200, 3_000_000));

    // The certificate is for another site, and the visitor opens another connection.
    let (status, _) = visitor.ask("https://blog.example.com/", b"").await;
    assert_eq!(status, 421);
}

#[tokio::test]
async fn connections_are_spread_and_stay_after_a_change_of_network() {
    let (site, certificate) = Site::new("network");
    let server = site.serve(4, MOST_UNPROVEN);
    let endpoint = client(certificate);
    let mut visitors = Vec::new();
    for _ in 0..12 {
        visitors.push(Visitor::open(&endpoint, server.address()).await);
    }
    assert_eq!(server.connections(), [3; 4]);

    let mut before = Vec::new();
    for visitor in &mut visitors {
        before.push(visitor.ask("https://shop.example.com/", b"").await.1);
    }
    for _ in 0..3 {
        endpoint.rebind(local()).unwrap();
        for (visitor, before) in visitors.iter_mut().zip(&mut before) {
            let ask = visitor.ask("https://shop.example.com/", b"");
            let (status, after) = timeout(Duration::from_secs(5), ask).await.unwrap();
            assert_eq!(status, 200);
            assert_eq!(core(&after), core(before));
            // The new address is in the text.
            assert_ne!(after, *before);
            *before = after;
        }
    }
    assert_eq!(server.connections(), [3; 4]);
    assert_eq!(server.retries(), 0);
}

#[tokio::test]
async fn a_new_certificate_without_a_restart() {
    let (site, first) = Site::new("certificate");
    let server = site.serve(2, MOST_UNPROVEN);
    let mut early = Visitor::open(&client(first.clone()), server.address()).await;

    let second = write_certificate(&site.folder);
    site.live.reload(&site.folder.join("pitu.toml")).unwrap();
    let late = client(second);
    let mut late = Visitor::open(&late, server.address()).await;
    for visitor in [&mut early, &mut late] {
        let (status, _) = visitor.ask("https://shop.example.com/", b"").await;
        assert_eq!(status, 200);
    }
    // Nobody gets the first one any more.
    let endpoint = client(first);
    let refused = endpoint.connect(server.address(), "shop.example.com");
    assert!(refused.unwrap().await.is_err());
}

#[tokio::test]
async fn a_name_without_a_certificate_is_refused() {
    let (site, certificate) = Site::new("unknown");
    let server = site.serve(1, MOST_UNPROVEN);
    let endpoint = client(certificate);
    let refused = endpoint.connect(server.address(), "blog.example.com");
    let error = refused.unwrap().await.unwrap_err();
    assert!(
        matches!(error, ConnectionError::ConnectionClosed(_)),
        "{error}"
    );
}

#[tokio::test]
async fn an_address_can_be_proven_first() {
    let (site, certificate) = Site::new("retry");
    // No handshake may start without a proof.
    let server = site.serve(3, 0);
    let endpoint = client(certificate);
    for _ in 0..6 {
        let mut visitor = Visitor::open(&endpoint, server.address()).await;
        let (status, _) = visitor.ask("https://shop.example.com/", b"").await;
        assert_eq!(status, 200);
    }
    // A client that waits too long sends its first packet again, and gets one more.
    assert!(server.retries() >= 6, "{}", server.retries());
}

#[tokio::test]
async fn open_requests_end_before_a_stop() {
    let (site, certificate) = Site::new("stop");
    let server = site.serve(2, MOST_UNPROVEN);
    let endpoint = client(certificate);
    let mut visitor = Visitor::open(&endpoint, server.address()).await;
    let request = Request::post("https://shop.example.com/").body(()).unwrap();
    let mut open = visitor.requests.send_request(request).await.unwrap();
    open.send_data(Bytes::from_static(b"one")).await.unwrap();
    // The request is there before the stop.
    let (status, _) = visitor.ask("https://shop.example.com/", b"").await;
    assert_eq!(status, 200);

    server.stop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    open.send_data(Bytes::from_static(b"two")).await.unwrap();
    open.finish().await.unwrap();
    assert_eq!(open.recv_response().await.unwrap().status(), 200);
    let mut text = open.recv_data().await.unwrap().unwrap();
    let text = String::from_utf8(text.copy_to_bytes(text.remaining()).to_vec()).unwrap();
    assert!(text.contains("body 6 from"), "{text}");

    let end = visitor.connection.closed().await;
    assert_eq!(code(&end), Some(Code::NoError.value()));
    tokio::task::spawn_blocking(|| server.wait()).await.unwrap();
}

fn code(error: &ConnectionError) -> Option<u64> {
    match error {
        ConnectionError::ApplicationClosed(closed) => Some(closed.error_code.into_inner()),
        _ => None,
    }
}

/// Open a plain QUIC connection, send bytes on a new stream and see how it ends.
async fn send_raw(address: SocketAddr, certificate: Vec<u8>, bytes: &[u8]) -> Option<u64> {
    let endpoint = client(certificate);
    let connecting = endpoint.connect(address, "shop.example.com").unwrap();
    let connection = connecting.await.unwrap();
    let mut stream = connection.open_uni().await.unwrap();
    stream.write_all(bytes).await.unwrap();
    let end = timeout(Duration::from_secs(5), connection.closed()).await;
    code(&end.ok()?)
}

#[tokio::test]
async fn a_broken_rule_ends_the_connection() {
    let (site, certificate) = Site::new("rules");
    let server = site.serve(1, MOST_UNPROVEN);
    for (bytes, expected) in [
        (&[0, 0x21, 0][..], Code::MissingSettings),
        (&[0, 4, 2, 2, 0], Code::SettingsError),
        (&[0, 4, 0, 0, 0], Code::FrameUnexpected),
        (&[1], Code::StreamCreationError),
        (&[2, 0x3f, 0xbd, 1], Code::EncoderStreamError),
        (&[3, 0x84], Code::DecoderStreamError),
    ] {
        let end = send_raw(server.address(), certificate.clone(), bytes).await;
        assert_eq!(end, Some(expected.value()), "{expected}");
    }
}

#[tokio::test]
async fn headers_that_are_too_large() {
    let (site, certificate) = Site::new("large");
    let server = site.serve(1, MOST_UNPROVEN);
    let endpoint = client(certificate);
    let connecting = endpoint.connect(server.address(), "shop.example.com");
    let connection = connecting.unwrap().await.unwrap();

    // Two bytes for a header of 108. The packed headers are far below the limit.
    let mut head = Vec::new();
    let policy = b"script-src 'none'; object-src 'none'; base-uri 'none'";
    let mut section = Section::new(&mut head);
    for _ in 0..1_000 {
        section.field(b"content-security-policy", policy, false);
    }
    assert!(head.len() < 3_000);
    let mut request = Vec::new();
    write_headers(&head, &mut request);
    let (mut send, mut receive) = connection.open_bi().await.unwrap();
    send.write_all(&request).await.unwrap();
    let answer = receive.read_to_end(1_000).await.unwrap();
    // A HEADERS frame whose first header is a status of the static table.
    assert_eq!(answer[0], 1);
    assert!(answer.windows(3).any(|bytes| bytes == b"431"), "{answer:?}");
    // Only this request ended.
    connection.close(VarInt::from_u32(0), &[]);
}
