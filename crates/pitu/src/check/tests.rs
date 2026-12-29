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

fn json(report: Report, expected: ExitCode) -> serde_json::Value {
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
    load(path, |kind, at, text| {
        report.add(kind, Level::Advice, Some(at), text);
    })
    .unwrap();
    assert_eq!(
        json(report, ExitCode::SUCCESS),
        json!({"version":1, "ok":true, "diagnostics":[
            {"kind":"test_issuer", "result":"advice", "line":2, "column":11},
            {"kind":"acme_name", "result":"advice", "line":4, "column":6}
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
