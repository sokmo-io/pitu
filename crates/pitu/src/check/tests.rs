use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::symlink;

use super::*;

pub(super) fn file(name: &str, input: &str) -> (Config, Locations) {
    let path = std::env::current_dir()
        .unwrap()
        .join(format!("../../target/{name}.toml"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, input).unwrap();
    Config::load_for_check(&path, |_, _| {}).unwrap()
}

#[test]
fn the_limit_is_an_error_for_an_explicit_number_and_advice_for_the_default() {
    for (line, level) in [
        ("max_connections = 10000", Level::Error),
        ("", Level::Advice),
    ] {
        let input = format!("[server]\n{line}\n[[sites]]\nhost = 'example.com'\nport = 1");
        let (config, locations) = file("check-files", &input);
        let mut report = Report::default();
        server::files(&config, &locations, &mut report, Ok(4096));
        let first = &report.diagnostics[0];
        assert_eq!(first.level, level);
        assert_eq!(first.at.unwrap().line, if line.is_empty() { 1 } else { 2 });
        let mut ample = Report::default();
        server::files(&config, &locations, &mut ample, Ok(u64::MAX));
        assert!(ample.diagnostics.is_empty());
    }
}

#[test]
fn only_a_link_without_explicit_storage_needs_advice() {
    let root = std::env::current_dir()
        .unwrap()
        .join("../../target")
        .canonicalize()
        .unwrap();
    let public = root.join("check-public");
    let storage = root.join("check-storage");
    fs::create_dir_all(&public).unwrap();
    fs::create_dir_all(&storage).unwrap();
    let link = public.join("storage");
    let _ = fs::remove_file(&link);
    let input = format!("[[sites]]\nhost = 'example.com'\nport = 1\npublic = {public:?}\n");
    for (linked, configured) in [(false, false), (true, false), (true, true)] {
        if linked && !link.is_symlink() {
            symlink("missing", &link).unwrap();
        }
        let mut text = input.clone();
        if configured {
            writeln!(text, "storage = {storage:?}").unwrap();
        }
        let (config, locations) = file("check-storage", &text);
        let folders = Folders::open(&config, &Folders::default());
        assert!(folders.problems().is_empty(), "{folders:?}");
        let mut report = Report::default();
        server::disk(&config, &locations, &folders, &mut report);
        assert_eq!(report.diagnostics.len(), usize::from(linked && !configured));
        for item in report.diagnostics {
            assert_eq!(item.at.unwrap().line, 4);
            assert!(matches!(item.level, Level::Advice));
            assert!(item.message.contains("storage"));
        }
    }
    fs::remove_file(link).unwrap();
}

#[tokio::test(start_paused = true)]
async fn connections_stop_at_the_deadline() {
    use std::time::Duration;
    use tokio::time::Instant;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(2);
    let waiting = std::future::pending::<io::Result<()>>();
    assert!(matches!(
        server::until(deadline, waiting).await,
        Err(server::Failure::Connection(error)) if error.kind() == io::ErrorKind::TimedOut
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    let late = server::until(deadline, async { Ok(()) }).await.unwrap_err();
    assert!(matches!(late, server::Failure::NotChecked));
}

#[tokio::test]
async fn php_accepts_a_connection_and_receives_no_bytes() {
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;
    use tokio::time::{Duration, timeout};
    let socket = std::path::Path::new("../../target/check-php.sock");
    let _ = fs::remove_file(socket);
    let listener = UnixListener::bind(socket).unwrap();
    let wait = Duration::from_secs(2);
    timeout(wait, server::php(socket)).await.unwrap().unwrap();
    let (mut connection, _) = timeout(wait, listener.accept()).await.unwrap().unwrap();
    assert_eq!(
        timeout(wait, connection.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    fs::remove_file(socket).unwrap();
    assert!(server::php(socket).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_slow_check_does_not_hide_a_ready_neighbour() {
    let checks = [true, false].into_iter().map(|slow| {
        (slow, async move {
            if slow {
                return std::future::pending().await;
            }
            Ok(())
        })
    });
    let mut answers = Vec::new();
    server::together(checks, |slow, result| answers.push((slow, result.is_ok()))).await;
    assert_eq!(answers, [(true, false), (false, true)]);
}

#[test]
fn plain_advice_can_consume_its_recipient() {
    let path = Path::new("../../target/check-once.toml");
    fs::write(
        path,
        "[acme]\ndirectory='https://acme-staging-v02.api.letsencrypt.org/directory'\n\
                     [[sites]]\nhost='example.com'\nport=1",
    )
    .unwrap();
    let (send, mut receive) = tokio::sync::oneshot::channel();
    Config::load_with_advice(path, |at, _| send.send(at).unwrap()).unwrap();
    assert_eq!(receive.try_recv().unwrap().line, 2);
}

#[test]
fn serving_a_known_file_does_not_require_listing_the_folder() {
    use std::os::unix::fs::PermissionsExt;

    let root = fs::canonicalize("../../target")
        .unwrap()
        .join("check-search");
    fs::create_dir_all(&root).unwrap();
    let file_path = root.join("known.txt");
    fs::write(&file_path, "served").unwrap();
    fs::set_permissions(&file_path, fs::Permissions::from_mode(0o644)).unwrap();
    let text = format!("[[sites]]\nhost='example.com'\nport=1\npublic={root:?}\nstorage={root:?}");
    let (config, locations) = file("check-search", &text);
    // macOS needs read permission to open the initial handle. Linux uses O_PATH.
    let mode = |mode| fs::set_permissions(&root, fs::Permissions::from_mode(mode)).unwrap();
    if cfg!(target_os = "linux") {
        mode(0o111);
    }
    let folders = Folders::open(&config, &Folders::default());
    mode(0o111);
    let mut report = Report::default();
    server::disk(&config, &locations, &folders, &mut report);
    let contents = fs::read_to_string(file_path);
    mode(0o700);
    assert_eq!(contents.unwrap(), "served");
    assert!(folders.problems().is_empty(), "{folders:?}");
    assert!(
        report.diagnostics.is_empty(),
        "{}",
        report.diagnostics[0].message
    );
}

#[tokio::test(start_paused = true)]
async fn a_free_slot_goes_to_the_next_application_in_file_order() {
    let checks = (0..40).map(|i| {
        (i, async move {
            if i == 0 {
                return std::future::pending().await;
            }
            Ok(())
        })
    });
    let mut answers = Vec::new();
    server::together(checks, |i, result| answers.push((i, result.is_ok()))).await;
    assert_eq!(answers, (0..40).map(|i| (i, i != 0)).collect::<Vec<_>>());
}

#[test]
fn the_shell_limit_is_compared_with_the_full_requirement() {
    for setting in ["", "max_connections=10000"] {
        let text = format!(
            "[server]\n{setting}\n[[sites]]\nhost='example.com'\npublic='/srv/public'\n\
             php={{socket='/run/example.sock',processes=8}}"
        );
        let (config, locations) = file("check-needed", &text);
        let mut report = Report::default();
        // This limit allows at most eight cores, for which the same reserve applies.
        server::files(&config, &locations, &mut report, Ok(512));
        let message = &report.diagnostics[0].message;
        for part in ["shell", "512", "30083", "LimitNOFILE", "service"] {
            assert!(message.contains(part), "{message}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn only_sixteen_start_and_the_rest_get_no_repair_instructions() {
    let checks = (0..18).map(|i| (i, std::future::pending()));
    let mut report = Report::default();
    server::together(checks, |i, result| {
        let port = (i % 2 == 0).then_some(8001);
        let at = Location {
            line: i + 1,
            column: 1,
        };
        server::connection(&mut report, at, port, None, result);
    })
    .await;
    assert_eq!(report.diagnostics.len(), 18);
    for (i, item) in report.diagnostics.iter().enumerate() {
        assert_eq!(item.at.unwrap().line, i + 1);
        assert_eq!(item.level, Level::Error);
        let message = &item.message;
        assert_eq!(message.contains("not checked"), i >= 16, "{message}");
        if i >= 16 {
            assert!(!message.contains("Start the application"), "{message}");
            assert!(!message.contains("pool"), "{message}");
        }
    }
}

#[test]
fn the_next_step_fits_the_failure() {
    let step = |kind: io::ErrorKind, port| {
        let mut report = Report::default();
        let at = Location { line: 1, column: 1 };
        let failure = server::Failure::Connection(kind.into());
        server::connection(&mut report, at, port, None, Err(failure));
        report.diagnostics.remove(0).message
    };
    let app = Some(8001);
    assert!(step(io::ErrorKind::ConnectionRefused, app).contains("Start the application"));
    for (kind, port, part) in [
        (io::ErrorKind::AddrNotAvailable, app, "no free local port"),
        (io::ErrorKind::TimedOut, app, "busy"),
        (io::ErrorKind::WouldBlock, None, "queue"),
        (io::ErrorKind::NotFound, None, "pool is running"),
    ] {
        let message = step(kind, port);
        assert!(message.contains(part), "{message}");
        assert!(!message.contains("Start the application"), "{message}");
    }
}

#[tokio::test]
async fn sites_with_one_application_share_its_look() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut text = String::new();
    for name in ["a", "b", "c"] {
        let _ = writeln!(text, "[[sites]]\nhost='{name}.example.com'\nport={port}");
    }
    let (config, locations) = file("check-shared", &text);
    let folders = Folders::open(&config, &Folders::default());
    let mut report = Report::default();
    server::applications(&config, &locations, &folders, &mut report).await;
    assert!(report.diagnostics.is_empty());
    listener.accept().await.unwrap();
    let wait = std::time::Duration::from_millis(200);
    assert!(tokio::time::timeout(wait, listener.accept()).await.is_err());
}

#[test]
fn a_socket_permission_denial_only_describes_this_user() {
    let mut report = Report::default();
    server::connection(
        &mut report,
        Location { line: 1, column: 1 },
        None,
        None,
        Err(server::Failure::Connection(
            io::ErrorKind::PermissionDenied.into(),
        )),
    );
    let item = &report.diagnostics[0];
    assert_eq!(item.level, Level::Advice);
    assert!(
        item.message
            .contains(&format!("UID {}", rustix::process::geteuid().as_raw()))
    );
    assert!(item.message.contains("service user before changing owners"));
}

pub(super) fn json(report: Report, expected: ExitCode) -> serde_json::Value {
    let mut out = Vec::new();
    let code = report
        .write(Path::new("private.toml"), Format::Json, &mut out)
        .unwrap();
    assert_eq!(code, expected);
    let object: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(object["ok"], expected == ExitCode::SUCCESS);
    object
}

#[test]
fn json_keeps_success_and_advice_separate_from_errors() {
    use serde_json::json;

    assert_eq!(
        json(Report::default(), ExitCode::SUCCESS),
        json!({"version":1, "ok":true, "diagnostics":[]})
    );
    let path = Path::new("../../target/check-json-advice.toml");
    fs::write(
        path,
        "[acme]\ndirectory='https://acme-staging-v02.api.letsencrypt.org/directory'\n\
                     [[sites]]\nhost='shop.test'\nport=8001",
    )
    .unwrap();
    let mut report = Report::default();
    let (config, locations) = Config::load_for_check(path, |at, text| {
        report.add(Kind::TestIssuer, Level::Advice, Some(at), text);
    })
    .unwrap();
    acme_names(&config, &locations, Some(&empty_folder()), |at, text| {
        report.add(Kind::AcmeName, Level::Advice, Some(at), text);
    });
    assert_eq!(
        json(report, ExitCode::SUCCESS),
        json!({"version":1, "ok":true, "diagnostics":[
            {"kind":"test_issuer", "result":"advice", "line":2, "column":11},
            {"kind":"acme_name", "result":"advice", "line":4, "column":6}
        ]})
    );
}

#[test]
fn every_configurable_ascii_character_gets_advice_only_if_the_request_cannot_carry_it() {
    use pitu_http::request::{Limits, Reader};

    let file = Path::new("../../target/check-public-ascii.toml");
    let mut input = "[[sites]]\nhost='example.com'\nport=8001\n".to_owned();
    let mut expected = Vec::new();
    for byte in 0..=127u8 {
        let path = format!("/a{}b", char::from(byte));
        let rule = format!("[[sites.paths]]\nexact=\"/a\\u{byte:04X}b\"\npublic=true\n");
        if matches!(byte, 0 | b'%' | b'?' | b'#' | b'\\') {
            assert!(Config::parse(&format!("{input}{rule}")).is_err());
            continue;
        }
        input.push_str(&rule);
        let head = format!("GET {path} HTTP/1.1\r\nHost: example.com\r\n\r\n");
        let parsed = Reader::default().read(&mut head.as_str().into(), &Limits::default());
        if !matches!(parsed, Ok(Some(h)) if h.request.uri().path() == path) {
            expected.push(input.lines().count());
        }
    }
    fs::write(file, input).unwrap();
    let mut lines = Vec::new();
    load(file, |_, at, _| lines.push(at.line)).unwrap();
    assert_eq!(lines, expected);
}

#[test]
fn public_advice_starts_beyond_the_longest_request_target() {
    let file = Path::new("../../target/check-public-long.toml");
    let part = "a".repeat(pitu_http::request::MOST_TARGET - 1);
    fs::write(
        file,
        format!(
            "[server]\nheader_kib=128\n[[sites]]\nhost='example.com'\nport=8001\n\
             [[sites.paths]]\nexact='/{part}'\npublic=true\n\
             [[sites.paths]]\nexact='/{part}b'\npublic=true",
        ),
    )
    .unwrap();
    let mut lines = Vec::new();
    load(file, |_, at, _| lines.push(at.line)).unwrap();
    assert_eq!(lines, [11]);
}

#[test]
fn visitor_limits_only_warn_for_explicit_values_above_the_total() {
    let path = Path::new("../../target/check-visitor-limits.toml");
    for total in [None, Some(1), Some(200), Some(1000), Some(1_000_000)] {
        for value in [1, 199, 200, 201, 999, 1000, 1001, 10_000, 10_001, 1_000_000] {
            for key in ["max_connections_per_ip", "max_requests_per_ip"] {
                let mut input =
                    format!("# max_connections_per_ip=999999\nserver.'{key}'={value}\n");
                if let Some(number) = total {
                    writeln!(input, "server.max_connections={number}").unwrap();
                }
                input.push_str("[[sites]]\nhost='example.com'\nport=8001");
                fs::write(path, &input).unwrap();
                let mut lines = Vec::new();
                load(path, |_, at, _| lines.push(at.line)).unwrap();
                let expected = (value > total.unwrap_or(10_000)).then_some(2);
                assert_eq!(lines, expected.as_slice(), "{input}");
            }
        }
    }
}

#[test]
fn visitor_limits_in_json_keep_both_locations_and_success() {
    let path = Path::new("../../target/check-json-visitor-limits.toml");
    fs::write(
        path,
        "[server]\nmax_requests_per_ip=1000000\nmax_connections_per_ip=2\nmax_connections=1\n\
         [[sites]]\nhost='example.com'\nport=8001",
    )
    .unwrap();
    let mut report = Report::default();
    load(path, |kind, at, message| {
        report.add(kind, Level::Advice, Some(at), message);
    })
    .unwrap();
    assert_eq!(
        json(report, ExitCode::SUCCESS),
        serde_json::json!({"version":1, "ok":true, "diagnostics":[
            {"kind":"visitor_limit", "result":"advice", "line":2, "column":21},
            {"kind":"visitor_limit", "result":"advice", "line":3, "column":24}
        ]})
    );
}

#[test]
fn blocked_path_advice_points_to_each_key_once_and_keeps_success() {
    let path = Path::new("../../target/check-json-blocked-path.toml");
    fs::write(
        path,
        "[[sites]]
host='example.com'
port=8001
[[sites.paths]]
prefix='/private/reports'
  port = 8002
  'limits'.body_mib = 200
  access = { allow = ['192.0.2.1'] }
[sites.paths.rate]
requests=1
per_seconds=60
burst=0
[[sites.paths]]
exact='/private/up'
public=true
limits={body_mib=2}
[[sites.paths]]
prefix='/private'
block=true
[[sites]]
host='other.example.com'
port=8003
paths=[{exact='/private/up',port=8004},{exact='/.env',port=8005}]",
    )
    .unwrap();
    let mut report = Report::default();
    load(path, |kind, at, message| {
        report.add(kind, Level::Advice, Some(at), message);
    })
    .unwrap();
    assert_eq!(
        json(report, ExitCode::SUCCESS)["diagnostics"],
        serde_json::json!([
            {"kind":"path_blocked", "result":"advice", "line":6, "column":3},
            {"kind":"path_blocked", "result":"advice", "line":7, "column":3},
            {"kind":"path_blocked", "result":"advice", "line":8, "column":3},
            {"kind":"path_blocked", "result":"advice", "line":9, "column":14},
            {"kind":"public_blocked", "result":"advice", "line":15, "column":8},
            {"kind":"path_blocked", "result":"advice", "line":16, "column":1},
            {"kind":"path_blocked", "result":"advice", "line":23, "column":55}
        ])
    );
}

#[test]
fn blocked_path_advice_needs_a_block_on_every_request_that_matches() {
    let file = Path::new("../../target/check-blocked-paths.toml");
    for (selector, blocked) in [
        ("exact='/private/x'", true),
        ("prefix='/private/x'", true),
        ("prefix='/privately'", false),
        ("exact='/Private/x'", false),
        ("exact='/closed/x'", false),
        ("prefix='/'", false),
        ("exact='/index.php/private/x'", false),
        ("prefix='/index.php/private/x'", false),
        ("prefix='/index.php/open/y'", true),
        ("exact='/index.php/open/x'", true),
        ("prefix='/index.php/private/both/x'", true),
        ("prefix='/.EnV.local'", true),
        ("prefix='/x/.GIT/config'", true),
        ("prefix='/index.php/.env'", true),
        ("prefix='/storage/logs'", true),
        ("prefix='/storage/logstash'", false),
        ("exact='/composer.json'", true),
        ("prefix='/composer.json'", false),
        ("exact='/a.PHP'", true),
        ("prefix='/a.PHP'", false),
        ("exact='/index.php/composer.json'", false),
    ] {
        let input = format!(
            "[[sites]]\nhost='example.com'\nport=8001\n\
             [[sites.paths]]\nprefix='/private'\nblock=true\n\
             [[sites.paths]]\nexact='/closed'\nblock=true\n\
             [[sites.paths]]\nprefix='/index.php/open'\nblock=true\n\
             [[sites.paths]]\nprefix='/index.php/private/both'\nblock=true\n\
             [[sites.paths]]\n{selector}\nlimits.body_mib=1"
        );
        fs::write(file, &input).unwrap();
        let mut lines = Vec::new();
        let (config, _) = load(file, |_, at, _| lines.push(at.line)).unwrap();
        assert_eq!(
            lines,
            blocked.then_some(input.lines().count()).as_slice(),
            "{selector}"
        );
        // The advice is right exactly when no request that matches the rule gets past the blocks.
        let site = &config.sites[0];
        let rule = site.paths.last().unwrap();
        let passes = |target: String| {
            let raw = target.as_bytes();
            let readings = paths::readings(raw).unwrap();
            rule.matches_any(&readings)
                && !site.blocks(&readings)
                && !site.is_sensitive(raw, Some(&readings[0]))
        };
        let used = [
            "",
            "/index.php",
            "/index.phpx",
            "//host",
            "//host/index.php",
            "/%2Fhost",
            r"/\host\y",
        ]
        .iter()
        .any(|before| {
            ["", "/", "/child", "%2Fchild"]
                .iter()
                .any(|after| passes(format!("{before}{}{after}", rule.path())))
        });
        assert_eq!(used, !blocked, "{selector}");
    }
}

#[test]
fn blocked_path_advice_respects_the_sites_sensitive_list() {
    let file = Path::new("../../target/check-sensitive-paths.toml");
    for (settings, expected) in [
        ("port=8001\nsensitive_paths=false", 0),
        (
            "public='/srv/example/public'\nphp={socket='/run/example.sock'}",
            1,
        ),
        ("port=8001", 2),
    ] {
        let input = format!(
            "[[sites]]\nhost='example.com'\n{settings}\n\
             [[sites.paths]]\nexact='/file.php'\naccess.deny=['192.0.2.1']\n\
             [[sites.paths]]\nprefix='/.git'\nrate={{requests=1,per_seconds=60,burst=0}}"
        );
        fs::write(file, input).unwrap();
        let mut lines = Vec::new();
        load(file, |_, at, _| lines.push(at.line)).unwrap();
        assert_eq!(lines.len(), expected, "{settings}");
    }
}

#[test]
fn public_advice_in_json_points_to_each_exception_and_keeps_paths_private() {
    let path = Path::new("../../target/check-json-public.toml");
    fs::write(
        path,
        "[[sites]]\nhost='example.com'\nport=8001\naccess.allow=['192.0.2.1']\n\
         [[sites.paths]]\nprefix='/private'\nblock=true\n\
         [[sites.paths]]\nexact='/private/up'\npublic=true\n\
         [[sites.paths]]\nexact='/index.php/up'\npublic = true\n\
         [[sites.paths]]\nexact='/index.php/private/up'\npublic=true\n\
         [[sites]]\nhost='other.example.com'\nport=8002\n\
         [[sites.paths]]\nexact='/private/up'\npublic=true\n\
         [[sites.paths]]\nexact='/index.php/up'\npublic=true\n\
         [[sites.paths]]\nprefix='/admin'\naccess.allow=['192.0.2.1']\n\
         [[sites.paths]]\nexact='/index.php/admin/up'\npublic=true\n\
         [[sites.paths]]\nexact='/admin/café'\npublic = true\n\
         [[sites.paths]]\nexact='/admin/cafe'\npublic = true\n\
         [[sites.paths]]\nexact='/a b'\npublic=true\n\
         [[sites.paths]]\nexact='/a b/c'\nport=8003\n\
         [[sites]]\nhost='third.example.com'\nport=8004\naccess.allow=['192.0.2.1']\n\
         [[sites.paths]]\nprefix='/private'\nblock=true\n\
         [[sites.paths]]\nexact='/private/a b'\npublic=true\n\
         [[sites.paths]]\nexact='/index.php/a b'\npublic=true",
    )
    .unwrap();
    let mut report = Report::default();
    load(path, |kind, at, message| {
        report.add(kind, Level::Advice, Some(at), message);
    })
    .unwrap();
    assert_eq!(
        json(report, ExitCode::SUCCESS),
        serde_json::json!({"version":1, "ok":true, "diagnostics":[
            {"kind":"public_blocked", "result":"advice", "line":10, "column":8},
            {"kind":"public_readings", "result":"advice", "line":13, "column":10},
            {"kind":"public_blocked", "result":"advice", "line":16, "column":8},
            {"kind":"public_readings", "result":"advice", "line":31, "column":8},
            {"kind":"public_spelling", "result":"advice", "line":34, "column":10},
            {"kind":"public_spelling", "result":"advice", "line":40, "column":8},
            {"kind":"public_blocked", "result":"advice", "line":53, "column":8},
            {"kind":"public_spelling", "result":"advice", "line":56, "column":8}
        ]})
    );
}

#[test]
fn json_keeps_file_order_and_never_quotes_a_diagnostic() {
    let mut report = Report::default();
    let at = |line| Location { line, column: 1 };
    let denied = io::Error::new(io::ErrorKind::PermissionDenied, "private");
    server::connection(
        &mut report,
        at(8),
        None,
        None,
        Err(server::Failure::Connection(denied)),
    );
    server::connection(
        &mut report,
        at(7),
        Some(8001),
        None,
        Err(server::Failure::NotChecked),
    );
    report.add(Kind::OpenFiles, Level::Advice, Some(at(1)), "private");
    assert_eq!(
        json(report, ExitCode::FAILURE),
        serde_json::json!({"version":1, "ok":false, "diagnostics":[
            {"kind":"open_files", "result":"advice", "line":1, "column":1},
            {"kind":"application", "result":"error", "line":7, "column":1},
            {"kind":"php_fpm", "result":"advice", "line":8, "column":1}
        ]})
    );
}

fn empty_folder() -> certificates::Folder {
    certificates::Folder::new("../../target/check-dns-empty".into()).unwrap()
}

pub(super) fn names<'a>(config: &'a Config, locations: &Locations) -> Vec<(&'a str, Location)> {
    acme_names(config, locations, Some(&empty_folder()), |_, _| {})
}

#[tokio::test(start_paused = true)]
async fn dns_advice_identifies_each_name_and_keeps_json_private() {
    let (config, locations) = file(
        "check-dns",
        r#"[acme]
[[sites]]
host = "shop.example.co.uk"
port = 8001
aliases = [
  "office.INTERNAL",
  "www.example.co.uk",
  "local.example.co.uk",
]
redirect_from = ["old.example.co.uk"]
"#,
    );
    let mut report = Report::default();
    let mut asked = Vec::new();
    let lookup = |name: String| {
        asked.push(name.clone());
        std::future::ready(match name.as_str() {
            "shop.example.co.uk" => Ok(vec![]),
            "www.example.co.uk" => Ok(vec![
                "192.0.2.1".parse().unwrap(),
                "2001:db8::1".parse().unwrap(),
            ]),
            "local.example.co.uk" => Ok(vec!["2001:db8::2".parse().unwrap()]),
            _ => Err(io::ErrorKind::NotFound.into()),
        })
    };
    let bind = |ip: std::net::IpAddr| {
        if ip == "2001:db8::1".parse::<std::net::IpAddr>().unwrap() {
            Err(io::ErrorKind::AddrNotAvailable.into())
        } else {
            Ok(())
        }
    };
    dns::check(
        names(&config, &locations),
        Format::Json,
        &mut report,
        tokio::time::Instant::now() + TIME_LIMIT,
        lookup,
        bind,
    )
    .await;
    assert_eq!(
        report.diagnostics.len(),
        3,
        "expected DNS advice for missing, differing and unknown records"
    );
    assert_eq!(
        asked,
        [
            "shop.example.co.uk",
            "www.example.co.uk",
            "local.example.co.uk",
            "old.example.co.uk"
        ]
    );
    let messages = &report.diagnostics;
    assert!(messages[0].message.contains("shop.example.co.uk"));
    assert!(messages[0].message.contains("no A or AAAA"));
    for part in [
        "www.example.co.uk",
        "2001:db8::1",
        "not on this server",
        "old",
        "Remove",
    ] {
        assert!(
            messages[1].message.contains(part),
            "{}",
            messages[1].message
        );
    }
    assert!(!messages[1].message.contains("NAT"));
    assert!(!messages[1].message.contains("CDN"));
    assert!(!messages[1].message.contains("192.0.2.1"));
    assert!(messages[2].message.contains("old.example.co.uk"));
    assert!(!messages[2].message.contains("no A or AAAA"));
    assert_eq!(
        json(report, ExitCode::SUCCESS),
        serde_json::json!({"version":1,"ok":true,"diagnostics":[
            {"kind":"dns_missing","result":"advice","line":3,"column":8},
            {"kind":"dns_address","result":"advice","line":7,"column":3},
            {"kind":"dns_unknown","result":"advice","line":10,"column":18}
        ]})
    );
}

#[tokio::test(start_paused = true)]
async fn dns_has_one_deadline_even_when_thousands_of_names_wait() {
    use tokio::time::Instant;

    let mut input =
        String::from("[acme]\n[[sites]]\nhost='shop.example.co.uk'\nport=8001\naliases=[\n");
    for i in 0..4096 {
        writeln!(input, "'alias{i}.example.co.uk',").unwrap();
    }
    input.push(']');
    let (config, locations) = file("check-dns-deadline", &input);
    let mut report = Report::default();
    let mut starts = 0;
    let lookup = |_: String| {
        starts += 1;
        std::future::pending()
    };
    let start = Instant::now();
    dns::check(
        names(&config, &locations),
        Format::Json,
        &mut report,
        tokio::time::Instant::now() + TIME_LIMIT,
        lookup,
        |_| unreachable!(),
    )
    .await;
    assert_eq!(starts, 4);
    assert_eq!(start.elapsed(), Duration::from_secs(6));
    assert_eq!(report.diagnostics.len(), 4097);
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.level == Level::Advice && !d.message.contains("no A or AAAA"))
    );
}

#[tokio::test(start_paused = true)]
async fn dns_skips_private_names_and_needs_acme() {
    let (mut config, locations) = file(
        "check-dns-private",
        r#"[[sites]]
host = "shop.example.co.uk"
port = 8001
aliases = ["Intranet", "x.local", "a.home.arpa", "a.example.com", "a.test"]
"#,
    );
    let mut report = Report::default();
    let never =
        |_: String| -> std::future::Ready<io::Result<Vec<std::net::IpAddr>>> { unreachable!() };
    dns::check(
        names(&config, &locations),
        Format::Json,
        &mut report,
        tokio::time::Instant::now() + TIME_LIMIT,
        never,
        |_| unreachable!(),
    )
    .await;
    config.acme = Some(pitu_config::Acme::default());
    // The file parser already refuses wildcards.
    config.sites[0].host = "*.example.co.uk".into();
    dns::check(
        names(&config, &locations),
        Format::Json,
        &mut report,
        tokio::time::Instant::now() + TIME_LIMIT,
        never,
        |_| unreachable!(),
    )
    .await;
    assert!(report.diagnostics.is_empty());
}

#[tokio::test(start_paused = true)]
async fn dns_checks_both_families_and_only_absence_means_missing() {
    use std::net::IpAddr;

    let (config, locations) = file(
        "check-dns-answers",
        "[acme]\n[[sites]]\nhost='shop.example.co.uk'\nport=8001",
    );
    let v4 = "192.0.2.8".parse::<IpAddr>().unwrap();
    let v6 = "2001:db8::8".parse::<IpAddr>().unwrap();
    let negative = "failed to lookup address information: Name or service not known";
    for (answer, expected) in [
        (Ok(vec![v4, v6, v4]), "dns_address"),
        (Ok(vec![v6, v4]), "dns_address"),
        (
            Ok(vec!["0.0.0.0".parse().unwrap(), "::".parse().unwrap()]),
            "dns_address",
        ),
        (Ok(vec![]), "dns_missing"),
        (Err(io::Error::other(negative)), "dns_missing"),
        (
            Err(io::Error::other(format!("{negative} (resolver offline)"))),
            "dns_unknown",
        ),
        (
            Err(io::Error::other(
                "failed to lookup address information: Temporary failure in name resolution",
            )),
            "dns_unknown",
        ),
        (Err(io::ErrorKind::ConnectionRefused.into()), "dns_unknown"),
        (Err(io::ErrorKind::TimedOut.into()), "dns_unknown"),
        (Err(io::ErrorKind::PermissionDenied.into()), "dns_unknown"),
    ] {
        let dual = answer.as_ref().is_ok_and(|ips| ips.contains(&v4));
        let mut reply = Some(answer);
        let mut report = Report::default();
        dns::check(
            names(&config, &locations),
            Format::Json,
            &mut report,
            tokio::time::Instant::now() + TIME_LIMIT,
            |_| std::future::ready(reply.take().unwrap()),
            |_| Err(io::ErrorKind::AddrNotAvailable.into()),
        )
        .await;
        assert_eq!(report.diagnostics.len(), 1);
        let message = &report.diagnostics[0].message;
        if dual {
            for ip in [v4, v6] {
                assert_eq!(message.matches(&ip.to_string()).count(), 1, "{message}");
            }
        }
        let object = json(report, ExitCode::SUCCESS);
        assert_eq!(object["diagnostics"][0]["kind"], expected);
    }
}

#[tokio::test(start_paused = true)]
async fn dns_never_calls_a_nonempty_answer_missing() {
    use std::net::IpAddr;

    let (config, locations) = file(
        "check-dns-local",
        "[acme]\n[[sites]]\nhost='shop.example.co.uk'\nport=8001",
    );
    let v4 = "192.0.2.8".parse::<IpAddr>().unwrap();
    let v6 = "2001:db8::8".parse::<IpAddr>().unwrap();
    for addresses in [vec![v4], vec![v6], vec![v4, v6], vec![v6, v4, v6]] {
        for (error, expected) in [
            (None, None),
            (Some(io::ErrorKind::AddrNotAvailable), Some("dns_address")),
            (Some(io::ErrorKind::PermissionDenied), Some("dns_unknown")),
            (Some(io::ErrorKind::NotFound), Some("dns_unknown")),
        ] {
            let mut report = Report::default();
            dns::check(
                names(&config, &locations),
                Format::Json,
                &mut report,
                tokio::time::Instant::now() + TIME_LIMIT,
                |_| std::future::ready(Ok(addresses.clone())),
                move |_| error.map_or(Ok(()), |kind| Err(kind.into())),
            )
            .await;
            let output = json(report, ExitCode::SUCCESS);
            let entries = output["diagnostics"].as_array().unwrap();
            assert_eq!(entries.len(), usize::from(expected.is_some()));
            assert_eq!(entries.first().and_then(|d| d["kind"].as_str()), expected);
        }
    }
}
