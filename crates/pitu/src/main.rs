//! The `pitu` command: check, compare or serve configurations.

mod check;
mod notify;
mod plan;

use std::env;
use std::ffi::OsStr;
use std::fmt::Display;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Weak};
use std::time::Duration;

use pitu::acme::Manager;
use pitu::certificates::{self, Folder};
use pitu::config::{Config, ConfigError, LoadError, check_overlap};
use pitu::cores;
use pitu::failures::{Failures, Writer, timed};
use pitu::live::{ConfigFile, Live, Reloaded};
use pitu::open_files;
use pitu::server::{Listeners, Server};
use pitu::uploads::{self, Store};
use tokio::net::{TcpListener, TcpSocket};
use tokio::runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::spawn_blocking;

/// glibc keeps the holes that many clients leave, 120 MiB in one measurement.
/// This one gives them back within seconds.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const VERSION: &str = concat!("pitu ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Check or compare configurations, list certificates or serve sites.

Usage: pitu --check <config> [--server [--json]] [--certificates <folder>]
       pitu certs <config> [--certificates <folder>]
       pitu plan <current> <next> [--json]
       pitu plan <next> --questions <file> [--json]
       pitu --serve <config> [OPTIONS]

      --check <config>  Validate a TOML file, look at the certificates and exit
      --server          Check ports, open files, applications, PHP-FPM, folders and DNS
      certs <config>    List certificates and last errors from disk
      plan <current> <next> [--json]
                        Show what a reload would change, from the two files
      --questions <file>
                        Check the expected routes against the proposed file
      --json            Print the plan or server check as one JSON object
      --serve <config>  Serve the sites. Experimental: do not use it in
                        production
      --certificates <folder>
                        Folder with <site id>.crt and <site id>.key for sites
                        with their own files. The default is
                        /var/lib/pitu/certs
      --uploads <folder>
                        Large bodies for PHP wait here until all of them is
                        there. The default is /var/lib/pitu/uploads
      --listen <address>
                        Serve plain HTTP on this address only
      --listen-https <address>
                        Serve HTTPS on this address only. With --listen or
                        --listen-https, no address in the file is used
  -V, --version         Print the version (default)
  -h, --help            Show this help

Examples:
  pitu --check examples/pitu.toml
  pitu plan pitu.toml next.toml
  pitu --serve examples/pitu.toml --listen 127.0.0.1:8080

While serving, SIGHUP reloads the configuration and the certificates. SIGTERM
and SIGINT stop the server after open requests finish, or after 30 seconds.

Exit codes: 0 for success, 1 for a wrong answer or a file, configuration or
network error, 2 for invalid arguments.";

/// How long a stopping server waits for open requests.
const DRAIN_LIMIT: Duration = Duration::from_secs(30);

type Error = Box<dyn std::error::Error + Send + Sync>;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let args: Vec<_> = args.iter().map(AsRef::<OsStr>::as_ref).collect();
    let result = match args.as_slice() {
        [] => print(VERSION),
        [flag] if *flag == "--version" || *flag == "-V" => print(VERSION),
        [flag] if *flag == "--help" || *flag == "-h" => print(&format!("{VERSION}\n{HELP}")),
        [command, rest @ ..] if *command == "plan" => match plan_files(rest) {
            Ok((files, format)) => match plan::show(files, format) {
                Ok(code) => return code,
                Err(error) => Err(error),
            },
            Err(message) => {
                write_now(&message);
                return ExitCode::from(2);
            }
        },
        [flag, rest @ ..] => match Options::read(flag, rest) {
            Ok((path, options)) if *flag == "--check" => match check::show(path, options) {
                Ok(code) => return code,
                Err(error) => Err(error),
            },
            Ok((path, options)) if *flag == "certs" => certs(path, &options),
            Ok((path, options)) => serve(path, &options),
            Err(message) => {
                write_now(&message);
                return ExitCode::from(2);
            }
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_now(&error.to_string());
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Format {
    Text,
    Json,
}

fn plan_files<'a>(args: &[&'a OsStr]) -> Result<(plan::Files<'a>, Format), String> {
    let usage = || {
        let message = "Try pitu plan current.toml next.toml or pitu plan next.toml --questions questions.toml";
        let flag = match args {
            [_, questions, ..] if *questions == "--questions" => args.get(3),
            [_, flag, ..] if flag.as_encoded_bytes().starts_with(b"-") => Some(flag),
            _ => args.get(2),
        };
        match flag.and_then(|flag| suggestion(option_name(&flag.to_string_lossy()))) {
            Some("--questions") => format!("Did you mean --questions? {message}"),
            Some("--json") => format!("Did you mean --json, as the last argument? {message}"),
            _ => message.to_owned(),
        }
    };
    let (args, format) = match args {
        [rest @ .., flag] if *flag == "--json" => (rest, Format::Json),
        _ => (args, Format::Text),
    };
    let file = |name| value(Some(name), usage).map(Path::new);
    let files = match args {
        [current, next] => plan::Files::Compare {
            current: file(current)?,
            next: file(next)?,
        },
        [next, flag, questions] if *flag == "--questions" => plan::Files::Questions {
            next: file(next)?,
            questions: file(questions)?,
        },
        _ => return Err(usage()),
    };
    Ok((files, format))
}

/// What follows the configuration file. Each option may appear once.
#[derive(Debug, Default)]
struct Options {
    server: Option<Format>,
    certificates: Option<PathBuf>,
    uploads: Option<PathBuf>,
    http: Option<SocketAddr>,
    https: Option<SocketAddr>,
}

impl Options {
    fn read<'a>(flag: &OsStr, arguments: &[&'a OsStr]) -> Result<(&'a Path, Self), String> {
        let Some(command @ ("--check" | "--serve" | "certs")) = flag.to_str() else {
            return Err(unexpected(flag));
        };
        let mut arguments = arguments.iter().copied();
        let path = value(arguments.next(), || {
            format!("{command} needs a configuration file. Try pitu {command} pitu.toml")
        })?;
        let mut options = Self::default();
        let mut json = false;
        while let Some(flag) = arguments.next() {
            let Some(name) = flag.to_str() else {
                return Err(unexpected(flag));
            };
            if name == command {
                return Err(format!("Use {name} only once. Try pitu {name} pitu.toml"));
            }
            if name == "--server" && command == "--check" {
                if options.server.is_some() {
                    return Err(
                        "Use --server only once. Try pitu --check pitu.toml --server".into(),
                    );
                }
                options.server = Some(Format::Text);
                continue;
            }
            if name == "--json" && command == "--check" {
                if json {
                    return Err(
                        "Use --json only once. Try pitu --check pitu.toml --server --json".into(),
                    );
                }
                json = true;
                continue;
            }
            let (what, example) = option_example(name).ok_or_else(|| unexpected(flag))?;
            if command != "--serve" && name != "--certificates" {
                return Err(format!(
                    "{name} only works with --serve. Leave it out, as in pitu {command} pitu.toml"
                ));
            }
            let needed = || format!("{name} needs {what}. Try {name} {example}");
            let value = value(arguments.next(), needed)?;
            let address = || {
                value
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(needed)
            };
            let repeated = match name {
                "--certificates" => options.certificates.replace(value.into()).is_some(),
                "--uploads" => options.uploads.replace(value.into()).is_some(),
                "--listen" => options.http.replace(address()?).is_some(),
                "--listen-https" => options.https.replace(address()?).is_some(),
                _ => return Err(unexpected(flag)),
            };
            if repeated {
                return Err(format!("Use {name} only once. Try {name} {example}"));
            }
        }
        if json {
            if options.server.is_none() {
                return Err(unexpected(OsStr::new("--json")));
            }
            options.server = Some(Format::Json);
        }
        Ok((Path::new(path), options))
    }

    fn listens(&self) -> bool {
        self.http.is_some() || self.https.is_some()
    }

    fn uploads(&self) -> Store {
        let path = self.uploads.as_deref();
        Store::new(path.unwrap_or(Path::new(uploads::FOLDER)).to_owned())
    }

    fn folder(&self) -> Result<Folder, Error> {
        let path = self.certificates.as_deref();
        let path = path.unwrap_or(Path::new(certificates::FOLDER));
        Ok(Folder::new(path.to_owned())?)
    }
}

/// The value of an option. One that starts with a dash is more likely the next option.
fn value(value: Option<&OsStr>, missing: impl Fn() -> String) -> Result<&OsStr, String> {
    match value {
        Some(value) if value.as_encoded_bytes().starts_with(b"-") => Err(format!(
            "{}. Put ./ before a name that starts with a dash",
            missing()
        )),
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(missing()),
    }
}

const OPTIONS: &[(&str, &str, &str)] = &[
    ("--certificates", "a folder", certificates::FOLDER),
    ("--uploads", "a folder", uploads::FOLDER),
    ("--listen", "an IP address and port", "127.0.0.1:8080"),
    ("--listen-https", "an IP address and port", "127.0.0.1:8443"),
];

fn option_example(name: &str) -> Option<(&'static str, &'static str)> {
    OPTIONS
        .iter()
        .find_map(|&(option, what, example)| (option == name).then_some((what, example)))
}

fn long_options() -> impl Iterator<Item = &'static str> {
    [
        "--check",
        "--serve",
        "--help",
        "--version",
        "--server",
        "--json",
        "--questions",
    ]
    .into_iter()
    .chain(OPTIONS.iter().map(|entry| entry.0))
}

// An attached value is invalid syntax, but it is still private.
fn option_name(argument: &str) -> &str {
    match argument.split_once('=') {
        Some((name, _)) if name.starts_with('-') => name,
        _ => argument,
    }
}

fn suggestion(name: &str) -> Option<&'static str> {
    if !name.starts_with('-') || !name.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    long_options().find(|option| pitu_config::one_edit(name.as_bytes(), option.as_bytes()))
}

fn unexpected(flag: &OsStr) -> String {
    let name = flag.to_string_lossy();
    if let Some((what, example)) = option_example(&name) {
        return format!(
            "{name} needs {what} after the file. Try pitu --serve pitu.toml {name} {example}"
        );
    }
    match name.as_ref() {
        "--help" | "-h" | "--version" | "-V" => {
            format!("{name} takes no other arguments. Try pitu {name}")
        }
        "--json" => {
            "Use --json with plan or a server check. Try pitu --check pitu.toml --server --json"
                .into()
        }
        "--questions" => {
            "Use --questions only with plan. Try pitu plan next.toml --questions questions.toml"
                .into()
        }
        "--server" => "Use --server only with --check. Try pitu --check pitu.toml --server".into(),
        "--check" | "--serve" => format!("Use {name} on its own. Try pitu {name} pitu.toml"),
        _ => {
            let name = option_name(&name);
            if long_options().any(|option| option == name) {
                return format!("Unexpected = after {name}. Try pitu --help");
            }
            let mut chars = name.chars();
            let part: String = chars.by_ref().take(80).collect();
            let more = if chars.next().is_some() { "..." } else { "" };
            let hint = suggestion(name)
                .map_or_else(String::new, |option| format!(" Did you mean {option}?"));
            format!("Unexpected argument {part:?}{more}.{hint} Try pitu --help")
        }
    }
}

#[allow(clippy::unnecessary_wraps, reason = "matches the other commands")]
fn print(text: &str) -> Result<(), Error> {
    println!("{text}");
    Ok(())
}

fn certs(path: &Path, options: &Options) -> Result<(), Error> {
    // A configuration diagnostic can quote a value from the file.
    let config = Config::load_for(path, &[]).map_err(
        |_| "Cannot read the configuration. Run pitu --check with the same file to see why",
    )?;
    options.folder()?.report(&config, io::stdout().lock())?;
    Ok(())
}

/// Once serving, only the log thread may wait for whoever reads this.
fn write_now(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

fn report_problems(problems: impl IntoIterator<Item = impl Display>, say: impl Fn(&str)) {
    for problem in problems {
        say(&problem.to_string());
    }
}

fn report_pages(path: &Path, problems: &[ConfigError], say: impl Fn(&str)) {
    report_problems(
        problems.iter().cloned().map(|e| LoadError::config(path, e)),
        say,
    );
}

/// Tell the operator that the default number of connections did not fit.
fn report_lowered(lowered: Option<u32>, open_files: u64, say: impl Fn(&str)) {
    if let Some(connections) = lowered {
        say(&format!(
            "max_connections lowered to {connections}: only {open_files} files may be open"
        ));
    }
}

fn load(
    path: &Path,
    options: &Options,
    open_files: u64,
    cores: usize,
) -> Result<(Live, Vec<SocketAddr>, Vec<SocketAddr>), Error> {
    let (mut config, file, http, https) = if options.listens() {
        let (http, https) = (Vec::from_iter(options.http), Vec::from_iter(options.https));
        check_overlap(&http, &https)?;
        let (config, file) = ConfigFile::load(path, Some(&[&http[..], &https].concat()))?;
        (config, file, http, https)
    } else {
        let (config, file) = ConfigFile::load(path, None)?;
        let (http, https) = (config.server.http.clone(), config.server.https.clone());
        (config, file, http, https)
    };
    let invalid = |error| LoadError::config(path, error);
    let lowered = config.fit_open_files(open_files, cores).map_err(invalid)?;
    report_lowered(lowered, open_files, write_start);
    let live = if https.is_empty() {
        Live::new(config)?
    } else {
        let (live, problems) = Live::with_certificates(config, options.folder()?)?;
        report_problems(&problems, write_start);
        live
    };
    let current = live.current();
    report_problems(current.folders().problems(), write_start);
    report_pages(path, current.page_problems(), write_start);
    let live = live
        .with_config_file(file)
        .with_open_files(open_files, cores);
    Ok((live, http, https))
}

fn write_start(line: &str) {
    write_now(&timed(line));
}

fn status(event: impl Display, sites: usize) -> String {
    let unit = if sites == 1 { "site" } else { "sites" };
    timed(format_args!("{event}, {sites} {unit}"))
}

fn serve(path: &Path, options: &Options) -> Result<(), Error> {
    let open_files = open_files::raise()?;
    let cores = cores::count(open_files);
    let (live, http, https) = load(path, options, open_files, cores)?;
    let invalid = |error| LoadError::config(path, error);
    let uploads = Arc::new(options.uploads());
    // An issuer always asks over plain HTTP first.
    let automatic = !http.is_empty() && !https.is_empty();
    if live.current().config().acme.is_some() && !automatic {
        write_start("No certificate is requested, because that needs both HTTP and HTTPS");
    }
    run(async {
        // Before the first message, so that whoever reads it can send signals.
        let hangup = signal(SignalKind::hangup())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        if let Err(problem) = uploads.prepare_for(live.current().config()).await {
            write_start(&problem.to_string());
        }
        let listeners = Listeners {
            http: bind(http)?,
            https: bind(https)?,
        };
        let open = listeners.http.iter().chain(&listeners.https);
        let open: Vec<_> = open
            .map(TcpListener::local_addr)
            .collect::<Result<_, _>>()?;
        // The system can have chosen the port of a site.
        live.current().config().check_open(&open).map_err(invalid)?;
        let live = Arc::new(live.with_open_addresses(open));
        write_start("Experimental server, not for production.");
        let sites = live.current().config().sites.len();
        for (scheme, listeners) in [("http", &listeners.http), ("https", &listeners.https)] {
            for listener in listeners {
                let address = listener.local_addr()?;
                write_now(&status(
                    format_args!("Listening on {scheme}://{address}"),
                    sites,
                ));
            }
        }

        // From here on, all messages go to one thread. A pipe that nobody reads holds up no
        // reload and no stop, and one that is closed is no reason to stop.
        let writer = Writer::start(write_now)?;
        let log = writer.failures();
        let manager = if automatic {
            let log = Arc::clone(&log);
            let report = move |line: &str| log.say(line);
            Some(Manager::start(Arc::clone(&live), Arc::default(), report)?)
        } else {
            None
        };
        let notify = notify::Service::open(&log);
        let watchdog = notify.as_ref().and_then(notify::Service::watchdog);
        let reloads = reload(
            hangup,
            Arc::clone(&live),
            path.to_owned(),
            open_files,
            Arc::clone(&uploads),
            Arc::clone(&log),
            notify.as_ref().map(Arc::downgrade).unwrap_or_default(),
        );
        let shutdown = async {
            // Server first polls this in the accept loop, after every core has started.
            if let Some(service) = &notify {
                service.ready(&status("started", sites));
            }
            tokio::spawn(reloads);
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            if let Some(service) = notify {
                service.stopping();
            }
            log.say("Stopping");
        };
        let served = Server::new(live, cores)
            .reporting(Arc::clone(&log))
            .watchdog(watchdog)
            .saving(uploads)
            .serve(listeners, shutdown, DRAIN_LIMIT)
            .await;
        // It can still have something to say.
        drop(manager);
        if let Ok(cut_off @ 1..) = served {
            log.say(format!("Stopped with {cut_off} connections still open"));
        }
        writer.finish().await;
        served?;
        Ok(())
    })?
}

/// Run this to its end, and then wait for nothing that it left behind: a reload can hang for as
/// long as the disk with a folder does. Only for signals, reloads and new connections, because
/// requests run on the cores.
fn run<T>(work: impl Future<Output = T>) -> io::Result<T> {
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let done = runtime.block_on(work);
    runtime.shutdown_background();
    Ok(done)
}

/// The new connections that can wait until Pitu takes them. The system lowers this to its own
/// limit, `net.core.somaxconn`, which is 4,096 on Linux. When no more can wait, a visitor
/// waits longer or gets no connection. `TcpListener::bind` has room for only 128.
const WAITING: u32 = 4096;

/// Only inside a runtime, like every socket of tokio.
fn bind(addresses: Vec<SocketAddr>) -> Result<Vec<TcpListener>, Error> {
    let mut listeners = Vec::with_capacity(addresses.len());
    for address in addresses {
        let listener = listen(address);
        listeners.push(listener.map_err(|error| bind_error(address, &error))?);
    }
    Ok(listeners)
}

fn bind_error(address: SocketAddr, error: &io::Error) -> String {
    let advice = match error.kind() {
        io::ErrorKind::AddrInUse => ". Stop the program using this port or choose another port",
        io::ErrorKind::PermissionDenied if address.port() < 1024 => {
            ". Use the Pitu service or choose a port of 1024 or higher"
        }
        io::ErrorKind::PermissionDenied => ". Check that the service may listen on this port",
        _ => "",
    };
    format!("{address}: {error}{advice}")
}

fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    bound(address)?.listen(WAITING)
}

fn bound(address: SocketAddr) -> io::Result<TcpSocket> {
    let socket = match address {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    // A restart can take the port while old connections still end.
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    Ok(socket)
}

/// Load the file again on every signal. A mistake in it changes nothing.
async fn reload(
    mut hangup: Signal,
    live: Arc<Live>,
    path: PathBuf,
    open_files: u64,
    uploads: Arc<Store>,
    log: Arc<Failures>,
    notify: Weak<notify::Service>,
) {
    let say = |line: &str| log.say(timed(line));
    while hangup.recv().await.is_some() {
        if let Some(service) = notify.upgrade() {
            service.reloading();
        }
        let live = Arc::clone(&live);
        let file = path.clone();
        // New connections are accepted on this thread, so it does not wait for the files.
        let reloading = Arc::clone(&live);
        let reloaded = reload_attempt(&live, move || reloading.reload(&file)).await;
        let outcome = match reloaded {
            Ok(Ok(Reloaded { lowered, problems })) => {
                // In the same order as at the start.
                let current = live.current();
                report_lowered(lowered, open_files, say);
                report_problems(&problems, say);
                report_problems(current.folders().problems(), say);
                report_pages(&path, current.page_problems(), say);
                if let Err(problem) = uploads.prepare_for(current.config()).await {
                    log.say(timed(problem));
                }
                let sites = current.config().sites.len();
                log.say(status(format_args!("{}: reloaded", path.display()), sites));
                status("reloaded", sites)
            }
            Ok(Err(error)) => {
                let refusal = notify::refusal(&error);
                log.say(timed(error));
                say("Keeping the previous configuration");
                refusal
            }
            Err(error) => {
                log.say(timed(format_args!("Reload failed: {error}")));
                timed("Reload failed. Check the log.")
            }
        };
        // It is gone once Pitu stops, because nothing may follow that message.
        if let Some(service) = notify.upgrade() {
            service.ready(&outcome);
        }
    }
}

async fn reload_attempt(
    live: &Live,
    work: impl FnOnce() -> Result<Reloaded, LoadError> + Send + 'static,
) -> Result<Result<Reloaded, LoadError>, tokio::task::JoinError> {
    let result = spawn_blocking(work).await;
    live.record_reload(matches!(result, Ok(Ok(_))));
    result
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::channel;
    use std::thread;
    use std::time::UNIX_EPOCH;

    use tokio::sync::oneshot;
    use tokio::time::{resume, sleep};

    use super::*;

    #[test]
    fn changing_an_attached_value_cannot_change_the_diagnostic() {
        use std::os::unix::ffi::OsStrExt;

        for name in long_options().chain(["--chek", "--unknown", "-x"]) {
            let flag = format!("{name}=");
            let expected = unexpected(OsStr::new(&flag));
            for byte in 0..=u8::MAX {
                let mut bytes = flag.as_bytes().to_vec();
                bytes.push(byte);
                assert_eq!(unexpected(OsStr::from_bytes(&bytes)), expected);
            }
        }
    }

    #[test]
    fn any_extra_letter_still_points_to_the_right_option() {
        for option in long_options() {
            for position in 2..=option.len() {
                for letter in 'a'..='z' {
                    let mut typo = option.to_owned();
                    typo.insert(position, letter);
                    assert_eq!(suggestion(&typo), Some(option), "{typo}");
                }
            }
        }
    }

    #[test]
    fn a_port_error_keeps_the_address_and_system_reason_and_suggests_a_next_step() {
        use io::ErrorKind::{AddrInUse, AddrNotAvailable, PermissionDenied};
        let address = "192.0.2.1:80".parse().unwrap();
        for (kind, advice) in [
            (AddrInUse, "choose another port"),
            (PermissionDenied, "1024"),
            (AddrNotAvailable, ""),
        ] {
            let error = io::Error::new(kind, "system reason");
            let line = bind_error(address, &error);
            assert!(line.starts_with("192.0.2.1:80: system reason"), "{line}");
            if advice.is_empty() {
                assert_eq!(line, "192.0.2.1:80: system reason");
            } else {
                assert!(line.contains(advice), "{line}");
            }
        }
    }

    #[test]
    fn start_and_reload_report_the_time_and_site_count() {
        for (event, sites, expected) in [
            ("Listening on http://192.0.2.1:80", 1, "1 site"),
            ("pitu.toml: reloaded", 12, "12 sites"),
        ] {
            let line = status(event, sites);
            let (time, message) = line.split_once(' ').unwrap();
            assert_eq!(time.len(), 20, "{line}");
            assert!(time.ends_with('Z') && time.contains('T'), "{line}");
            assert_eq!(message, format!("{event}, {expected}"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_forgotten_reload_has_one_line_with_the_edit_time_and_command() {
        let path = env::temp_dir().join(format!("pitu-forgotten-{}.toml", std::process::id()));
        let site = |port| format!("[[sites]]\nhost = 'example.com'\nport = {port}\n");
        fs::write(&path, site(8001)).unwrap();
        let options = Options {
            http: Some("192.0.2.1:80".parse().unwrap()),
            ..Options::default()
        };
        let (live, _, _) = load(&path, &options, u64::MAX, 1).unwrap();
        let live = Arc::new(live);
        let (send, lines) = channel();
        let writer = Writer::start(move |line| send.send(line.to_owned()).unwrap()).unwrap();
        let shutdown = async {
            sleep(Duration::from_secs(181)).await;
            fs::write(&path, site(8002)).unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
                .unwrap();
            sleep(Duration::from_secs(300)).await;
            assert_eq!(live.current().config().sites[0].port, Some(8001));
        };
        Server::new(Arc::clone(&live), 1)
            .reporting(writer.failures())
            .serve(Listeners::default(), shutdown, DRAIN_LIMIT)
            .await
            .unwrap();
        resume();
        writer.finish().await;
        fs::remove_file(path).unwrap();
        let lines: Vec<_> = lines.try_iter().collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("1970-01-02T00:00:00Z"), "{lines:?}");
        assert!(lines[0].contains(&format!("kill -HUP {}", std::process::id())));
    }

    #[test]
    fn a_reload_that_hangs_does_not_hold_up_the_stop() {
        let (_open, gate) = channel::<()>();
        let (stopped, stops) = channel();
        thread::spawn(move || {
            let done = run(async {
                let (began, begins) = oneshot::channel();
                spawn_blocking(move || {
                    let _ = began.send(());
                    gate.recv()
                });
                begins.await
            });
            stopped.send(done.unwrap())
        });
        let done = stops.recv_timeout(Duration::from_secs(20));
        assert_eq!(done.expect("the stop waits for the reload"), Ok(()));
    }
}

#[cfg(test)]
mod metrics {
    use super::*;

    #[tokio::test]
    async fn metrics_count_the_reload_result_once_even_if_the_task_fails() {
        let text = "[[sites]]\nhost='example.com'\nport=8001\n";
        let live = Live::new(Config::parse(text).unwrap())
            .unwrap()
            .with_metrics(1);
        let live = Arc::new(live);
        let load = pitu::load::Load::new(1);
        let check = |ok, failed| {
            let totals = live.server_metrics(&load, None).unwrap();
            assert_eq!((totals.reload_success, totals.reload_failure), (ok, failed));
        };
        let file = env::temp_dir().join(format!("reload-count-{}.toml", std::process::id()));
        let warning = format!("[server]\nvisitor_engine='pitu-http'\n{text}public={file:?}\n");
        for (config, warning, ok, failed) in [
            (text, false, 1, 0),
            (warning.as_str(), true, 2, 0),
            ("broken", false, 2, 1),
        ] {
            std::fs::write(&file, config).unwrap();
            let path = file.clone();
            let reloading = Arc::clone(&live);
            let result = reload_attempt(&live, move || reloading.reload(&path))
                .await
                .unwrap();
            assert_eq!(result.is_ok(), failed == 0);
            if result.is_ok() {
                assert_eq!(!live.current().folders().problems().is_empty(), warning);
            }
            check(ok, failed);
        }
        std::fs::remove_file(file).unwrap();
        assert!(
            reload_attempt(&live, || panic!("failed task"))
                .await
                .is_err()
        );
        check(2, 2);
    }
}
