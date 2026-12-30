//! A site that can answer without opening a socket.
use std::sync::Arc;

use http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::Empty;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tokio::io::duplex;
use tokio::sync::watch;

use super::{Gateway, Live, Origin, View, gateway::tests::gateway_at, php::Ends};
use crate::compression::Encoding;
use crate::config::Config;

fn gateway(engine: &str, settings: &str) -> Arc<Gateway> {
    let (mut gateway, ..) = gateway_at("", 8001);
    let text = configuration(engine, settings);
    gateway.view = View::new(Arc::new(Live::new(Config::parse(&text).unwrap()).unwrap()));
    Arc::new(gateway)
}

fn configuration(engine: &str, settings: &str) -> String {
    format!(
        "
        [server]
        visitor_engine = '{engine}'
        [networks]
        front = ['192.0.2.1']
        [[sites]]
        host = 'example.com'
        redirect_from = ['www.example.com']
        port = 8001
        trusted_proxies = {{ from = ['front'], header = 'x-forwarded-for' }}
        {settings}
        [[sites.paths]]
        prefix = '/blocked'
        block = true
    "
    )
}

async fn ask(
    gateway: &Arc<Gateway>,
    host: &str,
    path: &str,
    trusted: bool,
    h2: bool,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap) {
    ask_method(gateway, Method::GET, host, path, trusted, h2, extra).await
}

async fn ask_method(
    gateway: &Arc<Gateway>,
    method: Method,
    host: &str,
    path: &str,
    trusted: bool,
    h2: bool,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap) {
    let address = [192, 0, 2, if trusted { 1 } else { 2 }].into();
    let origin = Origin {
        address,
        visitor: gateway.load.visitors.at(address),
        port: 80,
        ends: Ends {
            client: 1234,
            server: address,
        },
        certificate: None,
        drops: None,
    };
    let (client, socket) = duplex(16_384);
    let (_stop, stopping) = watch::channel(false);
    let server = async {
        if h2 {
            Arc::clone(gateway)
                .visitor_http2(socket, &origin, stopping)
                .await;
        } else {
            Arc::clone(gateway).http1(socket, &origin, stopping).await;
        }
    };
    let visitor = async {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("http://{host}{path}"))
            .header("host", host)
            .header("x-forwarded-proto", "https");
        for &(name, value) in extra {
            request = request.header(name, value);
        }
        let head = if h2 {
            let (mut sender, connection) = h2::client::handshake(client).await.unwrap();
            tokio::spawn(connection);
            let (response, _) = sender
                .send_request(request.body(()).unwrap(), true)
                .unwrap();
            response.await.unwrap().into_parts().0
        } else {
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(client))
                    .await
                    .unwrap();
            tokio::spawn(connection);
            sender
                .send_request(request.body(Empty::<Bytes>::new()).unwrap())
                .await
                .unwrap()
                .into_parts()
                .0
        };
        (head.status, head.headers)
    };
    tokio::pin!(visitor, server);
    tokio::select! {
        result = &mut visitor => result,
        () = &mut server => visitor.await,
    }
}

#[tokio::test]
async fn site_errors_redirects_and_challenges_have_security_headers() {
    for (engine, h2) in [("hyper", false), ("pitu-http", false), ("pitu-http", true)] {
        let gateway = gateway(engine, "");
        let _waiting = gateway
            .view
            .live()
            .challenges()
            .wait("example.com", "test", "proof")
            .unwrap();
        for (host, path, code) in [
            ("example.com", "/blocked", 404),
            ("www.example.com", "/", 308),
            ("example.com", "/.well-known/acme-challenge/test", 200),
        ] {
            for trusted in [false, true] {
                let (status, headers) = ask(&gateway, host, path, trusted, h2, &[]).await;
                assert_eq!(status, code, "{engine} {path} {headers:?}");
                assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
                assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
                assert_eq!(
                    headers[header::REFERRER_POLICY],
                    "strict-origin-when-cross-origin"
                );
                assert_eq!(
                    headers
                        .get(header::STRICT_TRANSPORT_SECURITY)
                        .map(|v| v.to_str().unwrap()),
                    trusted.then_some("max-age=31536000")
                );
                assert!(!headers.contains_key(header::CACHE_CONTROL));
            }
        }
        let (status, headers) = ask(&gateway, "other.example.com", "/", true, h2, &[]).await;
        assert_eq!(status, 421);
        assert!(!headers.contains_key(header::STRICT_TRANSPORT_SECURITY));
        assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
    }
}

#[tokio::test]
async fn a_site_can_end_hsts() {
    let gateway = gateway("hyper", "response.hsts_seconds = 0");
    let (_, headers) = ask(&gateway, "example.com", "/blocked", true, false, &[]).await;
    assert_eq!(headers[header::STRICT_TRANSPORT_SECURITY], "max-age=0");
}

#[tokio::test]
async fn hsts_comes_from_the_requested_site_before_and_after_reload() {
    let settings = |seconds: u32| {
        format!(
            "response.hsts_seconds = 15
         [[sites]]
         host = 'shop.example.com'
         port = 8002
         trusted_proxies = {{ from = ['front'], header = 'x-forwarded-for' }}
         response.hsts_seconds = {seconds}"
        )
    };
    let gateway = gateway("pitu-http", &settings(30));
    let check = async |expected: &str| {
        for (host, policy) in [
            ("www.example.com", "max-age=15"),
            ("shop.example.com", expected),
        ] {
            let (_, headers) = ask(&gateway, host, "/blocked", true, false, &[]).await;
            assert_eq!(headers[header::STRICT_TRANSPORT_SECURITY], policy, "{host}");
        }
    };
    check("max-age=30").await;
    let file = std::env::temp_dir().join(format!("pitu-hsts-{}.toml", std::process::id()));
    std::fs::write(&file, configuration("pitu-http", &settings(45))).unwrap();
    gateway.view.live().reload(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    check("max-age=45").await;
}

// Exercise the final response independently of either HTTP engine.
fn finish(method: &Method, code: u16, path: &str, secure: bool, headers: HeaderMap) -> HeaderMap {
    let mut answer = super::status(StatusCode::from_u16(code).unwrap());
    *answer.headers_mut() = headers;
    let settings = crate::config::Response::default();
    let hsts = crate::response::hsts(settings.hsts_seconds);
    let policy = crate::response::Headers {
        hsts: secure.then_some(&hsts),
        immutable: crate::response::immutable(&settings, method, path, None),
        source: crate::response::Source::Application,
    };
    super::reply::fit(&mut answer, Some(policy), *method == Method::HEAD, false);
    answer.into_parts().0.headers
}

const ASSET: &str = "/build/assets/app-BkX3f9aZ.js";

fn script() -> HeaderMap {
    let kind = "text/javascript".parse().unwrap();
    HeaderMap::from_iter([(header::CONTENT_TYPE, kind)])
}

#[test]
fn application_defaults_and_cache_follow_the_status() {
    for code in 100..600 {
        let mut app = script();
        app.append(header::SERVER, "one".parse().unwrap());
        app.append(header::SERVER, "two".parse().unwrap());
        let headers = finish(&Method::GET, code, ASSET, true, app);
        assert!(!headers.contains_key(header::SERVER), "{code}");
        for name in [
            header::X_FRAME_OPTIONS,
            header::STRICT_TRANSPORT_SECURITY,
            header::REFERRER_POLICY,
            header::X_CONTENT_TYPE_OPTIONS,
        ] {
            assert_eq!(headers.contains_key(&name), code >= 200, "{code} {name}");
        }
        assert_eq!(
            headers.contains_key(header::CACHE_CONTROL),
            matches!(code, 200 | 206),
            "{code}"
        );
    }
}

#[test]
fn even_empty_repeated_or_long_values_win_except_hsts_on_http() {
    let mut app = HeaderMap::new();
    for name in [
        header::X_FRAME_OPTIONS,
        header::STRICT_TRANSPORT_SECURITY,
        header::REFERRER_POLICY,
        header::X_CONTENT_TYPE_OPTIONS,
        header::CACHE_CONTROL,
    ] {
        app.append(&name, "".parse().unwrap());
        app.append(&name, "x".repeat(16000).parse().unwrap());
    }
    assert_eq!(finish(&Method::GET, 200, ASSET, true, app.clone()), app);
    let plain = finish(&Method::GET, 200, ASSET, false, app.clone());
    app.remove(header::STRICT_TRANSPORT_SECURITY);
    assert_eq!(plain, app);
}

#[test]
fn the_normal_path_and_the_hash_both_matter() {
    for (path, expected) in [
        (ASSET, true),
        ("/%62uild%2fassets//sub/app.3f9ab12c44.js/", true),
        ("/build/assets/app-BkX3f9aZ.js.map", true),
        ("/build/assets/app.js", false),
        ("/build/assets-old/app-BkX3f9aZ.js", false),
        ("/build/assets/date-calendar.js", false),
        ("/build/assets/%2e%2e/app-BkX3f9aZ.js", false),
        ("/build/assets/%00/app-BkX3f9aZ.js", false),
        ("/build/assets/%/app-BkX3f9aZ.js", false),
        ("/build/manifest.json", false),
        ("/storage/build/assets/app-BkX3f9aZ.js", false),
        ("/build/assets/manifest.json", false),
        ("/build/assets/app-BkX3f9aZ.js/other", false),
        (
            &format!("/build/assets/{}/app.js", "a".repeat(65536)),
            false,
        ),
    ] {
        let headers = finish(&Method::GET, 200, path, true, script());
        let cache = headers
            .get(header::CACHE_CONTROL)
            .map(|value| value.to_str().unwrap());
        assert_eq!(
            cache,
            expected.then_some("public, max-age=31536000, immutable"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn public_files_follow_the_site_on_ranges_and_revalidation() {
    use std::fs;

    let folder = std::env::temp_dir().join(format!("pitu-response-{}", std::process::id()));
    fs::create_dir_all(folder.join("build/assets")).unwrap();
    fs::write(folder.join(&ASSET[1..]), "hello").unwrap();
    fs::write(folder.join("build/manifest.json"), "{}").unwrap();
    for (prefixes, enabled) in [("['/build']", true), ("[]", false)] {
        let config = format!(
            "public = '{}'\n[sites.response]\nhsts_seconds = 90\nimmutable = {prefixes}",
            folder.display()
        );
        let gateway = gateway("pitu-http", &config);
        for (path, extra, status) in [
            ("/build/assets/app-BkX3f9aZ.js?v=1", &[][..], 200),
            (ASSET, &[("range", "bytes=1-2")], 206),
            (ASSET, &[("if-none-match", "*")], 304),
            (ASSET, &[("range", "bytes=10-")], 416),
            (ASSET, &[("if-match", "\"other\"")], 412),
            ("/build/manifest.json", &[], 200),
        ] {
            let (code, headers) = ask(&gateway, "example.com", path, true, true, extra).await;
            assert_eq!(code, status, "{path} {extra:?}");
            assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
            assert_eq!(headers[header::STRICT_TRANSPORT_SECURITY], "max-age=90");
            assert_eq!(
                headers
                    .get_all(header::X_CONTENT_TYPE_OPTIONS)
                    .iter()
                    .count(),
                1
            );
            let cache = headers
                .get(header::CACHE_CONTROL)
                .map(|v| v.to_str().unwrap());
            let eligible = enabled && status < 400 && path.starts_with(ASSET);
            assert_eq!(
                cache,
                eligible.then_some("public, max-age=31536000, immutable")
            );
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn application_cache_depends_on_the_answer_and_method() {
    use http::header::{CACHE_CONTROL, CONTENT_TYPE, EXPIRES, PRAGMA, SET_COOKIE};

    const SCRIPT: (http::HeaderName, &str) = (CONTENT_TYPE, "text/javascript");
    for (method, code, fields, eligible) in [
        (Method::GET, 200, &[SCRIPT][..], true),
        (
            Method::GET,
            200,
            &[(CONTENT_TYPE, "text/css; charset=utf-8")],
            true,
        ),
        (Method::GET, 200, &[], false),
        (Method::HEAD, 200, &[], false),
        (Method::GET, 206, &[], false),
        (Method::GET, 200, &[(CONTENT_TYPE, "")], false),
        (Method::GET, 200, &[(CONTENT_TYPE, "; a=b")], false),
        (
            Method::GET,
            200,
            &[(CONTENT_TYPE, "text/plain, Text/HTML")],
            false,
        ),
        (
            Method::GET,
            200,
            &[(CONTENT_TYPE, "text/html , text/plain")],
            false,
        ),
        (Method::HEAD, 206, &[(CONTENT_TYPE, "text/htmlish")], true),
        (Method::POST, 200, &[SCRIPT], false),
        (Method::PUT, 206, &[SCRIPT], false),
        (Method::GET, 304, &[SCRIPT], false),
        (Method::GET, 200, &[SCRIPT, (SET_COOKIE, "")], false),
        (Method::GET, 200, &[SCRIPT, (EXPIRES, "0")], false),
        (Method::HEAD, 200, &[SCRIPT, (PRAGMA, "")], false),
        (Method::GET, 200, &[(CONTENT_TYPE, "text/html")], false),
        (
            Method::GET,
            206,
            &[(CONTENT_TYPE, "\tTeXt/HTML ; charset=UTF-8")],
            false,
        ),
        (
            Method::GET,
            200,
            &[(CONTENT_TYPE, "APPLICATION/XHTML+XML")],
            false,
        ),
        (
            Method::GET,
            200,
            &[
                (CONTENT_TYPE, "text/plain"),
                (CONTENT_TYPE, "text/html; charset=utf-8"),
            ],
            false,
        ),
    ] {
        let mut app = HeaderMap::new();
        for (name, value) in fields {
            app.append(name, value.parse().unwrap());
        }
        let headers = finish(&method, code, ASSET, false, app);
        assert_eq!(
            headers.get(CACHE_CONTROL).map(|v| v.to_str().unwrap()),
            eligible.then_some("public, max-age=31536000, immutable"),
            "{method} {code} {fields:?}"
        );
    }
}

#[tokio::test]
async fn compressed_file_and_revalidation_share_a_weak_tag() {
    let folder = std::env::temp_dir().join(format!("pitu-gzip-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("page.txt"), "a".repeat(512)).unwrap();
    for (engine, h2) in [("hyper", false), ("pitu-http", false), ("pitu-http", true)] {
        let server = gateway(engine, &format!("public = '{}'", folder.display()));
        for name in Encoding::ALL.map(Encoding::name) {
            let request = |extra| ask(&server, "example.com", "/page.txt", false, h2, extra);
            let accept = ("accept-encoding", name);
            let get = [accept];
            let (status, headers) = request(&get).await;
            assert_eq!(status, 200);
            assert_eq!(
                headers
                    .get(header::CONTENT_ENCODING)
                    .and_then(|v| v.to_str().ok()),
                Some(name)
            );
            let tag = headers[header::ETAG].to_str().unwrap();
            assert!(tag.starts_with("W/"));
            assert_eq!(headers[header::VARY], "Accept-Encoding");
            assert!(!headers.contains_key(header::ACCEPT_RANGES));
            let (status, head) = ask_method(
                &server,
                Method::HEAD,
                "example.com",
                "/page.txt",
                false,
                h2,
                &get,
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(head[header::ETAG], tag);
            assert_eq!(head[header::VARY], "Accept-Encoding");
            assert!(
                !head.contains_key(header::CONTENT_LENGTH),
                "{engine} {h2} {head:?}"
            );
            assert!(!head.contains_key(header::CONTENT_ENCODING));
            let date = headers[header::LAST_MODIFIED].to_str().unwrap();
            let conditional = [accept, ("if-modified-since", date)];
            let (status, by_date) = request(&conditional).await;
            assert_eq!(status, 304);
            assert_eq!(by_date[header::ETAG], tag);
            assert_eq!(by_date[header::VARY], "Accept-Encoding");
            let range = [accept, ("range", "bytes=1-3")];
            let (status, partial) = request(&range).await;
            assert_eq!(status, 206);
            assert_eq!(partial[header::ETAG], &tag[2..]);
            assert_eq!(partial[header::CONTENT_RANGE], "bytes 1-3/512");
            assert!(!partial.contains_key(header::CONTENT_ENCODING));
            let disabled = gateway(
                engine,
                &format!("public = '{}'\nresponse.compress = false", folder.display()),
            );
            let (_, plain) = ask(&disabled, "example.com", "/page.txt", false, h2, &get).await;
            assert_eq!(plain[header::ETAG], &tag[2..]);
            assert!(!plain.contains_key(header::VARY));
            assert!(!plain.contains_key(header::CONTENT_ENCODING));
            let check = [accept, ("if-none-match", tag)];
            let (status, headers) = request(&check).await;
            assert_eq!(status, 304);
            assert_eq!(headers[header::ETAG], tag);
            assert_eq!(headers[header::VARY], "Accept-Encoding");
            assert!(!headers.contains_key(header::CONTENT_ENCODING));
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn access_refusals_keep_the_site_headers() {
    for (engine, h2) in [("hyper", false), ("pitu-http", false), ("pitu-http", true)] {
        let gateway = gateway(
            engine,
            "response.hsts_seconds = 15\naccess.deny = ['192.0.2.1']",
        );
        let (status, headers) = ask(&gateway, "example.com", "/", true, h2, &[]).await;
        assert_eq!(status, 403);
        assert_eq!(headers[header::STRICT_TRANSPORT_SECURITY], "max-age=15");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }
}

#[tokio::test]
async fn access_refusals_count_as_requests_of_the_visitor() {
    let gateway = gateway("hyper", "access.deny = ['192.0.2.1']");
    let visitor = gateway.load.visitors.at([192, 0, 2, 1].into());
    let limit = usize::try_from(gateway.view.current().server().max_requests_per_ip).unwrap();
    let _held: Vec<_> = (0..limit).map(|_| visitor.ask(limit).unwrap()).collect();
    // Or a visitor who does not read the refusals could fill every place of the server.
    let (status, _) = ask(&gateway, "example.com", "/", true, false, &[]).await;
    assert_eq!(status, 429);
}

#[tokio::test]
async fn both_visitors_send_the_length_once_the_file_worker_finishes() {
    let folder = std::env::temp_dir().join(format!("pitu-warm-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("page.txt"), "a".repeat(100_000)).unwrap();
    for (engine, h2) in [("hyper", false), ("pitu-http", false), ("pitu-http", true)] {
        let server = gateway(engine, &format!("public = '{}'", folder.display()));
        let _worker = server.copies.start(Arc::clone(&server.compressors));
        for name in Encoding::ALL.map(Encoding::name) {
            let accept = [("accept-encoding", name)];
            let get = || ask(&server, "example.com", "/page.txt", false, h2, &accept);
            let (_, cold) = get().await;
            assert!(!cold.contains_key(header::CONTENT_LENGTH));
            let ready = async {
                loop {
                    let (status, headers) = get().await;
                    assert_eq!(status, 200);
                    if headers.contains_key(header::CONTENT_LENGTH) {
                        break headers;
                    }
                    tokio::task::yield_now().await;
                }
            };
            let warm = tokio::time::timeout(std::time::Duration::from_secs(5), ready)
                .await
                .unwrap();
            assert_eq!(warm[header::ETAG], cold[header::ETAG]);
            assert_eq!(warm[header::CONTENT_ENCODING], name);
            assert!(
                warm[header::CONTENT_LENGTH]
                    .to_str()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
                    < 100_000
            );
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn all_engine_pairs_keep_the_cache_policy_of_a_precompressed_asset() {
    use crate::config::ApplicationClient;
    use std::fs;

    let folder = crate::maintenance::test_folder();
    fs::create_dir_all(folder.path().join("build/assets")).unwrap();
    fs::write(folder.path().join(&ASSET[1..]), [1; 512]).unwrap();
    fs::write(folder.path().join(format!("{}.br", &ASSET[1..])), "br").unwrap();
    let public = format!("public = '{}'", folder.path().display());
    for engine in ["hyper", "pitu-http"] {
        for client in [ApplicationClient::Hyper, ApplicationClient::PituHttp] {
            let mut config = Config::parse(&configuration(engine, &public)).unwrap();
            config.server.application_client = client;
            let (mut server, ..) = gateway_at("", 8001);
            server.view = View::new(Arc::new(Live::new(config).unwrap()));
            let server = Arc::new(server);
            let accept = ("accept-encoding", "br");
            let (status, headers) =
                ask(&server, "example.com", ASSET, false, false, &[accept]).await;
            assert_eq!(status, 200);
            assert_eq!(headers[header::CONTENT_ENCODING], "br");
            assert_eq!(headers[header::CONTENT_LENGTH], "2");
            let tag = headers[header::ETAG].to_str().unwrap();
            let check = [accept, ("if-none-match", tag)];
            let (status, cached) = ask(&server, "example.com", ASSET, false, false, &check).await;
            assert_eq!(status, 304);
            for fields in [&headers, &cached] {
                assert_eq!(fields[header::ETAG], tag);
                assert_eq!(fields[header::VARY], "Accept-Encoding");
                assert_eq!(
                    fields[header::CACHE_CONTROL],
                    "public, max-age=31536000, immutable"
                );
            }
        }
    }
}
