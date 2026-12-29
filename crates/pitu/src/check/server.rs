//! Checks that only make sense on the server.

use std::collections::HashSet;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pitu::failures::Reason;
use pitu::server::connect;
use tokio::net::UnixStream;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use super::{Config, Folders, Kind, Level, Location, Locations, Report, access};

const WAIT: Duration = Duration::from_secs(2);

pub(super) fn files(
    config: &Config,
    locations: &Locations,
    report: &mut Report,
    limit: io::Result<u64>,
) {
    let at = Some(locations.connections);
    let limit = match limit {
        Ok(limit) => limit,
        Err(error) => {
            report.add(
                Kind::OpenFiles,
                Level::Error,
                at,
                format!(
                    "Cannot check the open file limit in this shell ({error}). Check LimitNOFILE for the service."
                ),
            );
            return;
        }
    };
    let Some(shortage) = config.file_shortage(limit, pitu::cores::count(limit)) else {
        return;
    };
    let wanted = config.server.connections();
    let needed = shortage.needed;
    let (level, effect) = match shortage.lowered {
        Some(number) => (
            Level::Advice,
            format!(" The default would fall to {number}."),
        ),
        None => (Level::Error, String::new()),
    };
    report.add(
        Kind::OpenFiles,
        level,
        at,
        format!(
            "In this shell, max_connections = {wanted} needs {needed} open files. \
             The limit is {limit}.{effect} Check the service's LimitNOFILE separately."
        ),
    );
}

pub(super) fn disk(config: &Config, locations: &Locations, folders: &Folders, report: &mut Report) {
    for site in &config.sites {
        let Some(open) = folders.of(site) else {
            continue;
        };
        let Some(at) = locations.sites.get(site.id().as_ref()) else {
            continue;
        };
        if site.storage.is_none() {
            match open.storage_link() {
                Ok(false) => {}
                Ok(true) => report.add(
                    Kind::StorageLink,
                    Level::Advice,
                    at.public,
                    "Pitu does not follow the public/storage link. Set storage to the uploads \
                     folder or make sure the application serves /storage.",
                ),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    report.add(
                        Kind::StorageLink,
                        Level::Advice,
                        at.public,
                        access("Cannot inspect public/storage"),
                    );
                }
                Err(error) => report.add(
                    Kind::StorageLink,
                    Level::Error,
                    at.public,
                    format!(
                        "Cannot inspect public/storage ({error}). Check the folder permissions."
                    ),
                ),
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    NotChecked,
    Connection(io::Error),
}

pub(super) async fn until<T>(
    deadline: Instant,
    work: impl Future<Output = io::Result<T>>,
) -> Result<T, Failure> {
    if Instant::now() >= deadline {
        return Err(Failure::NotChecked);
    }
    timeout_at(deadline, work)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .map_err(Failure::Connection)
}

pub(super) async fn php(socket: &Path) -> io::Result<()> {
    UnixStream::connect(socket).await.map(drop)
}

pub(super) async fn together<K, F>(
    mut checks: impl Iterator<Item = (K, F)>,
    mut record: impl FnMut(K, Result<(), Failure>),
) where
    F: Future<Output = io::Result<()>> + Send + 'static,
{
    limited(&mut checks, &mut record, 16, Instant::now() + WAIT).await;
    for (key, _) in checks {
        record(key, Err(Failure::NotChecked));
    }
}

// Refill each free slot immediately, but report in configuration order.
// Leave unstarted work to the caller so it need not construct a future for each name.
pub(super) async fn limited<K, F, T>(
    checks: &mut impl Iterator<Item = (K, F)>,
    mut record: impl FnMut(K, Result<T, Failure>),
    slots: usize,
    deadline: Instant,
) where
    F: Future<Output = io::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    let mut tasks = JoinSet::new();
    let mut results = Vec::new();
    loop {
        while tasks.len() < slots && Instant::now() < deadline {
            let Some((key, work)) = checks.next() else {
                break;
            };
            let index = results.len();
            results.push((key, Err(Failure::NotChecked)));
            tasks.spawn(async move { (index, until(deadline, work).await) });
        }
        let Some(done) = tasks.join_next().await else {
            break;
        };
        if let Ok((index, result)) = done {
            results[index].1 = result;
        }
    }
    for (key, result) in results {
        record(key, result);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Application {
    Port(u16),
    Php(PathBuf),
}

fn targets<'a>(
    config: &'a Config,
    locations: &Locations,
    folders: &Folders,
) -> impl Iterator<Item = (Location, Application, Option<&'a str>)> {
    let mut targets = Vec::new();
    for site in &config.sites {
        let Some(at) = locations.sites.get(site.id().as_ref()) else {
            continue;
        };
        if let Some(port) = site.port {
            targets.push((at.upstream, Application::Port(port), None));
        } else if let Some((_, socket)) = folders.of(site).and_then(|open| open.program()) {
            // Only connect through a socket that passed the same checks as a request.
            targets.push((at.upstream, Application::Php(socket.to_owned()), None));
        }
        for (rule, &location) in site.paths.iter().zip(&at.path_ports) {
            if let (Some(port), Some(location)) = (rule.port(), location) {
                targets.push((location, Application::Port(port), Some(rule.path())));
            }
        }
    }
    // Inline path rules can precede the site's port. Keep the first mention of
    // each application, including shared pools whose queues a check could fill.
    targets.sort_by_key(|(at, _, _)| (at.line, at.column));
    let mut seen = HashSet::new();
    targets
        .into_iter()
        .filter(move |(_, target, _)| seen.insert(target.clone()))
}

pub(super) async fn applications(
    config: &Config,
    locations: &Locations,
    folders: &Folders,
    report: &mut Report,
) {
    let checks = targets(config, locations, folders).map(|(at, target, path)| {
        let port = match target {
            Application::Port(port) => Some(port),
            Application::Php(_) => None,
        };
        ((at, port, path), async move {
            match target {
                Application::Port(port) => {
                    connect((Ipv4Addr::LOCALHOST, port).into()).await.map(drop)
                }
                Application::Php(socket) => php(&socket).await,
            }
        })
    });
    together(checks, |(at, port, path), result| {
        connection(report, at, port, path, result);
    })
    .await;
}

pub(super) fn connection(
    report: &mut Report,
    at: Location,
    port: Option<u16>,
    path: Option<&str>,
    result: Result<(), Failure>,
) {
    let Err(failure) = result else { return };
    let kind = if port.is_some() {
        Kind::Application
    } else {
        Kind::PhpFpm
    };
    let target = match (port, path) {
        (Some(port), Some(path)) => format!("127.0.0.1:{port} for path {path:?}"),
        (Some(port), None) => format!("127.0.0.1:{port}"),
        (None, _) => "PHP-FPM".to_owned(),
    };
    let message = match failure {
        Failure::NotChecked => format!("{target} was not checked in time. Run the check again."),
        Failure::Connection(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            report.add(
                kind,
                Level::Advice,
                Some(at),
                access(format_args!("Permission denied connecting to {target}")),
            );
            return;
        }
        Failure::Connection(error) => {
            let step = match Reason::of_dial(&error) {
                Reason::NoFile => {
                    "This command may not open more files. Raise the limit and check again."
                }
                Reason::NoLocalPort => "The server has no free local port. Check again later.",
                _ if error.kind() == io::ErrorKind::WouldBlock => {
                    "The queue of the pool is full. Check again when it is less busy."
                }
                _ if port.is_none() => {
                    "Check that the pool is running and its socket path is correct."
                }
                Reason::NotListening => "Start the application or correct its port.",
                _ => "Check whether the application is busy or its port is wrong.",
            };
            format!("Cannot confirm a connection to {target} ({error}). {step}")
        }
    };
    report.add(kind, Level::Error, Some(at), message);
}

#[cfg(test)]
mod tests {
    use super::super::tests::file;
    use super::*;

    #[test]
    fn a_shared_port_belongs_to_the_first_setting_in_file_order() {
        let input = r#"[[sites]]
host = "example.com"
paths = [{ exact = "/first", port = 8001 }]
port = 8001
[[sites]]
host = "other.example.com"
port = 8002
[[sites.paths]]
prefix = "/shared"
port = 8002
[[sites.paths]]
exact = "/other\npath"
port = 8003
"#;
        let (config, locations) = file("check-path-order", input);
        let mut report = Report::default();
        for (at, target, path) in targets(&config, &locations, &Folders::default()) {
            let Application::Port(port) = target else {
                panic!("unexpected PHP socket");
            };
            let error = io::ErrorKind::ConnectionRefused.into();
            connection(
                &mut report,
                at,
                Some(port),
                path,
                Err(Failure::Connection(error)),
            );
        }
        let messages = &report.diagnostics;
        assert_eq!(messages.len(), 3);
        for (message, (line, port)) in messages.iter().zip([(3, 8001), (7, 8002), (13, 8003)]) {
            assert_eq!(message.at.unwrap().line, line);
            assert!(message.message.contains(&format!("127.0.0.1:{port}")));
            assert!(message.message.contains("Start the application"));
        }
        assert!(messages[0].message.contains("/first"));
        assert!(!messages[1].message.contains("/shared"));
        assert!(messages[2].message.contains(r"/other\npath"));
    }
}
