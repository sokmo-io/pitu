//! Exercise the installed command's output and exit codes.

use std::io::Write;
use std::process::{Command, Output, Stdio};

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
fn the_check_names_a_folder_that_pitu_cannot_use() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-folders");
    for name in ["shop/public", "whole/public"] {
        std::fs::create_dir_all(format!("{folder}/{name}")).unwrap();
    }
    std::fs::write(format!("{folder}/whole/artisan"), "").unwrap();
    let file = format!("{folder}/pitu.toml");
    for (name, reason) in [
        ("shop/public", None),
        ("shop/none", Some("it does not exist")),
        (
            "whole",
            Some("it has artisan in it, so it is the whole application. Name its public folder"),
        ),
    ] {
        let public = format!("{folder}/{name}");
        let site = format!("[[sites]]\nhost = 'example.com'\nport = 8001\npublic = '{public}'\n");
        std::fs::write(&file, site).unwrap();
        let output = run(&["--check", &file]);
        // As with a certificate, this is no reason to refuse the file.
        assert!(output.status.success());
        let said = String::from_utf8(output.stderr).unwrap();
        let line = reason.map(|reason| {
            format!(
                "Site example.com: the public folder \"{public}\" is not used: {reason}. The \
                 application gets these requests.\n"
            )
        });
        assert_eq!(said.contains("is not used"), line.is_some(), "{said}");
        assert!(said.contains(&line.unwrap_or_default()), "{said}");
    }
}

#[test]
fn the_check_names_the_first_folder_that_makes_a_socket_unsafe() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-socket");
    let public = format!("{folder}/public");
    std::fs::create_dir_all(&public).unwrap();
    std::fs::write(format!("{public}/index.php"), "").unwrap();
    let file = format!("{folder}/pitu.toml");
    let site = format!(
        "[[sites]]\nhost = 'example.com'\npublic = '{public}'\n\
         php = {{ socket = '/tmp/pitu/none/shop.sock' }}\n"
    );
    std::fs::write(&file, site).unwrap();
    let output = run(&["--check", &file]);
    assert!(output.status.success());
    // It is a link on macOS.
    let place = std::fs::canonicalize("/tmp").unwrap();
    let expected = format!(
        "Site example.com: the socket \"/tmp/pitu/none/shop.sock\" is not used: others than the \
         owner may write in {place:?}. Each folder and link on the way to a socket has to belong \
         to root or to the user of Pitu, and nobody else may write there. The site answers with \
         502 until a reload finds this solved.\n"
    );
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains(&expected), "{said}");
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

/// Give the command a text on its standard input, and wait until it ends.
fn run_with(args: &[&str], input: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pitu"));
    let command = command.args(args).stdin(Stdio::piped());
    let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = command.spawn().unwrap();
    // It can end without reading, which closes the pipe.
    let _ = process.stdin.take().unwrap().write_all(input.as_bytes());
    process.wait_with_output().unwrap()
}

#[path = "../../pitu-config/tests/documentation/examples.rs"]
mod examples;

#[test]
fn the_command_checks_every_documented_configuration() {
    examples::all(|place, input, invalid| {
        let output = run_with(&["--check", "/dev/stdin"], input);
        assert_eq!(
            output.status.code(),
            Some(i32::from(invalid)),
            "{place}: {output:?}"
        );
    });
}

#[test]
fn only_the_check_reads_a_pipe() {
    let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
    let output = run_with(&["--check", "/dev/stdin"], site);
    assert!(output.status.success(), "{output:?}");
    let output = run_with(
        &["--check", "/dev/stdin"],
        "[[sites]]\nhost = 'a b'\nport = 1\n",
    );
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.starts_with("/dev/stdin:2:8: Site 1"), "{error}");
    // A server reads its file again later, when nobody writes any more.
    let output = run_with(&["--serve", "/dev/stdin", "--listen", "192.0.2.1:1"], site);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(error, "/dev/stdin: this is not a file\n");
}

#[test]
fn a_pipe_is_read_up_to_a_limit() {
    let output = run_with(
        &["--check", "/dev/stdin"],
        &" ".repeat(16 * 1024 * 1024 + 1),
    );
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(error, "/dev/stdin: the file is larger than 16 MiB\n");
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
        &["--check", file, "--uploads", "a"],
        &["--serve", file, "--uploads"],
        &["--serve", file, "--uploads", "a", "--uploads", "b"],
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

fn unwritable_stderr() -> Stdio {
    #[cfg(target_os = "linux")]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap()
            .into()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // A closed socket also fails on the first write.
        let (writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(reader);
        std::os::fd::OwnedFd::from(writer).into()
    }
}

#[test]
fn unwritable_stderr_preserves_exit_codes() {
    for (args, code) in [(&["--serve", "Cargo.toml"][..], 1), (&["--serve"], 2)] {
        let status = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .args(args)
            .stderr(unwritable_stderr())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code), "{args:?}");
    }
}

#[test]
fn unwritable_stderr_still_serves_the_site() {
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let file = concat!(env!("CARGO_TARGET_TMPDIR"), "/unwritable-stderr.toml");
    let site =
        "[[sites]]\nhost = 'example.com'\nredirect_from = ['www.example.com']\nport = 8001\n";
    std::fs::write(file, site).unwrap();
    // The listening address cannot be read from the log.
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_pitu"))
            .args(["--serve", file, "--listen", &address.to_string()])
            .stderr(unwritable_stderr())
            .spawn()
            .unwrap(),
    );
    let limit = Duration::from_secs(10);
    let start = Instant::now();
    let mut client = loop {
        assert_eq!(server.0.try_wait().unwrap(), None);
        if let Ok(client) = TcpStream::connect_timeout(&address, limit) {
            break client;
        }
        assert!(start.elapsed() < limit, "Pitu did not start");
        std::thread::sleep(Duration::from_millis(10));
    };
    client.set_read_timeout(Some(limit)).unwrap();
    client.set_write_timeout(Some(limit)).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: www.example.com\r\n\r\n")
        .unwrap();
    let mut status = String::new();
    BufReader::new(client).read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 308 "), "{status}");
}
