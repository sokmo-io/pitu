//! One set of scenarios that both prototypes must pass.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Response, StatusCode, header};
use http_body_util::BodyExt;
use http_body_util::channel::Channel;
use hyper::body::Incoming;
use pitu_bench::Error;
use pitu_bench::backend::{Backend, RELEASE};
use pitu_bench::client::{Connection, empty};
use pitu_bench::load::Plan;
use pitu_bench::process::{Prototype, Workspace};
use tokio::net::TcpListener;
use tokio::time::timeout;

const HYPER: &str = env!("CARGO_BIN_EXE_pitu-hyper");
const PINGORA: &str = env!("CARGO_BIN_EXE_pitu-pingora");

/// Long enough for a busy CI machine. No scenario waits this long when it passes.
const PATIENCE: Duration = Duration::from_secs(20);
const DRAIN: Duration = Duration::from_millis(500);
const ALWAYS_HEALTHY: usize = usize::MAX;

/// Run every scenario on both engines and both protocols.
macro_rules! scenarios {
    ($($scenario:ident),+ $(,)?) => {
        scenarios!(@engine hyper_h1, HYPER, "http/1.1", $($scenario),+);
        scenarios!(@engine hyper_h2, HYPER, "h2", $($scenario),+);
        scenarios!(@engine pingora_h1, PINGORA, "http/1.1", $($scenario),+);
        scenarios!(@engine pingora_h2, PINGORA, "h2", $($scenario),+);
    };
    (@engine $module:ident, $program:ident, $protocol:expr, $($scenario:ident),+) => {
        mod $module {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
                async fn $scenario() -> Result<(), super::Error> {
                    let gateway = super::Gateway::start(super::$program, $protocol).await?;
                    tokio::time::timeout(super::PATIENCE, super::$scenario(gateway)).await?
                }
            )+
        }
    };
}

scenarios!(
    routes_hosts_and_aliases_to_their_site,
    redirects_www_and_keeps_the_path_and_query,
    refuses_unknown_hosts_and_server_names,
    replaces_untrusted_forwarding_headers,
    removes_connection_headers,
    joins_split_cookies,
    streams_events_as_they_arrive,
    streams_request_bodies_in_both_directions,
    reports_an_unreachable_application,
    switches_with_a_request_in_flight,
    rejects_an_unhealthy_candidate,
    rolls_back_when_the_active_route_fails,
    switches_under_load_without_failures,
);

struct Release {
    port: u16,
    backend: Arc<Backend>,
}

impl Release {
    async fn start(name: &str, healthy_checks: usize) -> Result<Self, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let backend = Backend::new(name, healthy_checks);
        tokio::spawn(Arc::clone(&backend).serve(listener));
        Ok(Self { port, backend })
    }
}

/// A prototype in front of two sites, `example.com` and `shop.example.com`.
struct Gateway {
    program: &'static Path,
    prototype: Prototype,
    workspace: Workspace,
    protocol: &'static str,
    main: Release,
}

impl Gateway {
    async fn start(program: &'static str, protocol: &'static str) -> Result<Self, Error> {
        let program = Path::new(program);
        let main = Release::start("main-1", ALWAYS_HEALTHY).await?;
        let shop = Release::start("shop-1", ALWAYS_HEALTHY).await?;
        let config = format!(
            "[[sites]]\nhost = 'example.com'\naliases = ['example.org']\nredirect_from = ['www.example.com']\nport = {}\n\
             [[sites]]\nhost = 'shop.example.com'\nport = {}\n",
            main.port, shop.port
        );
        let workspace = Workspace::new(&directory(), &config)?;
        let prototype = Prototype::start(program, &workspace, 2, DRAIN).await?;
        Ok(Self {
            program,
            prototype,
            workspace,
            protocol,
            main,
        })
    }

    async fn connect(&self, host: &str) -> Result<Connection, Error> {
        let client = self.workspace.client(self.protocol)?;
        let connection = self.prototype.connect(host, &client).await?;
        assert_eq!(
            connection.version() == http::Version::HTTP_2,
            self.protocol == "h2"
        );
        Ok(connection)
    }

    async fn get(&self, host: &str, path: &str) -> Result<Response<Incoming>, Error> {
        let mut connection = self.connect(host).await?;
        let request = connection.request(&Method::GET, host, path).body(empty())?;
        Ok(connection.send(request).await?)
    }

    async fn active(&self) -> Result<String, Error> {
        Ok(release(&self.get("example.com", "/").await?))
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.workspace.directory);
    }
}

/// Short, because a Unix socket path has a limit of about 100 bytes.
fn directory() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-{number}", std::process::id()))
}

fn release(response: &Response<Incoming>) -> String {
    response
        .headers()
        .get(RELEASE)
        .map(|name| name.to_str().unwrap().to_owned())
        .unwrap_or_default()
}

async fn text(response: Response<Incoming>) -> Result<String, Error> {
    let body = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(body.to_vec())?)
}

async fn next_chunk(body: &mut Incoming) -> Result<Bytes, Error> {
    let frame = body.frame().await.ok_or("the body ended early")??;
    Ok(frame.into_data().map_err(|_| "expected data")?)
}

/// HTTP/2 may end a body with an empty data frame.
async fn assert_finished(mut body: Incoming) -> Result<(), Error> {
    while let Some(frame) = body.frame().await {
        assert!(frame?.into_data().is_ok_and(|data| data.is_empty()));
    }
    Ok(())
}

async fn routes_hosts_and_aliases_to_their_site(gateway: Gateway) -> Result<(), Error> {
    for (host, expected) in [
        ("example.com", "main-1"),
        ("example.org", "main-1"),
        ("shop.example.com", "shop-1"),
    ] {
        let response = gateway.get(host, "/").await?;
        assert_eq!(response.status(), StatusCode::OK, "{host}");
        assert_eq!(release(&response), expected, "{host}");
        assert_eq!(text(response).await?.len(), 1024);
    }
    Ok(())
}

async fn redirects_www_and_keeps_the_path_and_query(gateway: Gateway) -> Result<(), Error> {
    let response = gateway.get("www.example.com", "/orders?page=2").await?;
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        response.headers()[header::LOCATION],
        "https://example.com/orders?page=2"
    );
    Ok(())
}

async fn refuses_unknown_hosts_and_server_names(gateway: Gateway) -> Result<(), Error> {
    let mut connection = gateway.connect("example.com").await?;
    let request = connection
        .request(&Method::GET, "other.example.com", "/")
        .body(empty())?;
    let response = connection.send(request).await?;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(release(&response), "", "no site may answer");

    assert!(gateway.connect("other.example.com").await.is_err());
    Ok(())
}

async fn replaces_untrusted_forwarding_headers(gateway: Gateway) -> Result<(), Error> {
    let mut connection = gateway.connect("example.com").await?;
    let mut request = connection.request(&Method::GET, "example.com", "/request");
    for (name, value) in [
        ("x-forwarded-for", "203.0.113.9"),
        ("x-forwarded-for", "203.0.113.10"),
        ("x-forwarded-host", "forged.example.net"),
        ("x-forwarded-port", "1"),
        ("x-forwarded-proto", "http"),
        ("x-forwarded-prefix", "/forged"),
        ("x_forwarded_for", "203.0.113.9"),
        ("forwarded", "for=203.0.113.9"),
        ("x-real-ip", "203.0.113.9"),
        ("cf-connecting-ip", "203.0.113.9"),
        ("x-custom", "kept"),
    ] {
        request = request.header(name, value);
    }
    let received = text(connection.send(request.body(empty())?).await?).await?;
    let mut lines: Vec<_> = received
        .lines()
        .filter(|line| line.contains("forward") || line.contains("-ip") || line.contains("custom"))
        .collect();
    lines.sort_unstable();
    let port = format!("x-forwarded-port: {}", gateway.prototype.address.port());
    assert_eq!(
        lines,
        [
            "x-custom: kept",
            "x-forwarded-for: 127.0.0.1",
            "x-forwarded-host: example.com",
            &port,
            "x-forwarded-proto: https",
        ]
    );
    assert_eq!(
        received.matches("host: example.com\n").count(),
        2,
        "{received}"
    );
    Ok(())
}

async fn removes_connection_headers(gateway: Gateway) -> Result<(), Error> {
    if gateway.protocol == "h2" {
        // HTTP/2 forbids these headers, so a valid client cannot send them.
        return Ok(());
    }
    let mut connection = gateway.connect("example.com").await?;
    let request = connection
        .request(&Method::GET, "example.com", "/request")
        .header("connection", "keep-alive, x-internal")
        .header("x-internal", "1")
        .header("proxy-authorization", "Basic Zm9yZ2Vk")
        .header("upgrade", "example")
        .body(empty())?;
    let received = text(connection.send(request).await?).await?;
    for name in ["x-internal", "proxy-authorization", "upgrade"] {
        assert!(!received.contains(name), "{received}");
    }
    Ok(())
}

async fn joins_split_cookies(gateway: Gateway) -> Result<(), Error> {
    let mut connection = gateway.connect("example.com").await?;
    let request = connection
        .request(&Method::GET, "example.com", "/request")
        .header("cookie", "session=1")
        .header("cookie", "theme=dark")
        .body(empty())?;
    let received = text(connection.send(request).await?).await?;
    assert!(
        received.contains("cookie: session=1; theme=dark\n"),
        "{received}"
    );
    Ok(())
}

async fn streams_events_as_they_arrive(gateway: Gateway) -> Result<(), Error> {
    let response = gateway.get("example.com", "/events").await?;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut body = response.into_body();
    // The application holds the last event back until the first one has arrived.
    assert_eq!(next_chunk(&mut body).await?, "data: first\n\n");
    gateway.main.backend.events.add_permits(1);
    assert_eq!(next_chunk(&mut body).await?, "data: last\n\n");
    assert_finished(body).await?;
    Ok(())
}

async fn streams_request_bodies_in_both_directions(gateway: Gateway) -> Result<(), Error> {
    let mut connection = gateway.connect("example.com").await?;
    let (mut upload, body) = Channel::<Bytes, Error>::new(1);
    let request = connection
        .request(&Method::POST, "example.com", "/echo")
        .body(body.boxed())?;
    upload.send_data("first".into()).await?;
    let mut body = connection.send(request).await?.into_body();
    // Each part must come back before the next one is sent.
    assert_eq!(next_chunk(&mut body).await?, "first");
    upload.send_data("second".into()).await?;
    assert_eq!(next_chunk(&mut body).await?, "second");
    drop(upload);
    assert_finished(body).await?;
    Ok(())
}

async fn reports_an_unreachable_application(gateway: Gateway) -> Result<(), Error> {
    let free = pitu_bench::process::free_address()?.port();
    let config = format!("[[sites]]\nhost = 'example.com'\nport = {free}\n");
    let workspace = Workspace::new(&gateway.workspace.directory.join("down"), &config)?;
    let prototype = Prototype::start(gateway.program, &workspace, 1, DRAIN).await?;
    let client = workspace.client(gateway.protocol)?;
    let mut connection = prototype.connect("example.com", &client).await?;
    let request = connection
        .request(&Method::GET, "example.com", "/")
        .body(empty())?;
    let response = connection.send(request).await?;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    Ok(())
}

async fn switches_with_a_request_in_flight(gateway: Gateway) -> Result<(), Error> {
    let next = Release::start("main-2", ALWAYS_HEALTHY).await?;
    let mut streaming = gateway.get("example.com", "/events").await?.into_body();
    next_chunk(&mut streaming).await?;

    let reply = gateway.prototype.switch("example.com", next.port).await?;
    assert_eq!(reply, "switched 1", "the stream still uses the old release");
    assert_eq!(gateway.active().await?, "main-2");
    let shop = gateway.get("shop.example.com", "/").await?;
    assert_eq!(release(&shop), "shop-1", "other sites are unaffected");

    gateway.main.backend.events.add_permits(1);
    assert_eq!(next_chunk(&mut streaming).await?, "data: last\n\n");
    assert_finished(streaming).await?;

    let reply = gateway
        .prototype
        .switch("example.com", gateway.main.port)
        .await?;
    assert_eq!(reply, "switched 0", "nothing holds the release any more");
    Ok(())
}

async fn rejects_an_unhealthy_candidate(gateway: Gateway) -> Result<(), Error> {
    let unhealthy = Release::start("main-2", 0).await?;
    let reply = gateway
        .prototype
        .switch("example.com", unhealthy.port)
        .await?;
    assert_eq!(reply, "rejected /up returned 503 Service Unavailable");

    let free = pitu_bench::process::free_address()?.port();
    let reply = gateway.prototype.switch("example.com", free).await?;
    assert!(reply.starts_with("rejected /up failed"), "{reply}");
    assert_eq!(gateway.active().await?, "main-1");
    Ok(())
}

async fn rolls_back_when_the_active_route_fails(gateway: Gateway) -> Result<(), Error> {
    let flaky = Release::start("main-2", 1).await?;
    let reply = gateway.prototype.switch("example.com", flaky.port).await?;
    assert_eq!(reply, "rolled-back 0 /up returned 503 Service Unavailable");
    assert_eq!(gateway.active().await?, "main-1");
    Ok(())
}

async fn switches_under_load_without_failures(gateway: Gateway) -> Result<(), Error> {
    let next = Release::start("main-2", ALWAYS_HEALTHY).await?;
    let client = gateway.workspace.client(gateway.protocol)?;
    let plan = Plan {
        address: gateway.prototype.address,
        tls: Some(client),
        hosts: vec!["example.com".into()],
        paths: vec!["/".into(), "/slow".into()],
        connections: 30,
        streams: 1,
        rate: Some(300),
        duration: Duration::from_secs(2),
        fresh: false,
        named: false,
    };
    let load = tokio::spawn(async move { plan.run().await });
    for port in [next.port, gateway.main.port, next.port] {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The drain limit exceeds the slowest response, so nothing remains.
        assert_eq!(
            gateway.prototype.switch("example.com", port).await?,
            "switched 0"
        );
    }
    let report = timeout(PATIENCE, load).await???;
    assert_eq!(report.failures, Vec::<String>::new());
    assert!(report.requests > 500, "{}", report.requests);
    assert!(report.releases["main-1"] > 100, "{:?}", report.releases);
    assert!(report.releases["main-2"] > 100, "{:?}", report.releases);
    Ok(())
}
