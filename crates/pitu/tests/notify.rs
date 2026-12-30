//! The service in the guide and the messages it waits for.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

const WAIT: Duration = Duration::from_secs(20);
const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";

#[test]
fn the_service_checks_before_start_and_leaves_reload_to_the_manager() {
    let guide = include_str!("../../../docs/guides/server.md");
    let (_, service) = guide.split_once("[Service]\n").unwrap();
    let (service, _) = service.split_once("[Install]").unwrap();
    assert!(service.lines().any(|line| line == "Type=notify-reload"));
    assert!(
        service
            .lines()
            .any(|line| line == "ExecStartPre=/usr/local/bin/pitu --check /etc/pitu/pitu.toml")
    );
    // On systemd 255 a reload command can finish before the first notification.
    assert!(!service.lines().any(|line| line.starts_with("ExecReload")));
}

#[test]
fn the_watchdog_restarts_without_a_core_dump() {
    let service = include_str!("../debian/pitu.service");
    for setting in [
        "WatchdogSec=30",
        "WatchdogSignal=SIGKILL",
        "Restart=on-failure",
    ] {
        assert!(service.lines().any(|line| line == setting), "{setting}");
    }
}

struct Service {
    child: Child,
    log: Receiver<String>,
    config: PathBuf,
    warnings: usize,
}

impl Service {
    fn start(name: &str, socket: Option<&Path>, address: &str) -> Self {
        let config = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("notify-{name}.toml"));
        fs::write(&config, SITE).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pitu"));
        command.env_remove("NOTIFY_SOCKET");
        if let Some(path) = socket {
            command.env("NOTIFY_SOCKET", path);
        }
        let mut child = command
            .arg("--serve")
            .arg(&config)
            .args(["--listen", address])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stderr.take().unwrap());
        let (send, log) = channel();
        thread::spawn(move || {
            for line in lines.lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            log,
            config,
            warnings: 0,
        }
    }

    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.child), signal).unwrap();
    }

    fn wait(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < WAIT, "Pitu did not stop");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn logged(&mut self, text: &str) -> String {
        loop {
            let line = self.log.recv_timeout(WAIT).unwrap();
            self.warnings += usize::from(line.contains("NOTIFY_SOCKET"));
            if line.contains(text) {
                return line;
            }
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.config);
    }
}

fn socket(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("pitu-{}-{name}.sock", std::process::id()))
}

fn receive(socket: &UnixDatagram) -> String {
    let mut bytes = [0; 1024];
    let size = socket.recv(&mut bytes).unwrap();
    String::from_utf8(bytes[..size].to_vec()).unwrap()
}

fn lifecycle(receiver: &UnixDatagram, path: &Path, name: &str) {
    receiver.set_read_timeout(Some(WAIT)).unwrap();
    let mut pitu = Service::start(name, Some(path), "127.0.0.1:0");
    let ready = |event: &str| {
        let message = receive(receiver);
        let time = message
            .strip_prefix("READY=1\nSTATUS=")
            .unwrap()
            .strip_suffix(event)
            .unwrap();
        assert_eq!(time.len(), 20);
        assert!(time.ends_with('Z'));
    };
    ready(" started, 1 site");
    let next = format!("{SITE}[[sites]]\nhost = 'shop.example.com'\nport = 8002\n");
    fs::write(&pitu.config, next).unwrap();
    let reloading = || {
        let message = receive(receiver);
        message
            .strip_prefix("RELOADING=1\nMONOTONIC_USEC=")
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    pitu.signal(Signal::HUP);
    let first = reloading();
    // Ask again while the first result may still be on its way.
    pitu.signal(Signal::HUP);
    ready(" reloaded, 2 sites");
    let second = reloading();
    assert!(second >= first);
    ready(" reloaded, 2 sites");
    fs::write(&pitu.config, "[[sites]]\nhost = 'example.com'\nport = 0\n").unwrap();
    pitu.signal(Signal::HUP);
    assert!(reloading() >= second);
    ready(" Reload refused at line 3, column 8. Check the log.");
    pitu.signal(Signal::TERM);
    assert_eq!(receive(receiver), "STOPPING=1\nWATCHDOG_USEC=0");
    assert!(pitu.wait().success());
}

#[test]
fn start_two_close_reloads_refusal_and_stop() {
    let path = socket("sequence");
    let receiver = UnixDatagram::bind(&path).unwrap();
    lifecycle(&receiver, &path, "sequence");
    fs::remove_file(path).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn abstract_socket_receives_the_same_sequence() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::SocketAddr;

    let name = format!("pitu-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    let receiver = UnixDatagram::bind_addr(&address).unwrap();
    lifecycle(&receiver, Path::new(&format!("@{name}")), "abstract");
}

#[test]
fn nothing_follows_the_message_that_pitu_stops() {
    let path = socket("drain");
    let receiver = UnixDatagram::bind(&path).unwrap();
    receiver.set_read_timeout(Some(WAIT)).unwrap();
    let mut pitu = Service::start("drain", Some(&path), "127.0.0.1:0");
    let line = pitu.logged("Listening on http://");
    let (_, address) = line.split_once("http://").unwrap();
    let (address, _) = address.split_once(',').unwrap();
    assert!(receive(&receiver).starts_with("READY=1\n"));
    // An application that does not answer holds up the stop.
    let app = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = app.local_addr().unwrap().port();
    let site = format!("[[sites]]\nhost = 'example.com'\nport = {port}\n");
    fs::write(&pitu.config, site).unwrap();
    pitu.signal(Signal::HUP);
    assert!(receive(&receiver).starts_with("RELOADING=1\n"));
    assert!(receive(&receiver).starts_with("READY=1\n"));
    pitu.logged(": reloaded");
    let mut visitor = TcpStream::connect(address).unwrap();
    visitor
        .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .unwrap();
    let request = app.accept().unwrap();
    pitu.signal(Signal::TERM);
    assert_eq!(receive(&receiver), "STOPPING=1\nWATCHDOG_USEC=0");
    pitu.signal(Signal::HUP);
    pitu.logged(": reloaded");
    drop((visitor, request));
    assert!(pitu.wait().success());
    receiver.set_nonblocking(true).unwrap();
    let error = receiver.recv(&mut [0]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    fs::remove_file(path).unwrap();
}

#[test]
fn a_busy_port_fails_start_without_a_ready_message() {
    let path = socket("busy");
    let receiver = UnixDatagram::bind(&path).unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut pitu = Service::start("busy", Some(&path), &busy.local_addr().unwrap().to_string());
    assert_eq!(pitu.wait().code(), Some(1));
    pitu.logged("using this port");
    receiver.set_nonblocking(true).unwrap();
    assert_eq!(
        receiver.recv(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    fs::remove_file(path).unwrap();
}

fn serves_without_a_reader(path: Option<&Path>, name: &str) {
    let mut pitu = Service::start(name, path, "127.0.0.1:0");
    pitu.logged("Listening on");
    pitu.signal(Signal::HUP);
    pitu.logged(": reloaded");
    pitu.signal(Signal::TERM);
    assert!(pitu.wait().success());
    while let Ok(line) = pitu.log.recv_timeout(WAIT) {
        pitu.warnings += usize::from(line.contains("NOTIFY_SOCKET"));
    }
    // Every message fails, and the log says so once.
    let fails = path.is_some_and(|name| !name.as_os_str().is_empty());
    assert_eq!(pitu.warnings, usize::from(fails));
}

#[test]
fn absent_empty_and_missing_sockets_do_not_prevent_service() {
    serves_without_a_reader(None, "absent");
    serves_without_a_reader(Some(Path::new("")), "empty");
    serves_without_a_reader(Some(&socket("missing")), "missing");
}

#[test]
fn a_receiver_that_never_reads_cannot_hold_up_a_reload_or_stop() {
    let path = socket("full");
    let _receiver = UnixDatagram::bind(&path).unwrap();
    // On Linux a sender can run out of room before the receiver does. It is full when a new sender
    // cannot send anything.
    let full = (0..1000).any(|_| {
        let sender = UnixDatagram::unbound().unwrap();
        sender.set_nonblocking(true).unwrap();
        let sent = (0..65536).take_while(|_| sender.send_to(b".", &path).is_ok());
        sent.count() == 0
    });
    assert!(full);
    serves_without_a_reader(Some(&path), "full");
    fs::remove_file(path).unwrap();
}
