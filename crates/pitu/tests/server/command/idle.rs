//! A task that never sleeps again can still answer every request.

use std::net::Shutdown;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustls::version::{TLS12, TLS13};

use super::{Pitu, assert_reloaded, revision, secured, write};
use crate::frames::{Http2, PING, fields};
use crate::secure::{Certificates, Client, connect};
use crate::support::{App, PATIENCE, Wire, get, is_own, status};

/// Ticks per second in `/proc`. Asked once, so that no sample contains the time it takes to ask.
static TICKS: LazyLock<u32> = LazyLock::new(|| {
    let rate = Command::new("getconf").arg("CLK_TCK").output().unwrap();
    assert!(rate.status.success());
    let rate = String::from_utf8(rate.stdout).unwrap();
    rate.trim().parse().unwrap()
});

/// User and system time of all threads of just this process.
fn processor_time(pid: u32) -> Duration {
    if cfg!(target_os = "linux") {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        // The command in field 2 can contain spaces and parentheses.
        let (_, rest) = stat.rsplit_once(") ").unwrap();
        let mut fields = rest.split_whitespace().skip(11);
        let mut ticks = || fields.next().unwrap().parse::<u64>().unwrap();
        let total = ticks() + ticks();
        return Duration::from_secs(total) / *TICKS;
    }
    // On macOS ps gives hundredths of a second. On Linux it rounds to seconds.
    let output = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let time = String::from_utf8(output.stdout).unwrap();
    let seconds = time
        .trim()
        .split(':')
        .fold(0.0, |sum, field| sum * 60.0 + field.parse::<f64>().unwrap());
    Duration::from_secs_f64(seconds)
}

fn assert_quiet(pid: u32, when: &str) {
    // A delayed wake-up lengthens the sample. Allow for timer ticks and background
    // work, and give any work left by the last reload a second chance to finish.
    LazyLock::force(&TICKS);
    for attempt in 1..=2 {
        let before = processor_time(pid);
        let start = Instant::now();
        thread::sleep(Duration::from_millis(600));
        let used = processor_time(pid).checked_sub(before).unwrap();
        let elapsed = start.elapsed();
        if used < elapsed / 8 {
            return;
        }
        assert!(
            attempt == 1,
            "{when}: Pitu used {used:?} CPU in {elapsed:?} idle"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Reload {
    Accepted,
    Refused,
    VisitorLeaving,
}

fn reloads(pitu: &mut Pitu, port: u16, kind: Reload, progress: &Sender<()>) {
    let pid = Pid::from_child(&pitu.process);
    for round in 0..100 {
        let mut leaving = matches!(kind, Reload::VisitorLeaving).then(|| {
            let mut visitor = Wire::open(pitu.address);
            assert_eq!(visitor.ask(get("/")).0, 308);
            visitor
        });
        let seconds = 60 + round % 2;
        let config = match kind {
            Reload::Refused => revision(0),
            _ => format!(
                "[server]\nmax_connections = 32\nidle_seconds = {seconds}\n{}",
                revision(port)
            ),
        };
        write(&pitu.config, &config);
        kill_process(pid, Signal::HUP).unwrap();
        if let Some(visitor) = &leaving {
            visitor.stream().shutdown(Shutdown::Write).unwrap();
        }
        // Signals can coalesce. Wait for the outcome of each one.
        let line = pitu.timed_message();
        match kind {
            Reload::Refused => {
                assert!(line.contains("between 1 and 65535"), "{line}");
                assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
            }
            _ => assert_reloaded(&line),
        }
        if let Some(visitor) = &mut leaving {
            visitor.assert_closed();
        }
        progress.send(()).unwrap();
    }
}

fn application() -> (App, Sender<()>) {
    let (resume, next) = channel::<()>();
    let next = Mutex::new(next);
    let app = App::start(move |wire, head| {
        if head.starts_with("GET /events ") {
            wire.send(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Transfer-Encoding: chunked\r\n\r\n",
            );
            wire.send("9\r\ndata: 1\n\n\r\n");
            // As long as the test takes. It drops the sender when it fails.
            if next.lock().unwrap().recv().is_ok() {
                wire.send("9\r\ndata: 2\n\n\r\n0\r\n\r\n");
            }
            return true;
        }
        if head.starts_with("GET /chat ") {
            wire.send("HTTP/1.1 101 Sure\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n");
            while let Ok(byte) = wire.exactly(1) {
                wire.send(byte);
            }
            return false;
        }
        wire.send("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        true
    });
    (app, resume)
}

/// The peer can leave either side of publication. Also force a close that only a
/// reload can cause, by changing whether this HTTP/2 connection is from a proxy.
fn close_http2(pitu: &mut Pitu, port: u16, http2: &mut Http2) {
    let config = format!(
        "[networks]\nfront = ['127.0.0.1']\n{}\
         trusted_proxies = {{ from = ['front'], header = 'x-forwarded-for' }}\n",
        revision(port)
    );
    assert_reloaded(&pitu.reload(&config));
    // A reload alone does not wake an idle connection.
    http2.send(PING, 0, 0, [0; 8]);
    http2.read_to_end();
    assert_eq!(http2.leaving, Some(0));
}

#[test]
fn idle_connections_stay_quiet_after_reloads() {
    let (app, resume) = application();
    let certificates = Certificates::new("idle");
    let client = certificates.issue("example.com", &["example.com"]);
    let (mut pitu, address) = secured("idle", app.port, &certificates);
    let tls = || connect(&client.config(), address, "example.com").unwrap();
    let mut plain = Wire::open(pitu.address);
    let mut secure = [&TLS12, &TLS13].map(|version| {
        let config = Client {
            versions: vec![version],
            ..client.clone()
        }
        .config();
        connect(&config, address, "example.com").unwrap()
    });
    let mut http2 = Http2::connect(&client, address, &[(1, 0)]);
    let mut events = tls();
    events.send(get("/events"));
    assert_eq!(status(&events.head().unwrap()), 200);
    assert_eq!(events.chunk().unwrap(), b"data: 1\n\n");
    // Only Pitu's own application client passes WebSockets.
    let mut chat = is_own().then(|| {
        let mut wire = tls();
        wire.send("GET /chat HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
        assert_eq!(status(&wire.head().unwrap()), 101);
        wire
    });
    let mut check_http1 = || {
        assert_eq!(plain.ask(get("/")).0, 308);
        for wire in &mut secure {
            assert_eq!(wire.ask(get("/")).0, 200);
        }
        if let Some(wire) = &mut chat {
            wire.send("a");
            assert_eq!(wire.exactly(1).unwrap(), b"a");
        }
    };
    check_http1();
    assert_eq!(http2.status(&fields("GET", "/")), Some(200));
    let pid = Pid::from_child(&pitu.process);
    // A spinning signal handler might never write the next acknowledgement.
    thread::scope(|scope| {
        let (progress, wait) = channel();
        scope.spawn(move || {
            loop {
                match wait.recv_timeout(PATIENCE) {
                    Ok(()) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let _ = kill_process(pid, Signal::KILL);
                        break;
                    }
                }
            }
        });
        assert_quiet(pitu.process.id(), "before reloading");
        for kind in [Reload::Accepted, Reload::Refused] {
            reloads(&mut pitu, app.port, kind, &progress);
            assert_quiet(pitu.process.id(), &format!("after {kind:?}"));
            check_http1();
            assert_eq!(http2.status(&fields("GET", "/")), Some(200));
        }

        reloads(&mut pitu, app.port, Reload::VisitorLeaving, &progress);
        // Before the next reload, which could end a task that spins.
        assert_quiet(pitu.process.id(), "after visitors left");
        close_http2(&mut pitu, app.port, &mut http2);
        assert_quiet(pitu.process.id(), "after connections closed");
        check_http1();
    });
    resume.send(()).unwrap();
    assert_eq!(events.chunk().unwrap(), b"data: 2\n\n");
    assert_eq!(events.chunk().unwrap(), b"");
    pitu.process.kill().unwrap();
    pitu.wait();
}
