//! A rejected file needs the same correction wherever it is read.

use std::fs;
use std::path::Path;
use std::process::Command;

use pitu::config::Config;
use pitu::live::Live;
use serde_json::Value;

const GOOD: &str = "[[sites]]\nhost='example.com'\nport=8001";
const HINT: &str = "`hots` is no setting. Did you mean `host`?";

fn rejected(args: &[&str], json: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pitu"));
    cmd.args(args);
    if json {
        cmd.arg("--json");
    }
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let (answer, empty) = if json {
        (output.stdout, output.stderr)
    } else {
        (output.stderr, output.stdout)
    };
    assert_eq!(empty, b"");
    String::from_utf8(answer).unwrap()
}

#[test]
fn unknown_keys_in_text_and_on_reload() {
    let bad = concat!(env!("CARGO_TARGET_TMPDIR"), "/unknown-text.toml");
    let live = Live::new(Config::parse(GOOD).unwrap()).unwrap();
    for (key, message) in [
        ("hots", HINT),
        (
            "hsts_seconds",
            "`hsts_seconds` is no setting here. It belongs directly below `[sites.response]`.",
        ),
    ] {
        fs::write(bad, format!("[[sites]]\n  {key}='hidden value'")).unwrap();
        let expected = format!("{bad}:2:3: {message}");
        for args in [
            &["--check", bad][..],
            &["--serve", bad],
            &["plan", bad, bad],
        ] {
            assert_eq!(rejected(args, false).trim_end(), expected);
        }
        let error = live.reload(Path::new(bad)).err().unwrap();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn unknown_keys_in_json() {
    let bad = concat!(env!("CARGO_TARGET_TMPDIR"), "/unknown-json.toml");
    let good = concat!(env!("CARGO_TARGET_TMPDIR"), "/known.toml");
    fs::write(good, GOOD).unwrap();
    for key in [
        "hots",
        "hsts_seconds",
        &format!(r#""bad\u001b\n{}""#, "x".repeat(4096)),
    ] {
        let input = format!("[[sites]]\n  {key}='hidden value'");
        fs::write(bad, &input).unwrap();
        let error = Config::parse(&input).unwrap_err();
        let message = error.message();
        assert_eq!(
            rejected(&["--check", bad], false),
            format!("{bad}:2:3: {message}\n")
        );
        assert!(!message.contains(char::is_control));
        for (args, pointer) in [
            (&["--check", bad, "--server"][..], "/diagnostics/0/message"),
            (&["plan", bad, good], "/current_error"),
            (&["plan", good, bad], "/refusal_reason"),
            (&["plan", bad, "--questions", good], "/error"),
        ] {
            let text = rejected(args, true);
            assert!(!text.contains("hidden value") && !text.contains(bad));
            assert!(text.len() < 1024);
            let report: Value = serde_json::from_str(&text).unwrap();
            let reason = report.pointer(pointer).and_then(Value::as_str);
            if key.starts_with('"') {
                // It is no setting name, so the report only says where it is.
                assert!(!text.contains("bad\\") && !text.contains("xxx"), "{text}");
                assert!(reason.is_none_or(|reason| reason.contains("line 2, column 3")));
                continue;
            }
            let reason = reason.unwrap();
            assert!(!reason.contains(char::is_control));
            if pointer.starts_with("/diagnostics") {
                assert_eq!(report["diagnostics"][0]["line"], 2);
                assert_eq!(report["diagnostics"][0]["column"], 3);
                assert_eq!(reason, message);
            } else {
                assert!(
                    reason.contains("line 2, column 3") && reason.contains(message),
                    "{reason}"
                );
            }
        }
    }
}
