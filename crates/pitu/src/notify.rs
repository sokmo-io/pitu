//! What the service manager hears from the process that accepts connections.

use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::{Arc, Once};
use std::time::Duration;

use pitu::config::{ConfigError, LoadError};
use pitu::failures::{Failures, timed};
use rustix::time::{ClockId, clock_gettime};

pub(super) struct Service {
    socket: UnixDatagram,
    address: SocketAddr,
    log: Arc<Failures>,
    warning: Once,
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
        }))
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
    }

    pub(super) fn reloading(&self) {
        self.send(&reloading());
    }

    pub(super) fn stopping(&self) {
        self.send("STOPPING=1");
    }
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
