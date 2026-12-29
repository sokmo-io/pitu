//! A matching executable cannot tell us which configuration a listener serves.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use super::{Config, Kind, Level, Location, Locations, Report};
use crate::bound;

pub(super) fn check(config: &Config, locations: &Locations, report: &mut Report) {
    let mut held = None;
    let server = &config.server;
    for &address in server.http.iter().chain(&server.https) {
        // Never call listen. With SO_REUSEPORT even a brief listener could
        // take visitors away from the running service.
        let Err(error) = bound(address).map(drop) else {
            continue;
        };
        let pitu = error.kind() == io::ErrorKind::AddrInUse
            && held
                .get_or_insert_with(|| running(locations))
                .contains(&address);
        let at = locations.listeners.get(&address).copied();
        failed(report, at, address, &error, pitu);
    }
}

fn failed(
    report: &mut Report,
    at: Option<Location>,
    address: SocketAddr,
    error: &io::Error,
    pitu: bool,
) {
    let (level, message) = match error.kind() {
        io::ErrorKind::AddrInUse if pitu => (
            Level::Advice,
            format!(
                "A running Pitu has {address}. This is expected if it uses this file. \
                 Otherwise this service cannot start until the address is free."
            ),
        ),
        // The right to use these ports comes from the unit, so the service user has it only there.
        io::ErrorKind::PermissionDenied if address.port() < 1024 => (
            Level::Advice,
            format!(
                "This user cannot open {address} from a shell. The service can if its unit has \
                 AmbientCapabilities=CAP_NET_BIND_SERVICE. Run the check with sudo to see \
                 whether another program has the port."
            ),
        ),
        io::ErrorKind::PermissionDenied => {
            let uid = rustix::process::geteuid().as_raw();
            (
                Level::Advice,
                format!("UID {uid} cannot bind {address}. Run the check as the service user."),
            )
        }
        kind => {
            let step = if kind == io::ErrorKind::AddrInUse {
                "Check which program holds the port or choose another port."
            } else {
                "Check the server's local addresses and port."
            };
            (
                Level::Error,
                format!("Cannot bind {address} ({error}). {step}"),
            )
        }
    };
    report.add(Kind::Listener, level, at, message);
}

// Linux prints each 32-bit word of a network address in native byte order.
fn encoded(address: SocketAddr) -> String {
    let ip = match address {
        SocketAddr::V4(v4) => format!("{:08X}", u32::from_ne_bytes(v4.ip().octets())),
        SocketAddr::V6(v6) => {
            let bytes = v6.ip().octets();
            let words = bytes
                .chunks_exact(4)
                .filter_map(|chunk| chunk.try_into().ok());
            let mut text = String::new();
            for word in words {
                let _ = write!(text, "{:08X}", u32::from_ne_bytes(word));
            }
            text
        }
    };
    format!("{ip}:{:04X}", address.port())
}

fn listener(row: &str, address: &str) -> Option<u64> {
    let mut fields = row.split_ascii_whitespace();
    if fields.nth(1)? != address || fields.nth(1)? != "0A" {
        return None;
    }
    fields.nth(5)?.parse().ok().filter(|&inode| inode != 0)
}

fn running(locations: &Locations) -> HashSet<SocketAddr> {
    let mut held = HashSet::new();
    if !cfg!(target_os = "linux") {
        return held;
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut sockets = Vec::new();
    for (path, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        let Ok(file) = File::open(path) else { continue };
        let addresses: Vec<_> = locations
            .listeners
            .keys()
            .filter(|a| a.is_ipv6() == v6)
            .map(|&a| (a, encoded(a)))
            .collect();
        let rows = BufReader::new(file.take(4 * 1024 * 1024)).lines();
        for row in rows.map_while(Result::ok) {
            if Instant::now() >= deadline {
                return held;
            }
            for (addr, key) in &addresses {
                if let Some(inode) = listener(&row, key) {
                    sockets.push((*addr, format!("socket:[{inode}]")));
                }
            }
        }
    }
    if sockets.is_empty() {
        return held;
    }
    let Ok(exe) = fs::metadata("/proc/self/exe") else {
        return held;
    };
    let Ok(processes) = fs::read_dir("/proc") else {
        return held;
    };
    for process in processes.flatten() {
        if Instant::now() >= deadline {
            break;
        }
        if !process
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let path = process.path();
        let Ok(other) = fs::metadata(path.join("exe")) else {
            continue;
        };
        if (exe.dev(), exe.ino()) != (other.dev(), other.ino()) {
            continue;
        }
        let Ok(files) = fs::read_dir(path.join("fd")) else {
            continue;
        };
        for file in files.flatten() {
            if Instant::now() >= deadline {
                return held;
            }
            let Ok(target) = fs::read_link(file.path()) else {
                continue;
            };
            for (addr, socket) in &sockets {
                if target.to_str() == Some(socket) {
                    held.insert(*addr);
                }
            }
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_never_listens_and_releases_the_port() {
        let socket = bound("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = socket.local_addr().unwrap();
        // Linux refuses the visitor, macOS does not answer.
        let attempt = std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300));
        assert!(attempt.is_err(), "somebody took the visitor");
        let input = format!("[server]\nhttp=['{address}']\n[[sites]]\nhost='example.com'\nport=1");
        let (mut config, locations) = crate::check::tests::file("check-release", &input);
        config.server.https.clear();
        let mut report = Report::default();
        drop(socket);
        check(&config, &locations, &mut report);
        assert!(report.diagnostics.is_empty());
        // A second socket with SO_REUSEADDR could hide a leaked bind.
        tokio::net::TcpSocket::new_v4()
            .unwrap()
            .bind(address)
            .unwrap();
    }

    #[test]
    fn a_matching_program_does_not_identify_the_service() {
        let address = "127.0.0.1:8080".parse().unwrap();
        let at = Some(Location { line: 2, column: 7 });
        let mut report = Report::default();
        let busy = io::ErrorKind::AddrInUse.into();
        failed(&mut report, at, address, &busy, false);
        assert_eq!(report.diagnostics[0].level, Level::Error);
        let mut report = Report::default();
        failed(&mut report, at, address, &busy, true);
        let [item] = &report.diagnostics[..] else {
            panic!("expected advice")
        };
        assert_eq!(item.at.unwrap().line, 2);
        assert_eq!(item.level, Level::Advice);
        for part in [
            "running Pitu",
            &address.to_string(),
            "this file",
            "cannot start",
        ] {
            assert!(item.message.contains(part), "{}", item.message);
        }
    }

    #[test]
    fn a_low_port_is_not_blamed_on_the_wrong_user() {
        let message = |address: &str| {
            let mut report = Report::default();
            let denied = io::ErrorKind::PermissionDenied.into();
            failed(&mut report, None, address.parse().unwrap(), &denied, false);
            assert_eq!(report.diagnostics[0].level, Level::Advice);
            report.diagnostics.remove(0).message
        };
        for address in ["0.0.0.0:80", "[::]:443", "0.0.0.0:1023"] {
            let message = message(address);
            assert!(message.contains("CAP_NET_BIND_SERVICE"), "{message}");
            assert!(!message.contains("as the service user"), "{message}");
        }
        assert!(message("0.0.0.0:1024").contains("as the service user"));
    }

    #[test]
    fn a_port_held_by_this_executable_is_recognised_on_linux() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let input = format!("[server]\nhttp=['{address}']\n[[sites]]\nhost='example.com'\nport=1");
        let (mut config, locations) = crate::check::tests::file("check-held", &input);
        assert_eq!(
            running(&locations).contains(&address),
            cfg!(target_os = "linux")
        );
        config.server.https.clear();
        let mut report = Report::default();
        check(&config, &locations, &mut report);
        assert_eq!(report.diagnostics.len(), 1);
        let expected = if cfg!(target_os = "linux") {
            Level::Advice
        } else {
            Level::Error
        };
        assert_eq!(report.diagnostics[0].level, expected);
    }

    #[test]
    fn only_a_listening_socket_with_the_same_ip_and_port_matches() {
        let addr: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let local = encoded(addr);
        for (state, inode, expected) in [
            ("0A", "42", Some(42)),
            ("01", "42", None),
            ("0A", "0", None),
            ("0A", "?", None),
            ("0A", "18446744073709551616", None),
        ] {
            let row = format!("0: {local} peer {state} 0 0 0 0 0 {inode}");
            assert_eq!(listener(&row, &local), expected);
            for other in ["127.0.0.1:8081", "0.0.0.0:8080", "[::1]:8080"] {
                assert_eq!(listener(&row, &encoded(other.parse().unwrap())), None);
            }
            for cut in 0..row.len() {
                let _ = listener(&row[..cut], &local);
            }
        }
        if cfg!(target_endian = "little") {
            assert_eq!(local, "0100007F:1F90");
            assert_eq!(
                encoded("[::1]:443".parse().unwrap()),
                "00000000000000000000000001000000:01BB"
            );
        }
    }
}
