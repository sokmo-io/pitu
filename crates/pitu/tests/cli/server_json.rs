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
         [[sites]]\nhost='shop.test'\npublic='{root}/missing'\nphp={{socket='/nonexistent/php.sock'}}",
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
