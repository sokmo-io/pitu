//! The `pitu` command: check a configuration, or serve it for development.

use std::env;
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use pitu::config::Config;
use pitu::live::Live;
use pitu::server;
use tokio::net::TcpListener;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::spawn_blocking;

const VERSION: &str = concat!("pitu ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Check a Pitu site configuration, or serve it over plain HTTP for development.

Usage: pitu [OPTIONS]

      --check <config>  Validate a TOML file and exit
      --serve <config> --listen <address>
                        Serve the sites over HTTP/1.1. Experimental: it has no
                        TLS and few limits, so do not use it in production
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
        [flag, path, listen, address] if *flag == "--serve" && *listen == "--listen" => {
            let Some(address) = address.to_str().and_then(|text| text.parse().ok()) else {
                return invalid_arguments();
            };
            serve(Path::new(path), address)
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

fn serve(path: &Path, address: SocketAddr) -> Result<(), Error> {
    let live = Arc::new(Live::new(Config::load(path)?)?);
    let runtime = tokio::runtime::Runtime::new()?;
    let cut_off = runtime.block_on(async {
        // Before the first message, so that whoever reads it can send signals.
        let hangup = signal(SignalKind::hangup())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let listener = TcpListener::bind(address)
            .await
            .map_err(|error| format!("{address}: {error}"))?;
        eprintln!("Experimental server, not for production.");
        eprintln!("Listening on http://{}", listener.local_addr()?);

        tokio::spawn(reload(hangup, Arc::clone(&live), path.to_owned()));
        let shutdown = async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            eprintln!("Stopping");
        };
        let cut_off = server::serve(listener, live, shutdown, DRAIN_LIMIT).await?;
        Ok::<_, Error>(cut_off)
    })?;
    if cut_off > 0 {
        eprintln!("Stopped with {cut_off} connections still open");
    }
    Ok(())
}

/// Load the file again on every signal. A mistake in it changes nothing.
async fn reload(mut hangup: Signal, live: Arc<Live>, path: PathBuf) {
    while hangup.recv().await.is_some() {
        let live = Arc::clone(&live);
        let file = path.clone();
        match spawn_blocking(move || live.reload(&file)).await {
            Ok(Ok(())) => eprintln!("{}: reloaded", path.display()),
            Ok(Err(error)) => eprintln!("{error}\nKeeping the previous configuration"),
            Err(error) => eprintln!("Reload failed: {error}"),
        }
    }
}
