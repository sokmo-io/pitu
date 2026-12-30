use serde_json::{Value, json};

use super::{Output, run, run_with};

fn report(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.ends_with('\n'));
    let report: Value = serde_json::from_str(text).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(report["ok"], code == 0);
    report
}

#[test]
fn invalid_input_has_one_private_diagnostic_before_any_probe() {
    let args = ["--check", "/dev/stdin", "--server", "--json"];
    for name in [
        "bad name".to_owned(),
        "a".repeat(4096),
        "bad\\u001bname".to_owned(),
    ] {
        let input = format!("[acme]\n[[sites]]\nport=1\nhost = \"{name}\"");
        let output = run_with(&args, &input);
        assert_eq!(
            report(&output, 1),
            json!({"version": 1, "ok": false, "diagnostics": [
                {"kind":"configuration", "result":"error", "line":4, "column":8}
            ]})
        );
    }
}

#[test]
fn unreadable_files_have_no_invented_location() {
    let output = run(&[
        "--check",
        "absent/private.toml",
        "--json",
        "--certificates",
        "private",
        "--server",
    ]);
    assert_eq!(
        report(&output, 1),
        json!({"version": 1, "ok": false, "diagnostics": [
            {"kind":"configuration", "result":"error", "line":null, "column":null}
        ]})
    );
}

#[test]
fn only_one_json_option_with_a_server_check() {
    for args in [
        &["--check", "missing", "--json"][..],
        &["--check", "missing", "--json", "--server", "--json"],
        &["--check", "missing", "--json", "--server", "--server"],
        &["--check", "missing", "--server", "--json=1"],
        &["--serve", "missing", "--json"],
        &["certs", "missing", "--json"],
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"");
        assert_ne!(output.stderr, b"");
    }
    let help = String::from_utf8(run(&["--help"]).stdout).unwrap();
    assert!(help.contains("--check <config> [--server [--json]]"));
}

#[test]
fn a_server_report_keeps_advice_and_errors_in_file_order() {
    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-json");
    std::fs::create_dir_all(root).unwrap();
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let input = format!(
        "[server]\nhttp=['{}']\n[acme]\nstorage='{root}/acme'\n\
         [[sites]]\nhost='shop.test'\npublic='{root}/missing'\nphp={{socket='/nonexistent/php.sock'}}\n\
         access.allow=['192.0.2.1']\n\
         [[sites.paths]]\nprefix='/private'\nblock=true\n\
         [[sites.paths]]\nexact='/private/up'\npublic=true\n\
         [[sites.paths]]\nexact='/index.php/up'\npublic=true\n\
         [[sites.paths]]\nexact='/a b'\npublic=true",
        busy.local_addr().unwrap()
    );
    let args = [
        "--check",
        "/dev/stdin",
        "--server",
        "--certificates",
        root,
        "--json",
    ];
    let output = run_with(&args, &input);
    let result = report(&output, 1);
    let diagnostics = result["diagnostics"].as_array().unwrap();
    let lines: Vec<_> = diagnostics
        .iter()
        .map(|d| d["line"].as_u64().unwrap())
        .collect();
    assert!(lines.is_sorted());
    for (kind, level, line) in [
        ("listener", "error", 2),
        ("acme_name", "advice", 6),
        ("public", "error", 7),
        ("public_blocked", "advice", 15),
        ("public_readings", "advice", 18),
        ("public_spelling", "advice", 21),
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|d| d["kind"] == kind && d["result"] == level && d["line"] == line),
            "{result}"
        );
    }
    assert!(!result.to_string().contains(root));
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn a_path_port_is_checked_once_at_its_first_use_even_if_php_is_unavailable() {
    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-path-ports");
    std::fs::create_dir_all(root).unwrap();
    let app = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let live = app.local_addr().unwrap().port();
    let down = tokio::net::TcpSocket::new_v4().unwrap();
    down.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = down.local_addr().unwrap().port();
    let input = format!(
        "[[sites]]\nhost='example.com'\nphp={{socket='{root}/missing.sock'}}\npublic='{root}/missing'\n\
         [[sites.paths]]\nexact='/small'\nlimits.body_mib=1\n\
         [[sites.paths]]\nprefix='/reports'\nport = {port}\n\
         [[sites.paths]]\nexact='/again'\nport={port}\n\
         [[sites.paths]]\nexact='/live'\nport={live}\n\
         [[sites.paths]]\nprefix='/live-too'\nport={live}\n\
         [[sites]]\nhost='other.example.com'\nport={port}\n"
    );
    let args = [
        "--check",
        "/dev/stdin",
        "--server",
        "--certificates",
        root,
        "--json",
    ];
    let output = run_with(&args[..5], &input);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stderr).unwrap();
    let address = format!("127.0.0.1:{port}");
    let failures: Vec<_> = text
        .lines()
        .filter(|line| line.contains(&address))
        .collect();
    assert_eq!(failures.len(), 1, "{text}");
    assert!(failures[0].starts_with("/dev/stdin:10:8: error:"), "{text}");
    assert!(failures[0].contains("/reports"), "{text}");
    assert!(!text.contains("/again"), "{text}");
    app.set_nonblocking(true).unwrap();
    app.accept().unwrap();
    assert_eq!(
        app.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let result = report(&run_with(&args, &input), 1);
    let applications: Vec<_> = result["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "application")
        .collect();
    assert_eq!(
        applications,
        [&json!({"kind":"application","result":"error","line":10,"column":8})]
    );
}

#[test]
fn a_bad_access_list_stops_the_server_check_before_any_probe() {
    let args = ["--check", "/dev/stdin", "--server", "--json"];
    let input = "[[sites]]\nhost='example.com'\nport=8001\naccess.allow = ['missing']";
    let output = run_with(&args[..3], input);
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.starts_with("/dev/stdin:4:17: Site 1"), "{text}");
    assert!(text.contains("[networks]"), "{text}");
    assert_eq!(
        report(&run_with(&args, input), 1)["diagnostics"],
        json!([{"kind":"configuration","result":"error","line":4,"column":17}])
    );
}

#[test]
fn the_server_check_probes_a_protected_application_directly() {
    let app = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = app.local_addr().unwrap().port();
    let input = format!(
        "[[sites]]\nhost='example.com'\nport={port}\naccess.deny=['0.0.0.0/0']\n\
         [[sites.paths]]\nexact='/up'\npublic=true"
    );
    let output = run_with(&["--check", "/dev/stdin", "--server", "--json"], &input);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    for item in result["diagnostics"].as_array().unwrap() {
        assert_ne!(item["kind"], "application", "{item}");
        assert_ne!(item["kind"], "configuration", "{item}");
    }
    app.set_nonblocking(true).unwrap();
    app.accept().unwrap();
}
