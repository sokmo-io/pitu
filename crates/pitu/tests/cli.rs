//! Exercise the installed command's output and exit codes.

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pitu"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn version_and_help() {
    let version = run(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("pitu ", env!("CARGO_PKG_VERSION"))
    );
    let help = run(&["--help"]);
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--check <config>")
    );
}

#[test]
fn checks_the_example() {
    let output = run(&["--check", "../../examples/pitu.toml"]);
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("configuration is valid")
    );
}

#[test]
fn distinguishes_file_errors_from_bad_arguments() {
    for path in ["missing-file.toml", "Cargo.toml"] {
        let output = run(&["--check", path]);
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8(output.stderr).unwrap().contains(path));
    }
    assert_eq!(run(&["--check"]).status.code(), Some(2));
    assert_eq!(run(&["--unknown"]).status.code(), Some(2));
}
