//! The `pitu --serve` command and its signals.

mod idle;
mod unknown_keys;

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::{Arc, Barrier, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use crate::frames::{Http2, fields};
use crate::secure::{Certificates, Client, connect};
use crate::support::{
    App, PATIENCE, Stop, Wire, eventually, file, free_port, get, header, is_own, is_own_visitor,
    status, write_config,
};

pub const BINARY: &str = env!("CARGO_BIN_EXE_pitu");

pub struct Pitu {
    process: Child,
    messages: BufReader<ChildStderr>,
    config: PathBuf,
    pub address: SocketAddr,
    /// What it said besides the results that the tests wait for.
    pub notes: Vec<String>,
}

impl Pitu {
    fn start(name: &str, port: u16) -> Self {
        let config = file(name);
        write(&config, &revision(port));
        let mut command = Command::new(BINARY);
        command
            .arg("--serve")
            .arg(&config)
            .args(["--listen", "127.0.0.1:0"]);
        Self::launch(&mut command, config)
    }

    /// The shell lowers the hard limit too, so Pitu cannot raise it again.
    pub fn with_few_files(config: &Path) -> Command {
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "ulimit -n 256 && exec \"$@\"",
                "sh",
                BINARY,
                "--serve",
            ])
            .arg(config)
            .args(["--listen", "127.0.0.1:0"]);
        command
    }

    /// Start the command and wait until it listens.
    pub fn launch(command: &mut Command, config: PathBuf) -> Self {
        let mut process = command.stderr(Stdio::piped()).spawn().unwrap();
        let messages = BufReader::new(process.stderr.take().unwrap());
        let mut pitu = Self {
            process,
            messages,
            config,
            address: ([127, 0, 0, 1], 0).into(),
            notes: Vec::new(),
        };
        loop {
            let message = pitu.timed_message();
            assert_ne!(message, "", "it stopped after {:?}", pitu.notes);
            if message.contains("not for production") {
                break;
            }
            pitu.notes.push(message);
        }
        pitu.address = pitu.listening("http");
        pitu
    }

    pub fn message(&mut self) -> String {
        let mut line = String::new();
        self.messages.read_line(&mut line).unwrap();
        line.trim_end().to_owned()
    }

    fn timed_message(&mut self) -> String {
        let line = self.message();
        let (time, message) = line.split_once(' ').expect(&line);
        assert_eq!(time.len(), 20, "{line}");
        assert!(time.ends_with('Z') && time.contains('T'), "{line}");
        message.into()
    }

    fn listening(&mut self, scheme: &str) -> SocketAddr {
        let line = self.timed_message();
        let (listening, sites) = line.split_once(", ").unwrap();
        let (count, unit) = sites.split_once(' ').unwrap();
        let count = count.parse::<usize>().unwrap();
        assert!(count > 0);
        assert_eq!(unit, if count == 1 { "site" } else { "sites" });
        let prefix = format!("Listening on {scheme}://");
        listening.strip_prefix(&prefix).unwrap().parse().unwrap()
    }

    pub fn signal(&self, name: &str) {
        let id = self.process.id().to_string();
        let sent = Command::new("kill").args([name, &id]).status().unwrap();
        assert!(sent.success());
    }

    /// Replace the file in one step, as the agent does, and wait for the result.
    /// Where few files may be open, Pitu says so first, and that goes to `notes`.
    fn reload(&mut self, content: &str) -> String {
        write(&self.config, content);
        self.signal("-HUP");
        loop {
            let message = self.timed_message();
            if !message.starts_with("max_connections lowered") {
                return message;
            }
            self.notes.push(message);
        }
    }

    pub fn wait(mut self) -> ExitStatus {
        self.process.wait().unwrap()
    }
}

impl Drop for Pitu {
    fn drop(&mut self) {
        // Already gone unless the test failed.
        let _ = self.process.kill();
    }
}

/// Serve HTTPS only, with the certificates of a test. Returns its address too.
fn secured(name: &str, port: u16, certificates: &Certificates) -> (Pitu, SocketAddr) {
    let config = file(&format!("{name}.toml"));
    write(&config, &revision(port));
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&config);
    command.arg("--certificates").arg(certificates.path());
    command.args(["--listen-https", "127.0.0.1:0", "--listen", "127.0.0.1:0"]);
    let mut pitu = Pitu::launch(&mut command, config);
    let address = pitu.listening("https");
    (pitu, address)
}

fn revision(port: u16) -> String {
    format!("[[sites]]\nhost = 'example.com'\nport = {port}\n")
}

fn write(path: &PathBuf, content: &str) {
    let next = path.with_extension("next");
    write_config(&next, content);
    fs::rename(&next, path).unwrap();
}

#[test]
fn a_reload_under_load_loses_no_request_and_no_connection() {
    const RELOADS: usize = 100;
    let (old, new) = (App::echo("old"), App::echo("new"));
    let mut pitu = Pitu::start("load.toml", old.port);
    let address = pitu.address;
    let done = AtomicBool::new(false);
    let answered = AtomicUsize::new(0);
    thread::scope(|scope| {
        let _stop = Stop(&done);
        for _ in 0..8 {
            scope.spawn(|| {
                // One connection for the whole test. Any loss fails it.
                let mut client = Wire::open(address);
                let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 1\r\n\r\n.";
                while !done.load(Ordering::Relaxed) {
                    let (status, body) = client.ask(post);
                    assert_eq!(status, 200);
                    assert!(body == "old." || body == "new.", "{body}");
                    answered.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        let mut probe = Wire::open(address);
        for round in 0..RELOADS {
            let (port, expected) = if round % 2 == 0 {
                (new.port, "new")
            } else {
                (old.port, "old")
            };
            let before = answered.load(Ordering::Relaxed);
            assert_reloaded(&pitu.reload(&revision(port)));
            // Every request after the reload uses the new revision.
            assert_eq!(probe.ask(get("/")), (200, expected.into()));
            let start = Instant::now();
            while answered.load(Ordering::Relaxed) < before + 20 {
                assert!(start.elapsed() < PATIENCE, "the clients stopped");
                thread::yield_now();
            }
        }
    });
    pitu.signal("-TERM");
    assert!(pitu.wait().success());
}

#[test]
fn an_open_response_survives_a_reload() {
    let (release, released) = channel::<()>();
    let released = Mutex::new(released);
    let old = App::start(move |wire, _| {
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nold");
        released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
        wire.send("end");
        true
    });
    let new = App::echo("new");
    let mut pitu = Pitu::start("open.toml", old.port);
    let mut client = Wire::open(pitu.address);
    client.send(get("/"));
    let head = client.head().unwrap();
    assert_eq!(client.exactly(3).unwrap(), b"old");
    pitu.reload(&revision(new.port));
    release.send(()).unwrap();
    assert_eq!(client.exactly(3).unwrap(), b"end", "{head}");
    // The next request on the same connection uses the new revision.
    assert_eq!(client.ask(get("/")), (200, "new".into()));
}

#[track_caller]
fn assert_reloaded(message: &str) {
    assert!(message.ends_with(": reloaded, 1 site"), "{message}");
}

#[test]
fn a_mistake_in_the_file_changes_nothing() {
    let app = App::echo("");
    let mut pitu = Pitu::start("mistake.toml", app.port);
    let mut client = Wire::open(pitu.address);
    let error = pitu.reload("[[sites]]\nhost = 'example.com'\nport = 0\n");
    assert!(error.contains("mistake.toml:3:8: Site 1"), "{error}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
    assert_eq!(client.ask(get("/")).0, 200);
    assert_reloaded(&pitu.reload(&revision(app.port)));
    let two = revision(app.port) + &revision(app.port).replace("example.com", "shop.example.com");
    let message = pitu.reload(&two);
    assert!(message.ends_with(": reloaded, 2 sites"), "{message}");
}

#[test]
fn a_reload_names_a_folder_that_pitu_cannot_use_and_goes_on() {
    let app = App::echo("app");
    let folder = file("reloaded-site");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("public")).unwrap();
    fs::write(folder.join("public/a.txt"), "file").unwrap();
    let with = |name: &str| {
        let public = folder.join(name);
        format!("{}public = '{}'\n", revision(app.port), public.display())
    };
    let few = file("few-folders.toml");
    write(&few, &revision(app.port));
    // A system that allows few open files has one more message for each reload.
    for mut pitu in [
        Pitu::start("folders.toml", app.port),
        Pitu::launch(&mut Pitu::with_few_files(&few), few),
    ] {
        let mut client = Wire::open(pitu.address);
        assert_eq!(client.ask(get("/a.txt")), (200, "app".into()));
        assert_reloaded(&pitu.reload(&with("public")));
        assert_eq!(client.ask(get("/a.txt")), (200, "file".into()));

        let line = format!(
            "Site example.com: the public folder \"{}\" is not used: it does not exist. The site \
             keeps the last release on port {}.",
            folder.join("none").display(),
            app.port
        );
        assert_eq!(pitu.reload(&with("none")), line);
        assert_reloaded(&pitu.timed_message());
        assert_eq!(client.ask(get("/a.txt")), (200, "file".into()));
        // Without the setting, nothing is kept.
        assert_reloaded(&pitu.reload(&revision(app.port)));
        assert_eq!(client.ask(get("/a.txt")), (200, "app".into()));
    }
}

#[test]
fn a_pipe_as_the_file_does_not_hold_pitu_up() {
    let app = App::echo("");
    let mut pitu = Pitu::start("pipe.toml", app.port);
    let pipe = file("pipe");
    let _ = fs::remove_file(&pipe);
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    fs::rename(&pipe, &pitu.config).unwrap();
    pitu.signal("-HUP");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(Wire::open(pitu.address).ask(get("/")).0, 200);
    pitu.signal("-TERM");
    let start = Instant::now();
    while pitu.process.try_wait().unwrap().is_none() {
        let time = start.elapsed();
        assert!(time < Duration::from_secs(5), "it still runs after SIGTERM");
        thread::sleep(Duration::from_millis(20));
    }
    let message = pitu.timed_message();
    assert!(message.ends_with("pipe.toml: this is not a file"), "{message}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
}

#[test]
fn a_redirect_follows_the_order_of_the_addresses_after_a_reload() {
    let app = App::echo("");
    let [plain, first, second] = [(); 3].map(|()| free_port());
    let revision = |ports: [u16; 2]| {
        let [one, two] = ports.map(|port| format!("'127.0.0.1:{port}'"));
        let server = format!("[server]\nhttp = ['127.0.0.1:{plain}']\nhttps = [{one}, {two}]\n");
        server + &revision(app.port)
    };
    let certificates = Certificates::new("order");
    certificates.issue("example.com", &["example.com"]);
    let config = file("order.toml");
    write(&config, &revision([first, second]));
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&config);
    command.arg("--certificates").arg(certificates.path());
    let mut pitu = Pitu::launch(&mut command, config);
    for _ in 0..2 {
        pitu.listening("https");
    }
    let address = pitu.address;
    let location = || {
        let mut client = Wire::open(address);
        client.send(get("/"));
        let head = client.head().unwrap();
        header(&head, "location").map(str::to_owned)
    };
    let expected = |port| Some(format!("https://example.com:{port}/"));
    assert_eq!(location(), expected(first));
    assert_reloaded(&pitu.reload(&revision([second, first])));
    assert_eq!(location(), expected(second));
}

#[test]
fn termination_lets_an_open_request_finish() {
    for signal in ["-TERM", "-INT"] {
        let (release, released) = channel::<()>();
        let released = Mutex::new(released);
        let app = App::start(move |wire, _| {
            released.lock().unwrap().recv_timeout(PATIENCE).unwrap();
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
            true
        });
        let mut pitu = Pitu::start(&format!("stop{signal}.toml"), app.port);
        let mut client = Wire::open(pitu.address);
        client.send(get("/"));
        app.wait_for_request();
        pitu.signal(signal);
        assert_eq!(pitu.message(), "Stopping");
        release.send(()).unwrap();
        assert_eq!(client.response(), Some((200, "done".into())));
        assert!(pitu.wait().success());
    }
}

#[test]
fn serving_needs_a_valid_file_and_a_free_address() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = listener.local_addr().unwrap().to_string();
    let example = "../../examples/pitu.toml";
    let in_file = file("taken.toml");
    let revision = format!("[server]\nhttp = ['{taken}']\n{}", revision(8001));
    write_config(&in_file, &revision);
    let in_file = in_file.to_str().unwrap();
    for (arguments, code, message) in [
        (vec!["--serve"], 2, "--serve pitu.toml"),
        (vec!["--serve", example, "--listen"], 2, "--listen 127.0.0.1:8080"),
        (
            vec!["--serve", example, "--listen", "80"],
            2,
            "--listen 127.0.0.1:8080",
        ),
        (
            vec!["--serve", "none.toml", "--listen", &taken],
            1,
            "none.toml",
        ),
        (vec!["--serve", in_file, "--listen", &taken], 1, &taken),
        (vec!["--serve", in_file], 1, &taken),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .args(&arguments)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{arguments:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(message), "{error}");
    }
}

/// Run the command with arguments that it must refuse, and return what it says.
fn refused(arguments: &[&str]) -> String {
    let mut command = Command::new(BINARY);
    let mut process = command
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while process.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(20));
    }
    // Without this, a command that serves would never end.
    let _ = process.kill();
    let output = process.wait_with_output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{arguments:?}: {error}");
    error
}

#[test]
fn no_way_to_start_lets_a_site_point_at_pitu() {
    let port = free_port();
    let config = file("own-port.toml");
    let path = config.to_str().unwrap();
    let expected = format!("\"example.com\" cannot use port {port}, because Pitu itself listens on ");
    let own = |key: &str| format!("[server]\n{key} = ['0.0.0.0:{port}']\n{}", revision(port));
    for key in ["http", "https"] {
        write(&config, &own(key));
        for command in ["--check", "--serve"] {
            let error = refused(&[command, path]);
            assert!(error.contains(&expected), "{error}");
            // The other programs of this test write more lines before the site.
            assert!(error.contains("own-port.toml:"), "{error}");
            assert!(error.contains(":8: Site 1"), "{error}");
        }
    }
    // The addresses of the options count in place of those in the file.
    write(&config, &revision(port));
    let address = format!("[::]:{port}");
    for option in ["--listen", "--listen-https"] {
        let error = refused(&["--serve", path, option, &address]);
        assert!(error.contains(&(expected.clone() + &address)), "{error}");
        assert!(error.contains("own-port.toml:"), "{error}");
        assert!(error.contains(":8: Site 1"), "{error}");
    }
}

#[test]
fn a_start_looks_at_the_port_that_the_system_chose() {
    use std::fmt::Write;
    // One of them has the port, because these are all that a system usually chooses.
    let mut sites = String::new();
    for port in 32_768..=u16::MAX {
        writeln!(sites, "[[sites]]\nhost = '{port}.example.com'\nport = {port}").unwrap();
    }
    let config = file("every-port.toml");
    write(&config, &sites);
    let error = refused(&["--serve", config.to_str().unwrap(), "--listen", "127.0.0.1:0"]);
    assert!(error.contains("because Pitu itself listens on 127.0.0.1:"), "{error}");
}

#[test]
fn a_reload_cannot_let_a_site_point_at_pitu() {
    let app = App::echo("");
    let port = free_port();
    let config = file("reload-own-port.toml");
    write(&config, &revision(app.port));
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&config);
    command.args(["--listen", &format!("127.0.0.1:{port}")]);
    let mut pitu = Pitu::launch(&mut command, config);
    let error = pitu.reload(&revision(port));
    assert!(error.contains("cannot use port"), "{error}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
    let mut client = Wire::open(pitu.address);
    assert_eq!(client.ask(get("/")).0, 200);
    assert_reloaded(&pitu.reload(&revision(app.port)));
}

#[test]
fn a_reload_knows_the_port_that_the_system_chose() {
    let app = App::echo("");
    let mut pitu = Pitu::start("chosen-port.toml", app.port);
    let error = pitu.reload(&revision(pitu.address.port()));
    assert!(error.contains("cannot use port"), "{error}");
    assert!(error.contains(&pitu.address.to_string()), "{error}");
    assert!(error.contains(":8: Site 1"), "{error}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
    assert_eq!(Wire::open(pitu.address).ask(get("/")).0, 200);
}

#[test]
fn addresses_that_the_options_replace_refuse_no_site() {
    let app = App::echo("");
    let port = app.port;
    for (name, server, port) in [
        ("replaced.toml", format!("[server]\nhttp = ['127.0.0.1:{port}']\n"), port),
        ("replaced-overlap.toml", "[server]\nhttp = ['[::]:80', '0.0.0.0:80']\n".into(), port),
        // Without a table, the file has the addresses [::]:80 and [::]:443.
        ("replaced-default.toml", String::new(), 80),
    ] {
        let config = file(name);
        let revision = server + &revision(port);
        write(&config, &revision);
        refused(&["--check", config.to_str().unwrap()]);
        let mut command = Command::new(BINARY);
        command.arg("--serve").arg(&config);
        command.args(["--listen", "127.0.0.1:0"]);
        let mut pitu = Pitu::launch(&mut command, config);
        if port == app.port {
            assert_eq!(Wire::open(pitu.address).ask(get("/")).0, 200);
        }
        assert_reloaded(&pitu.reload(&revision));
    }
}

#[test]
fn the_addresses_of_the_options_cannot_overlap() {
    let config = file("overlap.toml");
    write(&config, &revision(8001));
    let path = config.to_str().unwrap();
    let port = free_port();
    for (http, https, expected) in [
        ("127.0.0.1", "127.0.0.1", "is also in http"),
        ("127.0.0.1", "[::]", "also receives the connections for"),
        ("0.0.0.0", "127.0.0.1", "also receives the connections for"),
    ] {
        let [http, https] = [http, https].map(|ip| format!("{ip}:{port}"));
        let arguments = ["--serve", path, "--listen", &http, "--listen-https", &https];
        let error = refused(&arguments);
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&http) && error.contains(&https), "{error}");
    }
}

#[test]
fn the_file_can_name_several_addresses() {
    let app = App::echo("");
    let ports = [free_port(), free_port()];
    let [first, second] = ports;
    let third = free_port();
    let config = file("addresses.toml");
    let server = format!(
        "[server]\nhttp = ['127.0.0.1:{first}', '[::]:{second}']\nhttps = ['[::]:{third}']\n"
    );
    // This site has no certificate, so it stays on HTTP.
    let plain = format!(
        "[[sites]]\nhost = 'plain.example.com'\nport = {}\n",
        app.port
    );
    let sites = revision(app.port) + &plain;
    write_config(&config, &(server.clone() + &sites));
    let certificates = Certificates::new("addresses");
    let client = certificates.issue("example.com", &["example.com"]);
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&config);
    command.arg("--certificates").arg(certificates.path());
    let mut pitu = Pitu::launch(&mut command, config);
    for address in [
        format!("http://[::]:{second}"),
        format!("https://[::]:{third}"),
    ] {
        assert_eq!(pitu.timed_message(), format!("Listening on {address}, 2 sites"));
    }
    let secured = ([127, 0, 0, 1], third).into();
    let mut wire = connect(&client.config(), secured, "example.com").unwrap();
    assert_eq!(wire.ask(get("/")).0, 200);
    assert_eq!(pitu.address.port(), first);
    let plain = "GET / HTTP/1.1\r\nHost: plain.example.com\r\n\r\n";
    // The second address accepts IPv4 too, and the application gets IPv4.
    for port in ports {
        let mut client = Wire::open(([127, 0, 0, 1], port).into());
        client.send(get("/a?b"));
        let head = client.head().unwrap();
        assert_eq!(status(&head), 308);
        let secured = format!("https://example.com:{third}/a?b");
        assert_eq!(header(&head, "location"), Some(secured.as_str()));
        client.body(&head).unwrap();
        assert_eq!(client.ask(plain).0, 200);
        let head = app.heads().pop().unwrap();
        assert_eq!(header(&head, "x-forwarded-for"), Some("127.0.0.1"));
        let port = port.to_string();
        assert_eq!(header(&head, "x-forwarded-port"), Some(port.as_str()));
    }

    // Only a restart changes them. The rest of that file is not used either.
    let moved = format!("[server]\nhttp = ['127.0.0.1:{first}']\nhttps = ['[::]:{third}']\n");
    let error = pitu.reload(&(moved + &revision(1)));
    assert!(error.contains("Restart Pitu"), "{error}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
    let mut client = Wire::open(pitu.address);
    assert_eq!(client.ask(plain).0, 200);
}

#[test]
fn a_reload_applies_the_limits_to_the_next_request() {
    let app = App::echo("");
    let mut pitu = Pitu::start("limits.toml", app.port);
    let mut client = Wire::open(pitu.address);
    let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 1048577\r\n\r\n";
    let body = "a".repeat(1_048_577);
    assert_eq!(client.ask(post.to_owned() + &body).0, 200);
    let lower = revision(app.port) + "limits = { body_mib = 1 }\n";
    assert_reloaded(&pitu.reload(&lower));
    assert_eq!(client.ask(post).0, 413);

    let error = pitu.reload(&(revision(app.port) + "limits = { body_mib = 0 }\n"));
    let expected = "limits.toml:4:23: Site 1: body_mib must be from 1 to 10240.";
    assert!(error.ends_with(expected), "{error}");
}

/// The files that Pitu may open in the tests of room for another connection.
const FILES: usize = 256;

/// `count` clients of a Pitu that may open only so many `files`, of which `taken` are in use
/// from the start. There are two sites. Each one answers when so many as in `together` have
/// asked, so that each request needs a connection of its own.
///
/// Whoever runs the tests can have left files open for them, and Pitu has those too. They
/// keep their numbers, or else fewer than `taken` would be in use.
fn with_few_files(
    files: usize,
    count: usize,
    taken: usize,
    together: [usize; 2],
) -> (Pitu, Vec<Wire>) {
    let [first, second] = together.map(|count| {
        let all = Barrier::new(count);
        App::start(move |wire, _| {
            all.wait();
            wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            true
        })
    });
    let config = file("room.toml");
    let sites = [("first", first.port), ("second", second.port)];
    let sites = sites.map(|(host, port)| format!("[[sites]]\nhost = '{host}'\nport = {port}\n"));
    write_config(&config, &sites.concat());
    let open = "ulimit -n $1; n=$1; i=0; while [ $i -lt $2 ]; do n=$((n - 1)); \
        if ! { true <&$n; } 2>/dev/null; then eval \"exec $n</dev/null\"; i=$((i + 1)); fi; \
        done; shift 2; exec \"$@\"";
    let mut command = Command::new("bash");
    command.args(["-c", open, "bash", &files.to_string(), &taken.to_string()]);
    command.args([BINARY, "--serve"]).arg(&config);
    command.args(["--listen", "127.0.0.1:0"]);
    let pitu = Pitu::launch(&mut command, config);
    let clients = (0..count).map(|_| Wire::open(pitu.address)).collect();
    (pitu, clients)
}

/// How many files with a number below `limit` this process has open, by what the system says.
/// Those above it, from before there was a limit, take nobody's place.
fn open_files(process: &Child, limit: usize) -> usize {
    let id = process.id().to_string();
    let is_below = |number: &str| number.parse::<usize>().unwrap() < limit;
    if let Ok(files) = fs::read_dir(format!("/proc/{id}/fd")) {
        let names = files.map(|file| file.unwrap().file_name());
        return names.filter(|name| is_below(name.to_str().unwrap())).count();
    }
    let mut command = Command::new("lsof");
    let list = command.args(["-a", "-p", &id, "-d", "0-9999", "-F", "f"]);
    let list = String::from_utf8(list.output().unwrap().stdout).unwrap();
    let numbers = list.lines().filter_map(|line| line.strip_prefix('f'));
    numbers.filter(|number| is_below(number)).count()
}

/// How many files Pitu needs for itself if it may open so many.
fn own_files(files: usize) -> usize {
    let (pitu, mut clients) = with_few_files(files, 1, 0, [1; 2]);
    // Pitu says where it listens before its cores run. An answer comes from a core, and the
    // first one starts after all of them.
    assert_eq!(without_an_answer("second", clients.iter_mut()), 0);
    // The client has one, and the unused connection to the application.
    let own = open_files(&pitu.process, files) - 2;
    assert!((5..100).contains(&own), "{own}");
    own
}

/// All these clients ask for a site at once. Returns how many got no answer from it.
fn without_an_answer<'a>(host: &str, clients: impl Iterator<Item = &'a mut Wire>) -> usize {
    let mut clients: Vec<_> = clients.collect();
    for client in &mut clients {
        client.send(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    }
    let answers = clients.iter_mut().map(|client| client.response().unwrap().0);
    answers.filter(|status| *status != 200).count()
}

fn ask_one_site_after_the_other(files: usize, count: usize, taken: usize) {
    let (_pitu, mut clients) = with_few_files(files, count, taken, [count; 2]);
    for host in ["first", "second", "first", "second"] {
        assert_eq!(without_an_answer(host, clients.iter_mut()), 0, "of {count} to the {host}");
    }
}

#[test]
fn unused_connections_make_room_for_another_application() {
    ask_one_site_after_the_other(FILES, 96, 0);
}

#[test]
fn unused_connections_make_room_when_other_files_are_open() {
    ask_one_site_after_the_other(FILES, 60, 90);
}

/// Nobody else could do it.
#[test]
fn a_single_core_makes_room_for_itself() {
    const CLIENTS: usize = 20;
    let files = 127;
    assert_eq!(pitu::cores::count(files as u64), 1);
    // Each client has a connection to an application, and one more can be open.
    let taken = files - own_files(files) - 2 * CLIENTS - 1;
    ask_one_site_after_the_other(files, CLIENTS, taken);
}

#[test]
fn unused_connections_of_other_cores_make_room_too() {
    const CLIENTS: usize = 60;
    let cores = pitu::cores::count(FILES as u64);
    if cores == 1 {
        return;
    }
    // Each new connection goes to the core that has the fewest.
    let unused = CLIENTS - CLIENTS / cores;
    // A few are left.
    let taken = FILES - own_files(FILES) - 5 - CLIENTS - unused;
    let together = [unused, CLIENTS - unused];
    let (_pitu, mut clients) = with_few_files(FILES, CLIENTS, taken, together);
    let on = |core: bool| move |(index, _): &(usize, &mut Wire)| (index % cores == 0) == core;
    let others = clients.iter_mut().enumerate().filter(on(false));
    assert_eq!(without_an_answer("first", others.map(|(_, client)| client)), 0);
    let first = clients.iter_mut().enumerate().filter(on(true));
    assert_eq!(without_an_answer("second", first.map(|(_, client)| client)), 0);
}

/// Visitors come until the system refuses one, so nobody has to know how many files Pitu needs
/// for itself. After that, there is none for the application of the first visitor either.
#[test]
fn the_log_says_when_the_system_has_no_file_left() {
    const VISITORS: usize = 70;
    // Pitu needs a few of the others.
    let (mut pitu, mut clients) = with_few_files(FILES, 1, FILES - VISITORS, [1; 2]);
    let others: Vec<_> = (0..VISITORS).map(|_| Wire::open(pitu.address)).collect();
    let line = pitu.message();
    let expected =
        "Z Pitu cannot accept new connections now, because it has no file descriptor left";
    assert!(line.ends_with(expected), "{line}");
    assert_eq!(without_an_answer("second", clients.iter_mut()), 1);
    let line = pitu.message();
    let expected = "Z Site second: the system has no file left to connect to the application on";
    assert!(line.contains(expected) && line.ends_with(" (502)"), "{line}");
    drop((clients, others));
    // macOS closes the connection of a visitor without a file, and Linux lets it wait.
    eventually("there is a file again", || {
        let mut client = Wire::open(pitu.address);
        let asked = client.try_send("GET / HTTP/1.1\r\nHost: none\r\n\r\n");
        asked.is_ok() && client.response().is_some_and(|(status, _)| status == 421)
    });
}

const SITES: usize = 400;

/// A log that nobody reads, with three lines for each site. That is more than a pipe holds.
/// Nothing listens on the port of the result.
fn unread(name: &str, app: &App) -> (Pitu, u16) {
    let port = free_port();
    let sites = (0..SITES).map(|number| {
        format!(
            "[[sites]]\nhost = 's{number}'\nport = {port}\nlimits = {{ restart_wait_seconds = 0 }}\n"
        )
    });
    let config = file(name);
    write(&config, &(revision(app.port) + &sites.collect::<String>()));
    let mut command = Command::new(BINARY);
    command.arg("--serve").arg(&config);
    command.args(["--listen", "127.0.0.1:0"]);
    let pitu = Pitu::launch(&mut command, config);
    let mut client = Wire::open(pitu.address);
    for _ in 0..4 {
        for number in 0..SITES {
            let request = format!("GET / HTTP/1.1\r\nHost: s{number}\r\n\r\n");
            assert_eq!(client.ask(request).0, 502);
        }
    }
    assert_eq!(Wire::open(pitu.address).ask(get("/")).0, 200);
    (pitu, port)
}

#[test]
fn a_log_that_nobody_reads_holds_up_no_visitor() {
    let app = App::echo("");
    let (mut pitu, port) = unread("unread.toml", &app);
    // Nothing is lost for somebody who reads it later.
    let lines: Vec<_> = (0..3 * SITES).map(|_| pitu.message()).collect();
    assert!(lines.iter().map(String::len).sum::<usize>() > 64 * 1024);
    for number in [0, SITES - 1] {
        let site = format!("Site s{number}: the application does not listen on port {port} (502)");
        let count = lines.iter().filter(|line| line.ends_with(&site)).count();
        assert_eq!(count, 3, "{site}");
    }
}

/// A service manager waits long for that, and kills Pitu in the end.
#[test]
fn a_log_that_nobody_reads_holds_up_no_stop() {
    let app = App::echo("");
    let (mut pitu, _) = unread("unread-stop.toml", &app);
    // The message about a reload waits too.
    let added = revision(app.port) + &revision(app.port).replace("example.com", "added.test");
    write(&pitu.config, &added);
    pitu.signal("-HUP");
    let request = get("/").replace("example.com", "added.test");
    eventually("the reload is over", || {
        Wire::open(pitu.address).ask(&request).0 == 200
    });
    pitu.signal("-TERM");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = pitu.process.try_wait().unwrap() {
            break status;
        }
        assert!(start.elapsed() < PATIENCE, "it does not stop");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(status.success());
}

#[test]
fn connections_that_do_not_fit_the_open_files_are_refused() {
    let app = App::echo("");
    let config = file("files.toml");
    let stated = |count: u32| {
        let server = format!("[server]\nmax_connections = {count}\n");
        server + &revision(app.port)
    };
    write_config(&config, &stated(97));
    let output = Pitu::with_few_files(&config).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    for part in ["files.toml", "97", "258", "256", "at most 96"] {
        assert!(error.contains(part), "{part} in {error}");
    }

    // A default is lowered instead, and a reload repeats the check.
    write_config(&config, &revision(app.port));
    let mut pitu = Pitu::launch(&mut Pitu::with_few_files(&config), config.clone());
    assert!(
        pitu.notes[0].starts_with("max_connections lowered to 96"),
        "{:?}",
        pitu.notes
    );
    let error = pitu.reload(&stated(97));
    assert!(error.contains("at most 96"), "{error}");
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
    assert_reloaded(&pitu.reload(&stated(96)));
    assert_reloaded(&pitu.reload(&revision(app.port)));
    assert_eq!(pitu.notes.len(), 2);
    assert!(pitu.notes[1].contains("lowered to 96"));

    // Every connection really gets its files.
    let mut clients: Vec<_> = (0..96).map(|_| Wire::open(pitu.address)).collect();
    for client in &mut clients {
        assert_eq!(client.ask(get("/")).0, 200);
    }
    let head = Wire::open(pitu.address).head().unwrap();
    assert_eq!(status(&head), 503);
}

#[test]
fn an_expired_file_warns_without_stopping_a_start_or_reload() {
    let certificates = Certificates::new("expired-file");
    let dates = ["20200101000000Z", "20210101000000Z"];
    let (certificate, key) = crate::issue::issue_between(&["example.com"], dates);
    certificates.write("example.com", &certificate, &key);
    let (mut pitu, _) = secured("expired-file", 8001, &certificates);
    let path = certificates.path().join("example.com.crt");
    let expected = format!(
        "Browsers refuse the certificate of site example.com: {}: the certificate has expired \
         (valid until 2021-01-01T00:00:00Z). Replace it and reload Pitu",
        path.display()
    );
    assert!(pitu.notes.contains(&expected), "{:?}", pitu.notes);
    assert_eq!(pitu.reload(&revision(8001)), expected);
    assert_reloaded(&pitu.timed_message());
}

#[test]
fn a_signal_replaces_the_certificate_without_closing_connections() {
    let app = App::echo("");
    let certificates = Certificates::new("command");
    let old = certificates.issue("example.com", &["example.com"]);
    let (mut pitu, address) = secured("command", app.port, &certificates);
    let connect = |client: &Client| connect(&client.config(), address, "example.com");
    let mut http1 = connect(&old).unwrap();
    let mut http2 = Http2::connect(&old, address, &[]);
    let mut requests = 0;
    let mut check = || {
        assert_eq!(http1.ask(get("/")).0, 200);
        assert_eq!(http2.status(&fields("GET", "/")), Some(200));
        requests += 2;
        assert_eq!(app.requests().len(), requests);
    };
    check();
    let new = certificates.issue("example.com", &["example.com"]);
    assert_reloaded(&pitu.reload(&revision(app.port)));
    check();
    assert!(connect(&new).is_ok());
    assert!(connect(&old).is_err());

    // A key that others can read is refused, and the last one stays.
    let key = certificates.path().join("example.com.key");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
    let message = pitu.reload(&revision(app.port));
    assert!(message.contains("keeps its last certificate"), "{message}");
    assert!(message.contains("mode 0640"), "{message}");
    assert_reloaded(&pitu.timed_message());
    check();
    assert!(connect(&new).is_ok());
}

/// Memory of a process in KiB, as the system counts it.
fn memory(pitu: &Pitu) -> usize {
    let id = pitu.process.id().to_string();
    let listed = Command::new("ps").args(["-o", "rss=", "-p", &id]).output();
    let listed = String::from_utf8(listed.unwrap().stdout).unwrap();
    listed.trim().parse().unwrap()
}

// The allocator can reuse pages without returning them to the system. Look for
// steady memory across a full rest interval, without requiring a fall in RSS.
fn quiet_memory(pitu: &Pitu) -> usize {
    let mut last = memory(pitu);
    let mut since = Instant::now();
    eventually("resident memory settles after the wave", || {
        let now = memory(pitu);
        if now != last {
            last = now;
            since = Instant::now();
        }
        since.elapsed() >= pitu::limits::REST
    });
    last
}

/// The clients come in waves. Memory that a quiet connection gave back serves the
/// next wave, whether or not the allocator returns it to the system.
#[test]
fn quiet_connections_give_their_buffers_back() {
    const WAVES: usize = 5;
    const CONNECTIONS: usize = 150;
    let app = App::echo("");
    let certificates = Certificates::new("rest");
    let client = certificates.issue("example.com", &["example.com"]);
    let (mut pitu, address) = secured("rest", app.port, &certificates);
    // All of them come from one address.
    let server = "[server]\nmax_connections_per_ip = 1000\n";
    let message = pitu.reload(&(server.to_owned() + &revision(app.port)));
    assert!(message.ends_with(": reloaded, 1 site"), "{message}");
    let mut wires = Vec::new();
    let mut wave = || {
        for _ in 0..CONNECTIONS {
            let mut wire = connect(&client.config(), address, "example.com").unwrap();
            assert_eq!(wire.ask(get("/")).0, 200);
            wires.push(wire);
        }
        quiet_memory(&pitu)
    };
    let before = wave();
    let mut after = before;
    for _ in 1..WAVES {
        after = wave();
    }
    let grown = after.saturating_sub(before);
    let each = grown / (CONNECTIONS * (WAVES - 1));
    println!("{each} KiB for each quiet connection");
    assert!(each < 20, "{each} KiB for each quiet connection");
    for wire in &mut wires {
        assert_eq!(wire.ask(get("/")).0, 200);
    }
}

/// Each response has another `Date`, as over many seconds of a busy site, and
/// fills a read buffer of its own. HTTP/2 remembers the last 60 or so values for
/// each connection. When those are parts of the buffers, this test fails by far.
#[test]
fn busy_http2_connections_do_not_keep_read_buffers() {
    const CONNECTIONS: usize = 80;
    const REQUESTS: usize = 80;
    let count = AtomicUsize::new(0);
    let app = App::start(move |wire, _| {
        let number = count.fetch_add(1, Ordering::Relaxed);
        let body = "a".repeat(7_000);
        wire.send(format!(
            "HTTP/1.1 200 OK\r\nDate: {number:029}\r\nContent-Length: 7000\r\n\r\n{body}"
        ));
        true
    });
    let certificates = Certificates::new("memory");
    let client = certificates.issue("example.com", &["example.com"]);
    let (pitu, address) = secured("memory", app.port, &certificates);
    // Room for every response, so that the test needs no window updates.
    let settings = [(4, 1 << 20)];
    let mut open: Vec<_> = (0..CONNECTIONS)
        .map(|_| Http2::connect(&client, address, &settings))
        .collect();
    let mut round = || {
        for http2 in &mut open {
            http2.allow(0, 7_000);
            let stream = http2.get(&fields("GET", "/"));
            let answer = http2.answer(stream);
            assert_eq!((answer.status, answer.body.len()), (Some(200), 7_000));
        }
    };
    // Everything that a connection needs once is there after the first round.
    round();
    let before = memory(&pitu);
    (1..REQUESTS).for_each(|_| round());
    let grown = memory(&pitu).saturating_sub(before);
    println!("{before} KiB, and {grown} KiB more after {REQUESTS} requests each");
    assert!(grown < 12 << 10, "{grown} KiB more than {before}");
}

/// A client asks for many large answers and takes nearly nothing. With both
/// engines of our own, they wait in the sockets of the application.
#[test]
fn answers_that_wait_stay_with_the_application() {
    const CONNECTIONS: usize = 2;
    const REQUESTS: usize = 100;
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    let app = App::start(move |wire, _| {
        // More than Pitu reads at once, and little enough for the buffers of the system.
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 10000000\r\n\r\n");
        wire.send(vec![b'a'; 80_000]);
        seen.fetch_add(1, Ordering::Relaxed);
        true
    });
    let certificates = Certificates::new("waiting");
    let client = certificates.issue("example.com", &["example.com"]);
    let (pitu, address) = secured("waiting", app.port, &certificates);
    // Pitu announces the listeners before it starts the cores.
    let mut open: Vec<_> = (0..CONNECTIONS)
        .map(|_| {
            let mut http2 = Http2::connect(&client, address, &[(4, 1 << 20)]);
            http2.settle();
            http2
        })
        .collect();
    let before = memory(&pitu);
    for (index, http2) in open.iter_mut().enumerate() {
        let streams: Vec<_> = (0..REQUESTS)
            .map(|_| http2.get(&fields("GET", "/")))
            .collect();
        // The system refuses more than 128 connections that nobody accepted yet.
        eventually("the application sent each answer's first part", || {
            count.load(Ordering::Relaxed) == (index + 1) * REQUESTS
        });
        // Wait for Pitu to forward every head without enlarging the shared window.
        for stream in streams {
            assert_eq!(http2.first_status(stream), Some(200));
        }
    }
    let each = memory(&pitu).saturating_sub(before) / (CONNECTIONS * REQUESTS);
    println!("{each} KiB for each answer that waits");
    // The other engines read 64 KiB of each.
    let most = if is_own() && is_own_visitor() { 50 } else { 130 };
    assert!(each < most, "{each} KiB for each answer that waits");
    drop(open);
}

/// When the line is full, a visitor gets no answer until there is room and it tries again.
/// macOS keeps the line at 128.
#[cfg(target_os = "linux")]
#[test]
fn many_visitors_can_wait_while_it_is_busy() {
    const VISITORS: usize = 300;
    let allowed = fs::read_to_string("/proc/sys/net/core/somaxconn").unwrap();
    if allowed.trim().parse::<usize>().unwrap() < VISITORS {
        eprintln!("skipped: this system lets only {} wait", allowed.trim());
        return;
    }
    pitu::open_files::raise().unwrap();
    let pitu = Pitu::start("line.toml", free_port());
    pitu.signal("-STOP");
    let visitors: Result<Vec<_>, _> = (0..VISITORS)
        .map(|_| std::net::TcpStream::connect_timeout(&pitu.address, Duration::from_millis(500)))
        .collect();
    pitu.signal("-CONT");
    visitors.unwrap();
}

#[test]
fn a_port_in_use_is_an_error_that_names_it() {
    for host in ["127.0.0.1", "[::1]"] {
        let taken = TcpListener::bind(format!("{host}:0")).unwrap();
        let address = taken.local_addr().unwrap().to_string();
        let config = file("taken.toml");
        write(&config, &revision(free_port()));
        let error = refused(&["--serve", config.to_str().unwrap(), "--listen", &address]);
        assert!(error.contains(&format!("{address}: ")), "{error}");
        assert!(error.contains("choose another port"), "{error}");
    }
}
