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

pub(super) async fn until(
    deadline: Instant,
    work: impl Future<Output = io::Result<()>>,
) -> Result<(), Failure> {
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

// Refill each free slot immediately, but report in configuration order.
pub(super) async fn together<K, F>(
    mut checks: impl Iterator<Item = (K, F)>,
    mut record: impl FnMut(K, Result<(), Failure>),
) where
    F: Future<Output = io::Result<()>> + Send + 'static,
{
    let deadline = Instant::now() + WAIT;
    let mut tasks = JoinSet::new();
    let mut results = Vec::new();
    loop {
        while tasks.len() < 16 && Instant::now() < deadline {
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
    for (key, _) in checks {
        record(key, Err(Failure::NotChecked));
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Application {
    Port(u16),
    Php(PathBuf),
}

pub(super) async fn applications(
    config: &Config,
    locations: &Locations,
    folders: &Folders,
    report: &mut Report,
) {
    // Sites can share a pool. One connection for each could fill its queue.
    let mut seen = HashSet::new();
    let checks = config.sites.iter().filter_map(|site| {
        let at = locations.sites.get(site.id().as_ref())?.upstream;
        let target = if let Some(port) = site.port {
            Application::Port(port)
        } else {
            // Only connect through a path that passed the same checks as a request.
            let (_, socket) = folders.of(site)?.program()?;
            Application::Php(socket.to_owned())
        };
        if !seen.insert(target.clone()) {
            return None;
        }
        Some(((at, site.port), async move {
            match target {
                Application::Port(port) => {
                    connect((Ipv4Addr::LOCALHOST, port).into()).await.map(drop)
                }
                Application::Php(socket) => php(&socket).await,
            }
        }))
    });
    together(checks, |(at, port), result| {
        connection(report, at, port, result);
    })
    .await;
}

pub(super) fn connection(
    report: &mut Report,
    at: Location,
    port: Option<u16>,
    result: Result<(), Failure>,
) {
    let Err(failure) = result else { return };
    let kind = if port.is_some() {
        Kind::Application
    } else {
        Kind::PhpFpm
    };
    let target = port.map_or_else(|| "PHP-FPM".to_owned(), |port| format!("127.0.0.1:{port}"));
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
