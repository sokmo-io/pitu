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
    let advice = format!(
        "{folder}/pitu.toml:4:8: advice: Pitu cannot get a public certificate for example.com. Use a public name you control.\n\
         {folder}/pitu.toml:8:8: advice: Pitu cannot get a public certificate for shop.example.com. Use a public name you control.\n"
    );
    // With `[acme]`, a site without files is not a problem.
    for (start, expected) in [("", missing + &broken), (&storage, advice + &broken)] {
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
fn the_check_distinguishes_the_test_issuer_from_similar_addresses() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-issuer");
    let _ = std::fs::create_dir(folder);
    let args = ["--check", "/dev/stdin", "--certificates", folder];
    for (host, staging) in [
        ("acme-staging-v02.api.letsencrypt.org", true),
        ("ACME-STAGING-V02.api.letsencrypt.org:443", true),
        ("acme-v02.api.letsencrypt.org", false),
        ("acme-staging-v02.api.letsencrypt.org.example.com", false),
        ("example.com/acme-staging-v02.api.letsencrypt.org", false),
    ] {
        let input = format!(
            "# directory = 'https://acme-staging-v02.api.letsencrypt.org/directory'\n\
             [acme]\nstorage = '{folder}/acme'\ndirectory = 'https://{host}/directory'\n\
             [[sites]]\nhost = 'example.com'\nport = 8001\n"
        );
        let output = run_with(&args, &input);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(output.stdout, b"/dev/stdin: configuration is valid\n");
        let expected = if staging {
            "/dev/stdin:4:13: advice: Browsers do not trust certificates from the Let's Encrypt \
             test issuer. Remove directory from [acme] before going live.\n"
        } else {
            ""
        };
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!(
                "{expected}/dev/stdin:6:8: advice: Pitu cannot get a public certificate for example.com. Use a public name you control.\n"
            ),
            "{host}"
        );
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
        let expected = format!(
            "{config}:5:8: advice: Pitu cannot get a public certificate for example.com. Use a public name you control.\n\
                     No certificate can be requested: directory_ca: {folder}/{name}: {reason}\n"
        );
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
fn a_quoted_port_has_a_correction_at_the_value() {
    for port in ["\"8001\"", "'8001'", "'123456789'", "'bad\\nvalue'"] {
        let site = format!("[[sites]]\nhost = 'example.com'\nport = {port}\n");
        let output = run_with(&["--check", "/dev/stdin"], &site);
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            error,
            "/dev/stdin:3:8: write a port from 1 to 65535 without quotes, for example port = 8001.\n"
        );
    }
}

#[test]
fn a_check_without_permission_suggests_the_service_user() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    // Root can read the files even without permission.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let private = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-private");
    fs::create_dir_all(private).unwrap();
    let certs = format!("{private}/certs");
    let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
    for folder in [private, &certs] {
        fs::set_permissions(private, Permissions::from_mode(0o000)).unwrap();
        let output = run_with(&["--check", "/dev/stdin", "--certificates", folder], site);
        fs::set_permissions(private, Permissions::from_mode(0o700)).unwrap();
        assert!(output.status.success(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(folder) && error.contains("permission denied"),
            "{error}"
        );
        assert!(error.contains("sudo -u pitu"), "{error}");
        assert!(error.contains("the owner of the files"), "{error}");
    }
}

#[test]
fn bad_arguments_name_the_option_and_show_an_example() {
    let file = "missing.toml";
    for (name, example, invalid) in [
        ("--check", "pitu.toml", ""),
        ("--serve", "pitu.toml", ""),
        ("--certificates", "/var/lib/pitu/certs", ""),
        ("--uploads", "/var/lib/pitu/uploads", ""),
        ("--listen", "127.0.0.1:8080", "localhost:8080"),
        ("--listen-https", "127.0.0.1:8443", "127.0.0.1:65536"),
    ] {
        let prefix = if matches!(name, "--check" | "--serve") {
            &[][..]
        } else {
            &["--serve", file][..]
        };
        for (tail, reason) in [
            (&[name][..], "needs"),
            (&[name, "--help"][..], "needs"),
            (&[name, invalid][..], "needs"),
            (&[name, example, name, example][..], "once"),
        ] {
            let args = [prefix, tail].concat();
            let output = run(&args);
            let error = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(2), "{args:?}: {error}");
            assert!(error.contains(reason), "{args:?}: {error}");
            assert!(
                error.contains(&format!("{name} {example}")),
                "{args:?}: {error}"
            );
            assert_eq!(error.lines().count(), 1, "{error}");
        }
    }
}

#[test]
fn a_misspelt_option_is_suggested_but_never_used() {
    for (args, expected) in [
        (&["--chek", "missing.toml"][..], "--check"),
        (&["--sevre"], "--serve"),
        (&["--helpp"], "--help"),
        (&["--versiom"], "--version"),
        (&["--check", "a", "--certificate", "b"], "--certificates"),
        (&["--serve", "a", "--upload"], "--uploads"),
        (&["--serve", "a", "--litsen"], "--listen"),
        (&["--serve", "a", "--listen-http"], "--listen-https"),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(&format!("Did you mean {expected}?")),
            "{error}"
        );
        assert!(error.contains("pitu --help"), "{error}");
    }
    for name in ["--unknown", "--ch", "check", "--che\nk", "--chéck", "-x"] {
        let output = run(&[name]);
        assert_eq!(output.status.code(), Some(2));
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!error.contains("Did you mean"), "{error}");
        assert_eq!(error.lines().count(), 1);
    }
}

#[test]
fn an_attached_value_never_appears_in_an_option_error() {
    for (prefix, name, hint) in [
        (&[][..], "--chek", " Did you mean --check?"),
        (&["--serve", "a"], "--litsen", " Did you mean --listen?"),
        (&["--check", "a"], "--unknown", ""),
    ] {
        let flag = format!("{name}=private=one\ntwo");
        let output = run(&[prefix, &[&flag]].concat());
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, b"");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("Unexpected argument {name:?}.{hint} Try pitu --help\n")
        );
    }
    for (prefix, name) in [
        (&[][..], "--serve"),
        (&[], "--help"),
        (&["--serve", "a"], "--listen"),
    ] {
        let flag = format!("{name}=private");
        let output = run(&[prefix, &[&flag]].concat());
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("Unexpected = after {name}. Try pitu --help\n")
        );
    }
}

#[test]
fn plan_suggests_only_close_spellings_of_its_options() {
    for (args, expected) in [
        (&["plan", "a", "--question", "b"][..], "--questions?"),
        (
            &["plan", "a", "b", "--jsno"],
            "--json, as the last argument?",
        ),
        (
            &["plan", "a", "--questions", "b", "--jsn=private"],
            "--json, as the last argument?",
        ),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, b"");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(&format!("Did you mean {expected}")),
            "{error}"
        );
        assert!(!error.contains("private"));
    }
    let output = run(&["plan", "a", "b", "--unknown=private"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stderr, run(&["plan"]).stderr);
}

#[test]
fn misplaced_and_unknown_arguments_have_a_next_step() {
    for (args, name, example) in [
        (
            &["--listen", "localhost:8080"][..],
            "--listen",
            "pitu --serve pitu.toml --listen 127.0.0.1:8080",
        ),
        (
            &["--check", "a", "--uploads", "b"],
            "--uploads",
            "as in pitu --check pitu.toml",
        ),
        (&["--check", "-staging.toml"], "--check", "Put ./ before"),
        (
            &["--check", "a", "--listen", "127.0.0.1:0"],
            "--listen",
            "as in pitu --check pitu.toml",
        ),
        (
            &["--check", "a", "--listen-https", "127.0.0.1:0"],
            "--listen-https",
            "as in pitu --check pitu.toml",
        ),
        (
            &["--serve", "a", "--check", "b"],
            "--check",
            "--check pitu.toml",
        ),
        (
            &["--check", "a", "--questions", "b"],
            "--questions",
            "pitu plan next.toml --questions questions.toml",
        ),
        (&["--help", "extra"], "--help", "pitu --help"),
        (&["--version", "--version"], "--version", "pitu --version"),
        (&["--unknown\nextra"], "--unknown", "pitu --help"),
        (
            &["--serve", "a", "--certificate", "b"],
            "--certificate",
            "pitu --help",
        ),
    ] {
        let output = run(args);
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(error.contains(name) && error.contains(example), "{error}");
        assert_eq!(error.lines().count(), 1, "{error}");
    }
}

#[test]
fn an_unknown_argument_cannot_fill_the_log_or_add_a_line() {
    for text in ["\n", "\r", "\x1b", "é", "a"] {
        let name = format!("--unknown{}", text.repeat(4096));
        let output = run(&[&name]);
        assert_eq!(output.status.code(), Some(2));
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.starts_with("Unexpected argument") && error.contains("--unknown"));
        assert_eq!(error.lines().count(), 1);
        assert!(error.len() < 1024);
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
    use std::net::{SocketAddr, TcpStream, UdpSocket};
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
    // The listening address cannot be read from the log. UDP only chooses the number: on macOS a program that
    // another test starts right now can inherit an open TCP port, and would take the request instead of Pitu.
    let limit = Duration::from_secs(10);
    let first_line = |address: SocketAddr| -> Result<String, String> {
        let mut server = Server(
            Command::new(env!("CARGO_BIN_EXE_pitu"))
                .args(["--serve", file, "--listen", &address.to_string()])
                .stderr(unwritable_stderr())
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        let mut client = loop {
            if let Some(status) = server.0.try_wait().unwrap() {
                return Err(format!("Pitu ended: {status}"));
            }
            if let Ok(client) = TcpStream::connect_timeout(&address, limit) {
                break client;
            }
            assert!(start.elapsed() < limit, "Pitu did not start");
            std::thread::sleep(Duration::from_millis(10));
        };
        client.set_read_timeout(Some(limit)).unwrap();
        client.set_write_timeout(Some(limit)).unwrap();
        let mut line = String::new();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: www.example.com\r\n\r\n")
            .and_then(|()| BufReader::new(client).read_line(&mut line))
            .map_err(|error| error.to_string())?;
        Ok(line)
    };
    // Another program can have the TCP port of that number, so a few numbers are tried.
    let mut others = Vec::new();
    while others.len() < 5 {
        let number = UdpSocket::bind("127.0.0.1:0").unwrap();
        match first_line(number.local_addr().unwrap()) {
            Ok(line) if line.starts_with("HTTP/1.1 308 ") => return,
            other => others.push(other),
        }
    }
    panic!("{others:?}");
}

#[test]
fn plain_check_gives_acme_advice_at_each_name() {
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-names");
    std::fs::create_dir_all(folder).unwrap();
    let path = format!("{folder}/file.toml");
    let sites = "[[sites]]\nhost = 'localhost'\nport = 8001\n\
                 aliases = [\n  'shop.TEST', 'mytest.com']\nredirect_from = ['old.123']\n\
                 [[sites]]\nhost = 'test.Example.com'\nport = 8002\n";
    for (acme, input, mistakes) in [
        (true, sites.to_owned(), true),
        (false, sites.to_owned(), false),
        (
            true,
            sites
                .replace("localhost", "localhost.com")
                .replace("shop.TEST", "shop.TEST.com")
                .replace("old.123", "old.123a.com")
                .replace("test.Example.com", "test.myexample.com"),
            false,
        ),
    ] {
        let prefix = if acme { "[acme]\n" } else { "" };
        std::fs::write(&path, format!("{prefix}{input}")).unwrap();
        let output = run(&["--check", &path, "--certificates", folder]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            output.stdout,
            format!("{path}: configuration is valid\n").as_bytes()
        );
        let said = String::from_utf8(output.stderr).unwrap();
        let advice: Vec<_> = said
            .lines()
            .filter(|line| line.contains(": advice:"))
            .collect();
        if mistakes {
            assert_eq!(advice.len(), 4, "{said}");
            for (line, (at, name)) in advice.iter().zip([
                ("3:8", "localhost"),
                ("6:3", "shop.TEST"),
                ("7:18", "old.123"),
                ("9:8", "test.Example.com"),
            ]) {
                assert_eq!(
                    *line,
                    format!(
                        "{path}:{at}: advice: Pitu cannot get a public certificate for {name}. Use a public name you control."
                    )
                );
            }
        } else {
            assert!(advice.is_empty(), "{said}");
        }
    }
}

#[test]
fn acme_advice_matches_whole_labels_only() {
    use std::fmt::Write as _;
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-suffixes");
    std::fs::create_dir_all(folder).unwrap();
    // The default folder may belong to a Pitu that runs on this machine.
    let mut input =
        format!("[acme]\nstorage='{folder}/acme'\n[[sites]]\nhost='intranet'\nport=1\naliases=[\n");
    let mut expected = vec!["intranet".to_owned()];
    for suffix in [
        "alt",
        "in-addr.arpa",
        "ip6.arpa",
        "test",
        "LOCAL",
        "Internal",
        "example",
        "invalid",
        "localhost",
        "home.arpa",
        "example.com",
        "EXAMPLE.NET",
        "example.org",
    ] {
        for prefix in ["a".to_owned(), "a.b".to_owned(), "a".repeat(63)] {
            let name = format!("{prefix}.{suffix}");
            writeln!(input, "'{name}', '{name}.com.au',").unwrap();
            expected.push(name);
        }
        writeln!(input, "'a.my{suffix}',").unwrap();
        if suffix.contains('.') {
            writeln!(input, "'{suffix}',").unwrap();
            expected.push(suffix.to_owned());
        }
    }
    for name in ["shop.ab--cd.com", "AB--cd.com"] {
        writeln!(input, "'{name}',").unwrap();
        expected.push(name.to_owned());
    }
    input.push_str(
        "'co.uk', 'shop.lan', 'a.home', 'shop.123a', 'a.xn--p1ai', 'a--b.com', 'abc--d.com']",
    );
    let output = run_with(&["--check", "/dev/stdin", "--certificates", folder], &input);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(said.lines().count(), expected.len(), "{said}");
    for (line, name) in said.lines().zip(expected) {
        assert!(line.contains(&format!("for {name}. ")), "{line}");
    }
}

#[test]
fn acme_name_advice_requires_a_valid_file() {
    for bad in ["192.0.2.1", "*.test", "a..local", "LOCALHOST", "host.test."] {
        let input = format!("[acme]\n[[sites]]\nhost='localhost'\nport=1\naliases=['{bad}']");
        let output = run_with(&["--check", "/dev/stdin"], &input);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let said = String::from_utf8(output.stderr).unwrap();
        assert!(said.starts_with("/dev/stdin:5:"), "{said}");
        assert!(!said.contains("advice:"), "{said}");
    }
}

#[test]
fn server_check_validates_before_looking_at_the_machine() {
    let output = run_with(
        &["--check", "/dev/stdin", "--server"],
        "[[sites]]\nhost='example.com'\nport=0",
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("/dev/stdin:3:6:")
    );
    for args in [
        &["--serve", "missing", "--server"][..],
        &["certs", "missing", "--server"],
        &["--check", "missing", "--server", "--server"],
    ] {
        assert_eq!(run(args).status.code(), Some(2));
    }
}

#[test]
fn server_check_reports_a_missing_folder_without_creating_it() {
    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-missing");
    std::fs::create_dir_all(root).unwrap();
    let input = format!(
        "[acme]\nstorage = '{root}/acme'\n[[sites]]\nhost = 'example.com'\n\
         public = '{root}/public'\nphp = {{ socket = '{root}/php.sock' }}\n"
    );
    let args = ["--check", "/dev/stdin", "--certificates", root, "--server"];
    let plain = run_with(&args[..4], &input);
    assert_eq!(plain.status.code(), Some(0), "{plain:?}");
    let server = run_with(&args, &input);
    assert_eq!(server.status.code(), Some(1), "{server:?}");
    assert_eq!(plain.stdout, server.stdout);
    let said = String::from_utf8(server.stderr).unwrap();
    assert!(
        said.lines().any(|line| {
            line.starts_with("/dev/stdin:5:10: error:")
                && line.contains("it does not exist")
                && line.contains("Check the public folder")
        }),
        "{said}"
    );
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn server_check_connects_without_sending_a_request_or_ordering_a_certificate() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::Duration;

    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-running");
    std::fs::create_dir_all(root).unwrap();
    let app = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let second = TcpListener::bind("127.0.0.1:0").unwrap();
    // Reserve the port without listening so another test cannot take it.
    let down = tokio::net::TcpSocket::new_v4().unwrap();
    down.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let file = format!("{root}/pitu.toml");
    let input = format!(
        "[server]\nhttp = ['{}']\nhttps = ['{}']\n\
        [acme]\ndirectory = 'https://{}/directory'\nstorage = '{root}/acme'\n\
        [[sites]]\nhost = 'app.test'\nport = {}\n\
        [[sites]]\nhost = 'down.test'\nport = {}\n",
        busy.local_addr().unwrap(),
        second.local_addr().unwrap(),
        issuer.local_addr().unwrap(),
        app.local_addr().unwrap().port(),
        down.local_addr().unwrap().port()
    );
    std::fs::write(&file, &input).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .args(["--check", &file, "--server", "--certificates", root])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(child.wait_with_output().unwrap());
    });
    let output = finished
        .recv_timeout(Duration::from_secs(5))
        .expect("the application never answers");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stdout,
        format!("{file}: configuration is valid\n").as_bytes()
    );
    let said = String::from_utf8(output.stderr).unwrap();
    let errors: Vec<_> = said
        .lines()
        .filter(|line| line.contains(": error:"))
        .collect();
    assert_eq!(errors.len(), 3, "{said}");
    // macOS does not answer for a port that nobody listens on, Linux refuses.
    let down = if cfg!(target_os = "linux") {
        "Start the application"
    } else {
        "its port"
    };
    for (message, (line, problem, step)) in errors.iter().zip([
        (2, "Cannot bind", "choose another port"),
        (3, "Cannot bind", "choose another port"),
        (12, "127.0.0.1:", down),
    ]) {
        assert!(message.starts_with(&format!("{file}:{line}:")), "{message}");
        assert!(
            message.contains(problem) && message.contains(step),
            "{message}"
        );
    }
    app.set_nonblocking(true).unwrap();
    let (mut stream, _) = app.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    issuer.set_nonblocking(true).unwrap();
    assert_eq!(
        issuer.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!std::path::Path::new(&format!("{root}/acme")).exists());
    assert_eq!(std::fs::read_to_string(file).unwrap(), input);
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn plain_check_prints_validation_between_advice_and_disk_problems() {
    use std::fs::{self, File};

    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-order");
    fs::create_dir_all(folder).unwrap();
    let file = format!("{folder}/pitu.toml");
    let output = format!("{folder}/output");
    fs::write(format!("{folder}/example.com.crt"), "broken").unwrap();
    fs::write(
        &file,
        format!(
            "[acme]\ndirectory = 'https://acme-staging-v02.api.letsencrypt.org/directory'\n\
             [[sites]]\nhost = 'example.com'\nport = 8001\npublic = '{folder}/missing'\n"
        ),
    )
    .unwrap();
    let both = File::create(&output).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .args(["--check", &file, "--certificates", folder])
        .stdout(both.try_clone().unwrap())
        .stderr(both)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        fs::read_to_string(output).unwrap(),
        format!(
            "{file}:2:13: advice: Browsers do not trust certificates from the Let's Encrypt \
             test issuer. Remove directory from [acme] before going live.\n\
             {file}:4:8: advice: Pitu cannot get a public certificate for example.com. Use a public name you control.\n\
             {file}: configuration is valid\n\
             Site example.com has no HTTPS: {folder}/example.com.crt: there is no valid PEM certificate in it\n\
             Site example.com: the public folder \"{folder}/missing\" is not used: it does not exist. \
             The application gets these requests.\n"
        )
    );
}

#[test]
fn server_check_reports_access_as_the_checking_user() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let user = rustix::process::geteuid();
    if user.is_root() {
        return;
    }
    let folder = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-denied");
    fs::create_dir_all(folder).unwrap();
    let input = format!("[[sites]]\nhost='example.com'\nport=1\npublic='{folder}'");
    fs::set_permissions(folder, Permissions::from_mode(0o000)).unwrap();
    let output = run_with(
        &[
            "--check",
            "/dev/stdin",
            "--server",
            "--certificates",
            folder,
        ],
        &input,
    );
    fs::set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    for line in [2, 4] {
        let message = said
            .lines()
            .find(|s| s.starts_with(&format!("/dev/stdin:{line}:")))
            .unwrap();
        assert!(
            message.contains("advice:") && message.contains(&format!("UID {}", user.as_raw())),
            "{message}"
        );
        assert!(
            message.contains("service user before changing owners"),
            "{message}"
        );
        assert!(
            !message.contains("the user of Pitu has no right"),
            "{message}"
        );
    }
}

#[test]
fn server_check_names_the_user_who_could_not_read_the_file() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let user = rustix::process::geteuid();
    if user.is_root() {
        return;
    }
    let file = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-private.toml");
    fs::write(file, "").unwrap();
    fs::set_permissions(file, Permissions::from_mode(0o000)).unwrap();
    let output = run(&["--check", file, "--server"]);
    fs::set_permissions(file, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(
        message.contains(&format!("UID {}", user.as_raw())),
        "{message}"
    );
    assert!(
        message.contains("service user before changing owners"),
        "{message}"
    );
}

#[path = "cli/server_json.rs"]
mod server_json;

#[path = "cli/visitor_limits.rs"]
mod visitor_limits;

#[test]
fn blocked_path_advice_names_the_unused_setting() {
    let file = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-blocked-path.toml");
    std::fs::write(
        file,
        "[[sites]]\nhost='example.com'\nport=8001\n\
         [[sites.paths]]\nprefix='/'\nblock=true\n\
         [[sites.paths]]\nexact='/reports'\nlimits={body_mib=2}",
    )
    .unwrap();
    let output = run(&["--check", file]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    let advice: Vec<_> = said
        .lines()
        .filter(|line| line.contains(": advice:"))
        .collect();
    assert_eq!(
        advice,
        [format!(
            "{file}:9:1: advice: A block or the list of sensitive paths covers this path, so Pitu answers 404 and never uses limits. \
             Remove this path rule or choose another path."
        )]
    );
}
