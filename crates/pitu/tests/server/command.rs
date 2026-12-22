//! The `pitu --serve` command and its signals.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Instant;

use crate::support::{App, PATIENCE, Wire, get};

struct Pitu {
    process: Child,
    messages: BufReader<ChildStderr>,
    config: PathBuf,
    address: SocketAddr,
}

impl Pitu {
    fn start(name: &str, port: u16) -> Self {
        let config = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        write(&config, &revision(port));
        let mut process = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .arg("--serve")
            .arg(&config)
            .args(["--listen", "127.0.0.1:0"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let messages = BufReader::new(process.stderr.take().unwrap());
        let mut pitu = Self {
            process,
            messages,
            config,
            address: ([127, 0, 0, 1], 0).into(),
        };
        assert!(pitu.message().contains("not for production"));
        let listening = pitu.message();
        let address = listening.strip_prefix("Listening on http://").unwrap();
        pitu.address = address.parse().unwrap();
        pitu
    }

    fn message(&mut self) -> String {
        let mut line = String::new();
        self.messages.read_line(&mut line).unwrap();
        line.trim_end().to_owned()
    }

    fn signal(&self, name: &str) {
        let id = self.process.id().to_string();
        let sent = Command::new("kill").args([name, &id]).status().unwrap();
        assert!(sent.success());
    }

    /// Replace the file in one step, as the agent does, and wait for the result.
    fn reload(&mut self, content: &str) -> String {
        write(&self.config, content);
        self.signal("-HUP");
        self.message()
    }

    fn wait(mut self) -> ExitStatus {
        self.process.wait().unwrap()
    }
}

impl Drop for Pitu {
    fn drop(&mut self) {
        // Already gone unless the test failed.
        let _ = self.process.kill();
    }
}

/// Sets a flag when a test ends or fails, so that its threads can stop.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn revision(port: u16) -> String {
    format!("[[sites]]\nhost = 'example.com'\nport = {port}\n")
}

fn write(path: &PathBuf, content: &str) {
    let next = path.with_extension("next");
    fs::write(&next, content).unwrap();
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
            assert!(pitu.reload(&revision(port)).ends_with(": reloaded"));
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

#[test]
fn a_mistake_in_the_file_changes_nothing() {
    let app = App::echo("");
    let mut pitu = Pitu::start("mistake.toml", app.port);
    let mut client = Wire::open(pitu.address);
    let error = pitu.reload("[[sites]]\nhost = 'example.com'\nport = 0\n");
    assert!(error.contains("mistake.toml:3:8: Site 1"), "{error}");
    assert_eq!(pitu.message(), "Keeping the previous configuration");
    assert_eq!(client.ask(get("/")).0, 200);
    assert!(pitu.reload(&revision(app.port)).ends_with(": reloaded"));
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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = listener.local_addr().unwrap().to_string();
    let example = "../../examples/pitu.toml";
    for (arguments, code, message) in [
        (vec!["--serve", example], 2, "Invalid arguments"),
        (
            vec!["--serve", example, "--listen", "80"],
            2,
            "Invalid arguments",
        ),
        (
            vec!["--serve", "none.toml", "--listen", &taken],
            1,
            "none.toml",
        ),
        (vec!["--serve", example, "--listen", &taken], 1, &taken),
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
