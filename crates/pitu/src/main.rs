//! The `pitu` command: check a configuration, or serve it for development.

use std::env;
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use pitu::config::{Config, LoadError};
use pitu::cores;
use pitu::live::Live;
use pitu::open_files;
use pitu::server::Server;
use tokio::net::TcpListener;
use tokio::runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::spawn_blocking;

const VERSION: &str = concat!("pitu ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Check a Pitu site configuration, or serve it over plain HTTP for development.

Usage: pitu [OPTIONS]

      --check <config>  Validate a TOML file and exit
      --serve <config> [--listen <address>]
                        Serve the sites over HTTP/1.1. Experimental: it has no
                        TLS, so do not use it in production. --listen replaces
                        the addresses in the file
  -V, --version         Print the version (default)
  -h, --help            Show this help

Examples:
  pitu --check examples/pitu.toml
  pitu --serve examples/pitu.toml --listen 127.0.0.1:8080

While serving, SIGHUP reloads the configuration. SIGTERM and SIGINT stop the
server after open requests finish, or after 30 seconds.

Exit codes: 0 for success, 1 for a file, configuration or network error, 2 for invalid arguments.";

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
        [flag, path] if *flag == "--check" => check(Path::new(path)),
        [flag, path] if *flag == "--serve" => serve(Path::new(path), None),
        [flag, path, listen, address] if *flag == "--serve" && *listen == "--listen" => {
            let Some(address) = address.to_str().and_then(|text| text.parse().ok()) else {
                return invalid_arguments();
            };
            serve(Path::new(path), Some(address))
        }
        _ => return invalid_arguments(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn invalid_arguments() -> ExitCode {
    eprintln!("Invalid arguments.\n\n{HELP}");
    ExitCode::from(2)
}

#[allow(clippy::unnecessary_wraps, reason = "matches the other commands")]
fn print(text: &str) -> Result<(), Error> {
    println!("{text}");
    Ok(())
}

fn check(path: &Path) -> Result<(), Error> {
    Config::load(path)?;
    println!("{}: configuration is valid", path.display());
    Ok(())
}

/// Tell the operator that the default number of connections did not fit.
fn report_lowered(lowered: Option<u32>, open_files: u64) {
    if let Some(connections) = lowered {
        eprintln!("max_connections lowered to {connections}: only {open_files} files may be open");
    }
}

fn serve(path: &Path, address: Option<SocketAddr>) -> Result<(), Error> {
    let open_files = open_files::raise()?;
    let cores = cores::count(open_files);
    let mut config = Config::load(path)?;
    let lowered = config
        .fit_open_files(open_files, cores)
        .map_err(|error| LoadError::config(path, error))?;
    report_lowered(lowered, open_files);
    let addresses = address.map_or_else(|| config.server.http.clone(), |address| vec![address]);
    let live = Arc::new(Live::new(config)?.with_open_files(open_files, cores));
    // Only for signals, reloads and new connections. Requests run on the cores.
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let cut_off = runtime.block_on(async {
        // Before the first message, so that whoever reads it can send signals.
        let hangup = signal(SignalKind::hangup())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut listeners = Vec::with_capacity(addresses.len());
        for address in addresses {
            let listener = TcpListener::bind(address).await;
            listeners.push(listener.map_err(|error| format!("{address}: {error}"))?);
        }
        eprintln!("Experimental server, not for production.");
        for listener in &listeners {
            eprintln!("Listening on http://{}", listener.local_addr()?);
        }

        let reloads = reload(hangup, Arc::clone(&live), path.to_owned(), open_files);
        tokio::spawn(reloads);
        let shutdown = async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            eprintln!("Stopping");
        };
        let cut_off = Server::new(live, cores)
            .serve(listeners, shutdown, DRAIN_LIMIT)
            .await?;
        Ok::<_, Error>(cut_off)
    })?;
    if cut_off > 0 {
        eprintln!("Stopped with {cut_off} connections still open");
    }
    Ok(())
}

/// Load the file again on every signal. A mistake in it changes nothing.
async fn reload(mut hangup: Signal, live: Arc<Live>, path: PathBuf, open_files: u64) {
    while hangup.recv().await.is_some() {
        let live = Arc::clone(&live);
        let file = path.clone();
        match spawn_blocking(move || live.reload(&file)).await {
            Ok(Ok(lowered)) => {
                report_lowered(lowered, open_files);
                eprintln!("{}: reloaded", path.display());
            }
            Ok(Err(error)) => eprintln!("{error}\nKeeping the previous configuration"),
            Err(error) => eprintln!("Reload failed: {error}"),
        }
    }
}
