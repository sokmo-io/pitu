//! The ordinary file check and the optional checks on the service host.

mod dns;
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
use pitu_config::{Config, ConfigError, LoadError, Location, Locations, paths};
use serde::Serialize;

use super::{Error, Format, Options, report_pages, report_problems, write_now};

const PERMISSIONS: &str = "Check as the user that runs Pitu, with the same file and folder, \
    for example with sudo -u pitu. If that user has no access either, make it the owner of the files";
const TIME_LIMIT: Duration = Duration::from_secs(10);

pub(super) fn show(path: &Path, options: Options) -> Result<ExitCode, Error> {
    let Some(format) = options.server else {
        let advise = |at: Location, message: &str| {
            write_now(&format!(
                "{}:{}:{}: advice: {message}",
                path.display(),
                at.line,
                at.column
            ));
        };
        let (config, locations) = load(path, |_, at, message| advise(at, message))?;
        acme_names(&config, &locations, None, advise);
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
        report_pages(path, &pitu::config::page_problems(&config), write_now);
        return Ok(ExitCode::SUCCESS);
    };

    let report = match probe(path, options) {
        Ok(report) => report,
        Err(problem) if matches!(format, Format::Text) => return Err(problem.message.into()),
        Err(problem) => Report {
            diagnostics: vec![problem],
        },
    };
    report.write(path, format, &mut io::BufWriter::new(io::stdout().lock()))
}

fn probe(path: &Path, options: Options) -> Result<Report, Diagnostic> {
    // A pipe or a stalled filesystem can block even before the first connection.
    // Only the command thread prints. On timeout it can exit without joining the worker.
    let file = path.to_owned();
    // Leave room to finish the report even if the resolver never answers.
    let dns_deadline = tokio::time::Instant::now() + TIME_LIMIT - Duration::from_secs(1);
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = send.send(inspect(&file, &options, dns_deadline));
        })
        .map_err(Diagnostic::server)?;
    match receive.recv_timeout(TIME_LIMIT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(Diagnostic {
            kind: Kind::Timeout,
            unknown_key: None,
            level: Level::Error,
            at: None,
            message: format!(
                "Server check timed out after {} seconds. Check the input and mounted folders, then try again.",
                TIME_LIMIT.as_secs()
            ),
        }),
        Err(RecvTimeoutError::Disconnected) => Err(Diagnostic::server(
            "Server check stopped before it finished. Run the check again.",
        )),
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Configuration,
    TestIssuer,
    AcmeName,
    VisitorLimit,
    PathBlocked,
    PublicBlocked,
    PublicReadings,
    PublicSpelling,
    DnsMissing,
    DnsAddress,
    DnsUnknown,
    OpenFiles,
    TcpMem,
    Certificate,
    Public,
    Storage,
    StorageLink,
    PhpSocket,
    Listener,
    Application,
    PhpFpm,
    Timeout,
    Server,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    Advice,
    Error,
}

struct Diagnostic {
    kind: Kind,
    level: Level,
    at: Option<Location>,
    message: String,
    unknown_key: Option<String>,
}

impl Diagnostic {
    fn server(error: impl std::fmt::Display) -> Self {
        Self {
            kind: Kind::Server,
            unknown_key: None,
            level: Level::Error,
            at: None,
            message: error.to_string(),
        }
    }

    fn file(error: LoadError) -> Self {
        let cause = error.source();
        let config = cause.and_then(|e| e.downcast_ref::<ConfigError>());
        let denied = cause
            .and_then(|e| e.downcast_ref::<io::Error>())
            .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
        Self {
            kind: Kind::Configuration,
            at: config.and_then(ConfigError::location),
            unknown_key: config
                .and_then(ConfigError::unknown_key_message)
                .map(str::to_owned),
            level: Level::Error,
            message: if denied {
                access(error)
            } else {
                error.to_string()
            },
        }
    }
}

// Text can quote private paths, configuration values and system errors.
impl Serialize for Diagnostic {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Entry<'a> {
            kind: Kind,
            result: &'a Level,
            line: Option<usize>,
            column: Option<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            message: Option<&'a str>,
        }
        Entry {
            kind: self.kind,
            result: &self.level,
            line: self.at.map(|at| at.line),
            column: self.at.map(|at| at.column),
            message: self.unknown_key.as_deref(),
        }
        .serialize(serializer)
    }
}

#[derive(Default)]
struct Report {
    diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn add(&mut self, kind: Kind, level: Level, at: Option<Location>, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            kind,
            level,
            at,
            message: message.into(),
            unknown_key: None,
        });
    }

    fn order(&mut self, format: Format) {
        self.diagnostics.sort_by_key(|item| {
            let later = matches!(format, Format::Text)
                && matches!(item.kind, Kind::DnsAddress | Kind::DnsUnknown);
            (later, item.at.map(|at| (at.line, at.column)))
        });
    }

    fn write(
        mut self,
        path: &Path,
        format: Format,
        out: &mut impl Write,
    ) -> Result<ExitCode, Error> {
        self.order(format);
        let ok = self
            .diagnostics
            .iter()
            .all(|item| item.level != Level::Error);
        match format {
            Format::Text => {
                writeln!(out, "{}: configuration is valid", path.display())?;
                out.flush()?;
                for Diagnostic {
                    level, at, message, ..
                } in self.diagnostics
                {
                    let level = match level {
                        Level::Advice => "advice",
                        Level::Error => "error",
                    };
                    let place =
                        at.map_or_else(String::new, |at| format!(":{}:{}", at.line, at.column));
                    write_now(&format!("{}{place}: {level}: {message}", path.display()));
                }
            }
            Format::Json => {
                #[derive(Serialize)]
                struct Output<'a> {
                    version: u32,
                    ok: bool,
                    diagnostics: &'a [Diagnostic],
                }
                let output = Output {
                    version: 1,
                    ok,
                    diagnostics: &self.diagnostics,
                };
                serde_json::to_writer(&mut *out, &output)?;
                writeln!(out)?;
                out.flush()?;
            }
        }
        Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

fn load(
    path: &Path,
    mut advise: impl FnMut(Kind, Location, &str),
) -> Result<(Config, Locations), LoadError> {
    let (config, locations) =
        Config::load_for_check(path, |at, message| advise(Kind::TestIssuer, at, message))?;
    locations.advise_visitor_limits(&config.server, |at, message| {
        advise(Kind::VisitorLimit, at, message);
    });
    for site in &config.sites {
        let Some(at) = locations.sites.get(site.id().as_ref()) else {
            continue;
        };
        at.advise_blocked_paths(site, |at, message| {
            advise(Kind::PathBlocked, at, message);
        });
        for (rule, &position) in site.paths.iter().zip(&at.path_public) {
            let Some(position) = position else { continue };
            let raw = rule.path().as_bytes();
            let Some(readings) = paths::readings(raw) else {
                continue;
            };
            // Both end the request before any access rule can apply.
            let refused = if site.blocks(&readings) {
                Some(
                    "A block covers this path or another reading of it, so Pitu answers 404 even with public = true. \
                     Choose a path outside the block.",
                )
            } else if site.is_sensitive(raw, readings.first().map(AsRef::as_ref)) {
                Some(
                    "This path or another reading of it is a sensitive path, so Pitu answers 404 even with public = true. \
                     Choose another path.",
                )
            } else {
                None
            };
            if let Some(message) = refused {
                advise(Kind::PublicBlocked, position, message);
                continue;
            }
            if !can_spell(raw) {
                advise(
                    Kind::PublicSpelling,
                    position,
                    "A browser sends this path with percent signs, as in %20 for a space, so public = true has no effect. \
                     Use a short path such as /up.",
                );
                continue;
            }
            let restricted = site.access.is_some()
                || (site.paths.iter())
                    .any(|rule| rule.access().is_some() && rule.matches_any(&readings));
            let other = readings.iter().find(|path| path.as_ref() != raw);
            // Without an access rule the exception has nothing to lift.
            if let Some(other) = other.filter(|_| restricted) {
                let other = String::from_utf8_lossy(other);
                advise(
                    Kind::PublicReadings,
                    position,
                    &format!(
                        "Pitu also reads this path as {other:?}, so the access rules still apply despite public = true. \
                         Choose a path with only one reading."
                    ),
                );
            }
        }
    }
    Ok((config, locations))
}

fn can_spell(path: &[u8]) -> bool {
    // Browsers escape UTF-8 even though Pitu accepts it raw. For ASCII, some
    // clients send punctuation unchanged, so use the request parser's rules.
    path.is_ascii() && http::uri::PathAndQuery::try_from(path).is_ok()
}

fn acme_names<'a>(
    config: &'a Config,
    locations: &Locations,
    folder: Option<&certificates::Folder>,
    mut advise: impl FnMut(Location, &str),
) -> Vec<(&'a str, Location)> {
    let mut names = Vec::new();
    if config.acme.is_none() {
        return names;
    }
    for site in &config.sites {
        let id = site.id();
        if folder.is_some_and(|folder| folder.provides(&id)) {
            continue;
        }
        let Some(at) = locations.sites.get(id.as_ref()) else {
            continue;
        };
        let positions = std::iter::once(at.host).chain(at.other_names.iter().copied());
        for (name, position) in site.names().zip(positions) {
            if unavailable(name) {
                advise(
                    position,
                    &format!(
                        "Pitu cannot get a public certificate for {name}. Use a public name you control."
                    ),
                );
            } else if folder.is_some() {
                names.push((name, position));
            }
        }
    }
    names
}

fn unavailable(name: &str) -> bool {
    if !name.contains('.') || certificates::server_name(name).is_none() {
        return true;
    }
    let name = name.to_ascii_lowercase();
    // RFC 5890 reserves two hyphens in this place, and only `xn--` has a meaning.
    let reserved = |label: &str| label.get(2..4) == Some("--") && !label.starts_with("xn");
    if name.split('.').any(reserved) {
        return true;
    }
    // RFC 6761, RFC 6762, RFC 8375, RFC 9476 and ICANN resolution 2024.07.29.06. The rules for
    // public issuers leave out the names of addresses.
    // A public suffix alone does not tell us who can prove control of a name.
    [
        "alt",
        "in-addr.arpa",
        "ip6.arpa",
        "test",
        "local",
        "internal",
        "example",
        "invalid",
        "localhost",
        "example.com",
        "example.net",
        "example.org",
        "home.arpa",
    ]
    .iter()
    .any(|suffix| {
        name == *suffix
            || name
                .strip_suffix(suffix)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn access(problem: impl std::fmt::Display) -> String {
    let uid = rustix::process::geteuid().as_raw();
    format!(
        "{problem}. Checked as UID {uid}. Run the check as the service user before changing owners."
    )
}

fn inspect(
    path: &Path,
    options: &Options,
    dns_deadline: tokio::time::Instant,
) -> Result<Report, Diagnostic> {
    let mut report = Report::default();
    let (config, locations) = load(path, |kind, at, message| {
        report.add(kind, Level::Advice, Some(at), message);
    })
    .map_err(Diagnostic::file)?;
    pitu::config::check_pages(&config).map_err(|e| Diagnostic::file(LoadError::config(path, e)))?;
    server::files(&config, &locations, &mut report, pitu::open_files::raise());
    if cfg!(target_os = "linux") {
        server::tcp_memory(
            &mut report,
            std::fs::File::open("/proc/sys/net/ipv4/tcp_mem"),
            rustix::param::page_size(),
        );
    }
    let folder = options.folder().map_err(Diagnostic::server)?;
    let names = acme_names(&config, &locations, Some(&folder), |at, message| {
        report.add(Kind::AcmeName, Level::Advice, Some(at), message);
    });
    let (_, problems) = folder.load(&config, &Certificates::default());
    for problem in &problems {
        let at = problem.location(&locations);
        if problem.permission_denied() {
            report.add(Kind::Certificate, Level::Advice, at, access(problem));
        } else {
            report.add(
                Kind::Certificate,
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
        let (kind, at, step) = match part {
            Part::Public => (
                Kind::Public,
                site.and_then(|s| s.public),
                "Check the public folder and its permissions.",
            ),
            Part::Storage => (
                Kind::Storage,
                site.and_then(|s| s.storage),
                "Check the storage folder and its permissions.",
            ),
            Part::Socket => (
                Kind::PhpSocket,
                site.map(|s| s.upstream),
                "Check the PHP-FPM socket path and ownership.",
            ),
        };
        if let Some(reason) = problem.access_problem() {
            report.add(kind, Level::Advice, at, access(reason));
        } else {
            report.add(kind, Level::Error, at, format!("{problem} {step}"));
        }
    }
    server::disk(&config, &locations, &folders, &mut report);
    ports::check(&config, &locations, &mut report);
    super::run(async {
        server::applications(&config, &locations, &folders, &mut report).await;
        dns::check(
            names,
            options.server.unwrap_or(Format::Text),
            &mut report,
            dns_deadline,
            dns::lookup,
            |ip| crate::bound((ip, 0).into()).map(drop),
        )
        .await;
    })
    .map_err(Diagnostic::server)?;
    Ok(report)
}

#[cfg(test)]
mod tests;
