//! What the service manager hears from the process that accepts connections.

use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::Duration;

use pitu::config::{ConfigError, LoadError};
use pitu::cores::Watchdog;
use pitu::failures::{Failures, timed};
use rustix::time::{ClockId, clock_gettime};

pub(super) struct Service {
    socket: UnixDatagram,
    address: SocketAddr,
    log: Arc<Failures>,
    warning: Once,
    running: Arc<Mutex<bool>>,
}

impl Service {
    pub(super) fn open(log: &Arc<Failures>) -> Option<Arc<Self>> {
        let address = address(&env::var_os("NOTIFY_SOCKET")?)?;
        let socket = UnixDatagram::unbound().and_then(|socket| {
            // A manager that does not read may never hold up the server.
            socket.set_nonblocking(true)?;
            Ok(socket)
        });
        let Ok(socket) = socket else {
            warn(log);
            return None;
        };
        Some(Arc::new(Self {
            socket,
            address,
            log: Arc::clone(log),
            warning: Once::new(),
            running: Arc::default(),
        }))
    }

    pub(super) fn watchdog(self: &Arc<Self>) -> Option<Watchdog> {
        let interval = watchdog_interval(
            env::var_os("WATCHDOG_USEC").as_deref(),
            env::var_os("WATCHDOG_PID").as_deref(),
            std::process::id(),
        )?;
        Some(Watchdog {
            interval,
            report: Box::new(self.reporter()),
        })
    }

    fn reporter(self: &Arc<Self>) -> impl Fn() + Send + Sync + 'static {
        // Keep no service alive through STOPPING. Only the accept loop can
        // close this gate, and the reporter never waits for it or the log.
        let running = Arc::clone(&self.running);
        let service = Arc::downgrade(self);
        move || {
            let Ok(active) = running.try_lock() else {
                return;
            };
            if !*active {
                return;
            }
            if let Some(service) = service.upgrade() {
                let _ = service.socket.send_to_addr(b"WATCHDOG=1", &service.address);
            }
        }
    }

    fn send(&self, message: &str) {
        let sent = self.socket.send_to_addr(message.as_bytes(), &self.address);
        if sent.is_err() {
            self.warning.call_once(|| warn(&self.log));
        }
    }

    /// The start or a reload ended, also when Pitu refused the file. The status is one line
    /// and quotes nothing from a file, because each line is an assignment for the manager.
    pub(super) fn ready(&self, status: &str) {
        self.send(&format!("READY=1\nSTATUS={status}"));
        *self.running.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    pub(super) fn reloading(&self) {
        self.send(&reloading());
    }

    pub(super) fn stopping(&self) {
        *self.running.lock().unwrap_or_else(PoisonError::into_inner) = false;
        // A report can arrive after the manager began to stop Pitu, and it starts the watchdog
        // again. Without one, the open requests have all the time of the drain.
        self.send("STOPPING=1\nWATCHDOG_USEC=0");
    }
}

fn watchdog_interval(usec: Option<&OsStr>, pid: Option<&OsStr>, process: u32) -> Option<Duration> {
    fn number(value: &OsStr) -> Option<u64> {
        let digits = value.to_str()?;
        if digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    }

    if let Some(pid) = pid {
        if number(pid)? != u64::from(process) {
            return None;
        }
    }
    let timeout = Duration::from_micros(number(usec?)?);
    (!timeout.is_zero()).then(|| (timeout / 2).min(Duration::from_secs(1)))
}

fn warn(log: &Failures) {
    log.say(timed(
        "Cannot notify the service manager. Check NOTIFY_SOCKET.",
    ));
}

fn address(name: &OsStr) -> Option<SocketAddr> {
    match name.as_bytes() {
        [b'/', ..] => SocketAddr::from_pathname(name).ok(),
        #[cfg(target_os = "linux")]
        [b'@', rest @ ..] if !rest.is_empty() => {
            use std::os::linux::net::SocketAddrExt;
            SocketAddr::from_abstract_name(rest).ok()
        }
        _ => None,
    }
}

fn reloading() -> String {
    // The manager compares this with the time it sent SIGHUP, on the same clock.
    let now = clock_gettime(ClockId::Monotonic);
    let micros = Duration::try_from(now).unwrap_or_default().as_micros();
    format!("RELOADING=1\nMONOTONIC_USEC={micros}")
}

/// Only the position, because the diagnostic can quote a value from the file.
pub(super) fn refusal(error: &LoadError) -> String {
    let invalid = error.source().and_then(|e| e.downcast_ref::<ConfigError>());
    timed(match invalid.and_then(ConfigError::location) {
        Some(at) => format!(
            "Reload refused at line {}, column {}. Check the log.",
            at.line, at.column
        ),
        None => "Reload refused. Check the log.".into(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pitu::config::Config;

    use super::*;

    #[test]
    fn reports_follow_ready_continue_across_reload_and_end_before_stopping() {
        struct Unlink(std::path::PathBuf);
        impl Drop for Unlink {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let path = std::path::PathBuf::from(format!("watch-{}.sock", std::process::id()));
        let receiver = UnixDatagram::bind(&path).unwrap();
        let _unlink = Unlink(path.clone());
        let socket = UnixDatagram::unbound().unwrap();
        socket.set_nonblocking(true).unwrap();
        let service = Arc::new(Service {
            socket,
            address: SocketAddr::from_pathname(&path).unwrap(),
            log: Arc::default(),
            warning: Once::new(),
            running: Arc::default(),
        });
        let report = service.reporter();
        receiver.set_nonblocking(true).unwrap();
        let read = || {
            let mut bytes = [0; 256];
            let n = receiver.recv(&mut bytes).unwrap();
            String::from_utf8(bytes[..n].to_vec()).unwrap()
        };
        report();
        service.ready("started");
        assert_eq!(read(), "READY=1\nSTATUS=started");
        report();
        assert_eq!(read(), "WATCHDOG=1");
        service.reloading();
        assert!(read().starts_with("RELOADING=1\n"));
        report();
        assert_eq!(read(), "WATCHDOG=1");
        service.stopping();
        report();
        assert_eq!(read(), "STOPPING=1\nWATCHDOG_USEC=0");
        assert_eq!(
            receiver.recv(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn only_a_watchdog_for_this_process_requests_reports() {
        let second = Duration::from_secs(1);
        for (usec, pid, expected) in [
            (None, None, None),
            (None, Some("123"), None),
            (Some("30000000"), None, Some(second)),
            (Some("30000000"), Some("123"), Some(second)),
            (
                Some("500000"),
                Some("123"),
                Some(Duration::from_millis(250)),
            ),
            (Some("30000000"), Some("124"), None),
            (Some("30000000"), Some("4294967419"), None),
        ] {
            assert_eq!(
                watchdog_interval(usec.map(OsStr::new), pid.map(OsStr::new), 123),
                expected
            );
        }
        for bad in [
            "",
            "0",
            " 123",
            "123 ",
            "+123",
            "-123",
            "123.0",
            "123\n",
            "18446744073709551616",
            &"9".repeat(4096),
        ] {
            let bad = Some(OsStr::new(bad));
            assert_eq!(watchdog_interval(bad, None, 123), None);
            assert_eq!(
                watchdog_interval(Some(OsStr::new("30000000")), bad, 123),
                None
            );
        }
        for byte in 0..=255 {
            let bytes = [b'1', byte];
            let usec = Some(OsStr::from_bytes(&bytes));
            assert_eq!(
                watchdog_interval(usec, None, 123).is_some(),
                byte.is_ascii_digit()
            );
        }
    }

    #[test]
    fn only_absolute_paths_and_linux_abstract_names_are_destinations() {
        for name in [
            "",
            "@",
            "relative",
            "../socket",
            "unix:/run/socket",
            "vsock:1:2",
        ] {
            assert!(address(OsStr::new(name)).is_none(), "{name}");
        }
        assert!(address(OsStr::new(&"/".repeat(1024))).is_none());
        assert_eq!(
            address(OsStr::new("@pitu")).is_some(),
            cfg!(target_os = "linux")
        );
        let path = Path::new(OsStr::from_bytes(b"/run/\xff"));
        assert_eq!(address(path.as_os_str()).unwrap().as_pathname(), Some(path));
    }

    #[test]
    fn a_refusal_has_the_position_and_nothing_from_the_file_or_its_name() {
        let path = Path::new("/private/a\nREADY=1");
        let site = "[[sites]]\nhost = 'example.com'\n";
        for (rest, expected) in [
            (
                "port = 0\n",
                "Reload refused at line 3, column 8. Check the log.",
            ),
            (
                "private_key = 'hidden'\n",
                "Reload refused at line 3, column 1. Check the log.",
            ),
        ] {
            let error = Config::parse(&format!("{site}{rest}")).unwrap_err();
            let text = refusal(&LoadError::config(path, error));
            assert_eq!(text.split_once(' ').unwrap().1, expected);
        }
        // Nobody can read this file, so there is no position.
        let error = Config::load(Path::new("/no/such\nREADY=1")).unwrap_err();
        let text = refusal(&error);
        assert_eq!(
            text.split_once(' ').unwrap().1,
            "Reload refused. Check the log."
        );
    }

    #[test]
    fn reload_time_uses_the_system_monotonic_clock_in_microseconds() {
        let now = || {
            Duration::try_from(clock_gettime(ClockId::Monotonic))
                .unwrap()
                .as_micros()
        };
        let before = now();
        let message = reloading();
        let after = now();
        let time = message
            .strip_prefix("RELOADING=1\nMONOTONIC_USEC=")
            .unwrap()
            .parse::<u128>()
            .unwrap();
        assert!((before..=after).contains(&time));
    }
}
