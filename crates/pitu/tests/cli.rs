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
fn the_check_reports_certificates_and_still_succeeds() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-certs");
    let _ = std::fs::create_dir(folder);
    std::fs::write(format!("{folder}/shop.crt"), "nonsense").unwrap();
    let sites = "[[sites]]\nhost = 'example.com'\nport = 8001\n\
                 [[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 8002\n";
    let missing =
        format!("Site example.com has no HTTPS: {folder}/example.com.crt: it does not exist\n");
    let broken = format!(
        "Site shop has no HTTPS: {folder}/shop.crt: there is no valid PEM certificate in it\n"
    );
    let storage = format!("[acme]\nstorage = '{folder}/acme'\n");
    // With `[acme]`, a site without files is not a problem.
    for (start, expected) in [("", missing + &broken), (&storage, broken.clone())] {
        let file = format!("{folder}/pitu.toml");
        std::fs::write(&file, format!("{start}{sites}")).unwrap();
        let output = run(&["--check", &file, "--certificates", folder]);
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    }
}

#[test]
fn the_check_looks_at_the_authority_of_a_test_issuer() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-authority");
    let _ = std::fs::create_dir(folder);
    std::fs::write(format!("{folder}/broken.pem"), "nonsense").unwrap();
    for (name, reason) in [
        ("none.pem", "it does not exist"),
        ("broken.pem", "there is no valid PEM certificate in it"),
        ("", "this is not a file"),
    ] {
        let config = format!("{folder}/pitu.toml");
        let content = format!(
            "[acme]\nstorage = '{folder}/acme'\ndirectory_ca = '{folder}/{name}'\n\
             [[sites]]\nhost = 'example.com'\nport = 8001\n"
        );
        std::fs::write(&config, content).unwrap();
        let output = run(&["--check", &config, "--certificates", folder]);
        // Certificates are no reason to refuse a file.
        assert!(output.status.success());
        let expected =
            format!("No certificate can be requested: directory_ca: {folder}/{name}: {reason}\n");
        assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    }
}

#[test]
fn options_need_a_value_and_appear_once() {
    let file = "../../examples/pitu.toml";
    for arguments in [
        &["--check", file, "--listen", "127.0.0.1:0"][..],
        &["--check", file, "--certificates"],
        &[
            "--check",
            file,
            "--certificates",
            "a",
            "--certificates",
            "b",
        ],
        &["--serve", file, "--listen"],
        &["--serve", file, "--listen", "localhost"],
        &["--serve", file, "--listen-https", "443"],
        &["--serve", file, "--certificate", "a"],
        &["--version", file],
    ] {
        assert_eq!(run(arguments).status.code(), Some(2), "{arguments:?}");
    }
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
