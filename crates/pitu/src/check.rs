//! The ordinary file check and the optional checks on the service host.

mod ports;
mod server;

use std::error::Error as _;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use pitu::certificates;
use pitu::files::folder::{Folders, Part};
use pitu::tls::Certificates;
use pitu_config::{Config, Location, Locations};

use super::{Error, Options, report_problems, write_now};

const PERMISSIONS: &str = "Check as the user that runs Pitu, with the same file and folder, \
    for example with sudo -u pitu. If that user has no access either, make it the owner of the files";
const TIME_LIMIT: Duration = Duration::from_secs(10);

pub(super) fn show(path: &Path, options: Options) -> Result<ExitCode, Error> {
    if !options.server {
        let config = Config::load_with_advice(path, |at, message| {
            write_now(&format!(
                "{}:{}:{}: advice: {message}",
                path.display(),
                at.line,
                at.column
            ));
        })?;
        println!("{}: configuration is valid", path.display());
        let (_, problems) = options.folder()?.load(&config, &Certificates::default());
        report_problems(&problems, write_now);
        if problems
            .iter()
            .any(certificates::Problem::permission_denied)
        {
            write_now(PERMISSIONS);
        }
        let folders = Folders::open(&config, &Folders::default());
        report_problems(folders.problems(), write_now);
        return Ok(ExitCode::SUCCESS);
    }

    // A pipe or a stalled filesystem can block even before the first connection.
    // Only the command thread prints. On timeout it can exit without joining the worker.
    let file = path.to_owned();
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _ = send.send(inspect(&file, &options));
    })?;
    let report = match receive.recv_timeout(TIME_LIMIT) {
        Ok(result) => result?,
        Err(RecvTimeoutError::Timeout) => return Err(format!(
            "Server check timed out after {} seconds. Check the input and mounted folders, then try again.",
            TIME_LIMIT.as_secs()
        ).into()),
        Err(RecvTimeoutError::Disconnected) => return Err(
            "Server check stopped before it finished. Run the check again.".into(),
        ),
    };
    writeln!(
        io::stdout().lock(),
        "{}: configuration is valid",
        path.display()
    )?;
    Ok(report.show(path))
}

#[derive(Debug, PartialEq, Eq)]
enum Level {
    Advice,
    Error,
}

struct Diagnostic {
    level: Level,
    at: Option<Location>,
    message: String,
}

#[derive(Default)]
struct Report {
    diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn add(&mut self, level: Level, at: Option<Location>, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            level,
            at,
            message: message.into(),
        });
    }

    fn show(mut self, path: &Path) -> ExitCode {
        let mut code = ExitCode::SUCCESS;
        self.diagnostics
            .sort_by_key(|item| item.at.map(|at| (at.line, at.column)));
        for Diagnostic { level, at, message } in self.diagnostics {
            let level = match level {
                Level::Advice => "advice",
                Level::Error => {
                    code = ExitCode::FAILURE;
                    "error"
                }
            };
            let place = at.map_or_else(String::new, |at| format!(":{}:{}", at.line, at.column));
            write_now(&format!("{}{place}: {level}: {message}", path.display()));
        }
        code
    }
}

fn access(problem: impl std::fmt::Display) -> String {
    let uid = rustix::process::geteuid().as_raw();
    format!(
        "{problem}. Checked as UID {uid}. Run the check as the service user before changing owners."
    )
}

fn inspect(path: &Path, options: &Options) -> Result<Report, Error> {
    let mut report = Report::default();
    let (config, locations) = Config::load_for_check(path, |at, message| {
        report.add(Level::Advice, Some(at), message);
    })
    .map_err(|error| -> Error {
        let cause = error.source().and_then(|e| e.downcast_ref::<io::Error>());
        if cause.is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied) {
            access(error).into()
        } else {
            error.into()
        }
    })?;
    server::files(&config, &locations, &mut report, pitu::open_files::raise());
    let (_, problems) = options.folder()?.load(&config, &Certificates::default());
    for problem in &problems {
        let at = problem.location(&locations);
        if problem.permission_denied() {
            report.add(Level::Advice, at, access(problem));
        } else {
            report.add(
                Level::Advice,
                at,
                format!("{problem}. Check the certificate files and expiry."),
            );
        }
    }
    let folders = Folders::open(&config, &Folders::default());
    for problem in folders.problems() {
        let (id, part) = problem.setting();
        let site = locations.sites.get(id);
        let (at, step) = match part {
            Part::Public => (
                site.and_then(|s| s.public),
                "Check the public folder and its permissions.",
            ),
            Part::Storage => (
                site.and_then(|s| s.storage),
                "Check the storage folder and its permissions.",
            ),
            Part::Socket => (
                site.map(|s| s.upstream),
                "Check the PHP-FPM socket path and ownership.",
            ),
        };
        if let Some(reason) = problem.access_problem() {
            report.add(Level::Advice, at, access(reason));
        } else {
            report.add(Level::Error, at, format!("{problem} {step}"));
        }
    }
    server::disk(&config, &locations, &folders, &mut report);
    ports::check(&config, &locations, &mut report);
    super::run(server::applications(
        &config,
        &locations,
        &folders,
        &mut report,
    ))?;
    Ok(report)
}

#[cfg(test)]
mod tests;
