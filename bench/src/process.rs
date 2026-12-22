//! Start a prototype as a child process, the way tests and benchmarks use it.

use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pitu::config::Config;
use rustls::ClientConfig;
use tokio::net::{self, UnixStream};
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep};

use crate::client::{Connection, Target};
use crate::options::Options;
use crate::{Error, control, tls};

const START_LIMIT: Duration = Duration::from_secs(20);
const START_POLL: Duration = Duration::from_micros(500);

/// A free loopback address that no other caller in this process receives.
///
/// The operating system hands out ports above this range to outgoing
/// connections, so asking it for a free port can race with other work. Binding
/// the port to test it can race too: on macOS a child process that starts at
/// the same moment may inherit the listener.
///
/// # Errors
///
/// Returns an error if no port is available.
pub fn free_address() -> io::Result<SocketAddr> {
    const FIRST: u16 = 10_000;
    const COUNT: u32 = 20_000;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..COUNT {
        let offset = NEXT.fetch_add(1, Ordering::Relaxed) + process::id().wrapping_mul(97) % COUNT;
        let port = FIRST + u16::try_from(offset % COUNT).map_err(io::Error::other)?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if TcpStream::connect(address).is_err() {
            return Ok(address);
        }
    }
    Err(io::ErrorKind::AddrNotAvailable.into())
}

/// Wait until something accepts connections.
///
/// # Errors
///
/// Returns an error if the process exits or takes too long.
pub async fn wait_for(address: SocketAddr, child: &mut Child) -> Result<(), Error> {
    let deadline = Instant::now() + START_LIMIT;
    while net::TcpStream::connect(address).await.is_err() {
        if let Some(status) = child.try_wait()? {
            return Err(format!("the process stopped with {status}").into());
        }
        if Instant::now() > deadline {
            return Err(format!("nothing listens on {address}").into());
        }
        sleep(START_POLL).await;
    }
    Ok(())
}

/// Files a prototype needs: its configuration and one certificate per site.
#[derive(Debug)]
pub struct Workspace {
    /// Directory that holds the files.
    pub directory: PathBuf,
    /// Parsed configuration.
    pub config: Config,
    /// Address that servers listen on. Loopback unless changed.
    pub address: IpAddr,
}

impl Workspace {
    /// Write the files into an existing or new directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration is invalid or a file cannot be written.
    pub fn new(directory: &Path, config: &str) -> Result<Self, Error> {
        fs::create_dir_all(directory)?;
        fs::write(directory.join("pitu.toml"), config)?;
        let config = Config::parse(config)?;
        tls::generate(&config, directory)?;
        Ok(Self {
            directory: directory.to_owned(),
            config,
            address: Ipv4Addr::LOCALHOST.into(),
        })
    }

    /// Read files that [`Workspace::new`] wrote, perhaps on another machine.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration is missing or invalid.
    pub fn open(directory: &Path) -> Result<Self, Error> {
        Ok(Self {
            directory: directory.to_owned(),
            config: Config::parse(&fs::read_to_string(directory.join("pitu.toml"))?)?,
            address: Ipv4Addr::LOCALHOST.into(),
        })
    }

    /// Client settings that trust this workspace and offer one protocol.
    ///
    /// # Errors
    ///
    /// Returns an error if a certificate cannot be read.
    pub fn client(&self, protocol: &str) -> Result<Arc<ClientConfig>, Error> {
        tls::client_config(&self.config, &self.directory, protocol.as_bytes())
    }
}

/// A running prototype. Dropping it stops the process.
#[derive(Debug)]
pub struct Prototype {
    /// Address of the TLS listener.
    pub address: SocketAddr,
    /// The process, for measurements.
    pub child: Child,
    control: PathBuf,
}

impl Prototype {
    /// Start a program without waiting for it.
    ///
    /// # Errors
    ///
    /// Returns an error if the program cannot start.
    pub fn spawn(
        program: &Path,
        workspace: &Workspace,
        threads: usize,
        drain: Duration,
    ) -> Result<Self, Error> {
        let control = workspace.directory.join("control.sock");
        if control.exists() {
            fs::remove_file(&control)?;
        }
        let options = Options {
            config: workspace.directory.join("pitu.toml"),
            certificates: workspace.directory.clone(),
            listen: SocketAddr::new(workspace.address, free_address()?.port()),
            control: control.clone(),
            threads,
            drain,
        };
        let child = Command::new(program)
            .args(options.arguments())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            address: options.listen,
            child,
            control,
        })
    }

    /// Start a program and wait for both of its sockets.
    ///
    /// # Errors
    ///
    /// Returns an error if the program does not start serving.
    pub async fn start(
        program: &Path,
        workspace: &Workspace,
        threads: usize,
        drain: Duration,
    ) -> Result<Self, Error> {
        let mut prototype = Self::spawn(program, workspace, threads, drain)?;
        prototype.ready().await?;
        Ok(prototype)
    }

    /// Wait for both sockets.
    ///
    /// # Errors
    ///
    /// Returns an error if the process stops or takes too long.
    pub async fn ready(&mut self) -> Result<(), Error> {
        wait_for(self.address, &mut self.child).await?;
        let deadline = Instant::now() + START_LIMIT;
        while UnixStream::connect(&self.control).await.is_err() {
            if let Some(status) = self.child.try_wait()? {
                return Err(format!("the prototype stopped with {status}").into());
            }
            if Instant::now() > deadline {
                return Err("the control socket does not answer".into());
            }
            sleep(START_POLL).await;
        }
        Ok(())
    }

    /// Ask for a release switch.
    ///
    /// # Errors
    ///
    /// Returns an error if the control socket is unavailable.
    pub async fn switch(&self, host: &str, port: u16) -> io::Result<String> {
        control::switch(&self.control, host, port).await
    }

    /// Connect as a client of `host`.
    ///
    /// # Errors
    ///
    /// Returns an error if the server refuses the connection or server name.
    pub async fn connect(
        &self,
        host: &str,
        client: &Arc<ClientConfig>,
    ) -> Result<Connection, Error> {
        Connection::open(&Target::tls(self.address, host, client)?).await
    }
}
