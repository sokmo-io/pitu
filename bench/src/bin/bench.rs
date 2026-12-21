//! Compare the prototypes, and Caddy if it is installed, on one machine.
//!
//! Run `cargo run --release -p pitu-bench --bin bench -- <scenario> <protocol>`.
//! See `bench/README.md` for the scenarios and what the numbers can support.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::env;
use std::fmt::Write;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command as Tool, Stdio};
use std::sync::Arc;
use std::time::Duration;

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use pitu_bench::Error;
use pitu_bench::app::upstream::MAX_IDLE;
use pitu_bench::backend::Backend;
use pitu_bench::client::{Connection, Target, empty};
use pitu_bench::load::{Plan, Report};
use pitu_bench::process::{Prototype, Workspace, free_address, wait_for};
use rustls::ClientConfig;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

const HOST: &str = "example.com";
const USAGE: &str = "usage: bench <throughput|latency|switch|cold-start|memory> <h1|h2>";

/// The documented server has two CPUs.
const SERVER_THREADS: usize = 2;
const REPEATS: usize = 3;
const WARM_UP: Duration = Duration::from_secs(1);
const PAUSE: Duration = Duration::from_millis(300);
const DRAIN: Duration = Duration::from_secs(5);

const LATENCY_RATE: u32 = 5_000;
const SWITCH_RATE: u32 = 500;
const SWITCHES: usize = 4;
const COLD_STARTS: usize = 20;
const MEMORY_SITES: usize = 20;
const MEMORY_CONNECTIONS: usize = 1_000;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    if let ["backend", port, name] = arguments[..] {
        let listener = TcpListener::bind(("127.0.0.1", port.parse::<u16>()?)).await?;
        return Ok(Backend::new(name, usize::MAX).serve(listener).await?);
    }
    let [scenario, protocol @ ("h1" | "h2")] = arguments[..] else {
        return Err(USAGE.into());
    };

    describe_run(scenario, protocol);
    let bench = Bench::prepare(protocol).await?;
    match scenario {
        "throughput" => bench.throughput().await?,
        "latency" => bench.latency().await?,
        "switch" => bench.switch().await?,
        "cold-start" => bench.cold_start().await?,
        "memory" => bench.memory().await?,
        _ => return Err(USAGE.into()),
    }
    println!("# load average after: {}", load_average());
    fs::remove_dir_all(&bench.workspace.directory)?;
    let failures = bench.failures.get();
    println!("# failed requests in total: {failures}");
    // Failures are what the switch scenario measures. Elsewhere they mean the
    // servers did different amounts of work.
    if failures > 0 && scenario != "switch" {
        println!("# INVALID: do not use these numbers");
        return Err(format!("{failures} requests failed").into());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    /// The application without a proxy, over plain HTTP/1.1.
    Direct,
    Hyper,
    Pingora,
    Caddy,
}

impl Server {
    fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Hyper => "hyper",
            Self::Pingora => "pingora",
            Self::Caddy => "caddy",
        }
    }
}

/// A server under test. Dropping it stops the process.
enum Running {
    Direct(SocketAddr),
    Prototype(Prototype),
    Caddy { address: SocketAddr, child: Child },
}

impl Running {
    fn address(&self) -> SocketAddr {
        match self {
            Self::Direct(address) | Self::Caddy { address, .. } => *address,
            Self::Prototype(prototype) => prototype.address,
        }
    }

    fn process(&self) -> Option<u32> {
        match self {
            Self::Direct(_) => None,
            Self::Prototype(prototype) => prototype.child.id(),
            Self::Caddy { child, .. } => child.id(),
        }
    }

    async fn stop(self) -> Result<(), Error> {
        match self {
            Self::Direct(_) => {}
            Self::Prototype(mut prototype) => prototype.child.kill().await?,
            Self::Caddy { mut child, .. } => child.kill().await?,
        }
        Ok(())
    }
}

/// One measured run against one server.
struct Case {
    report: Report,
    /// The server's CPU time per request in microseconds.
    cpu: f64,
    /// Connections the application accepted. Many more than the concurrent
    /// requests means that the server does not reuse them.
    connections: usize,
}

struct Bench {
    protocol: &'static str,
    workspace: Workspace,
    client: Arc<ClientConfig>,
    /// Two releases of the same application.
    ports: [u16; 2],
    servers: Vec<Server>,
    failures: Cell<usize>,
    _backends: [Child; 2],
}

impl Bench {
    async fn prepare(protocol: &str) -> Result<Self, Error> {
        let mut backends = Vec::new();
        let mut ports = [0; 2];
        for (port, name) in ports.iter_mut().zip(["first", "second"]) {
            let address = free_address()?;
            let mut child = Command::new(env::current_exe()?)
                .args(["backend", &address.port().to_string(), name])
                .kill_on_drop(true)
                .spawn()?;
            wait_for(address, &mut child).await?;
            *port = address.port();
            backends.push(child);
        }

        let mut config = format!("[[sites]]\nhost = '{HOST}'\nport = {}\n", ports[0]);
        for number in 1..MEMORY_SITES {
            write!(
                config,
                "[[sites]]\nhost = 'site-{number}.example.com'\nport = {}\n",
                ports[0]
            )?;
        }
        let directory = env::temp_dir().join(format!("pitu-bench-{}", std::process::id()));
        let workspace = Workspace::new(&directory, &config)?;
        let protocol = if protocol == "h2" { "h2" } else { "http/1.1" };

        let mut servers = vec![Server::Direct, Server::Hyper, Server::Pingora];
        match caddy_version() {
            Some(version) => {
                println!("# caddy: {version}");
                servers.push(Server::Caddy);
            }
            None => println!("# caddy: not installed"),
        }
        Ok(Self {
            client: workspace.client(protocol)?,
            protocol,
            workspace,
            ports,
            servers,
            failures: Cell::new(0),
            _backends: backends.try_into().map_err(|_| "two backends")?,
        })
    }

    fn proxies(&self) -> impl Iterator<Item = Server> {
        self.servers
            .iter()
            .copied()
            .filter(|server| *server != Server::Direct)
    }

    /// Start a process without waiting for it to accept connections.
    fn spawn(&self, server: Server) -> Result<Running, Error> {
        let program = match server {
            Server::Direct => {
                return Ok(Running::Direct(([127, 0, 0, 1], self.ports[0]).into()));
            }
            Server::Caddy => return self.spawn_caddy(),
            Server::Hyper => "pitu-hyper",
            Server::Pingora => "pitu-pingora",
        };
        let program = env::current_exe()?.with_file_name(program);
        Ok(Running::Prototype(Prototype::spawn(
            &program,
            &self.workspace,
            SERVER_THREADS,
            DRAIN,
        )?))
    }

    async fn start(&self, server: Server) -> Result<Running, Error> {
        settle().await;
        let mut running = self.spawn(server)?;
        match &mut running {
            Running::Direct(_) => {}
            Running::Prototype(prototype) => prototype.ready().await?,
            Running::Caddy { address, child } => wait_for(*address, child).await?,
        }
        // The first request may still find a process that has only just bound its port.
        self.first_response(&running).await?;
        Ok(running)
    }

    fn caddyfile(&self) -> PathBuf {
        self.workspace.directory.join("Caddyfile")
    }

    fn write_caddyfile(&self, address: SocketAddr, port: u16) -> Result<(), Error> {
        let directory = self.workspace.directory.display();
        let mut text = format!(
            "{{\n admin unix/{directory}/caddy.sock\n auto_https off\n persist_config off\n \
             skip_install_trust\n servers {{\n  protocols h1 h2\n }}\n}}\n"
        );
        for site in &self.workspace.config.sites {
            let host = &site.host;
            write!(
                text,
                "https://{host}:{} {{\n bind 127.0.0.1\n tls {directory}/{host}.pem {directory}/{host}.key\n \
                 reverse_proxy 127.0.0.1:{port} {{\n  transport http {{\n   \
                 keepalive_idle_conns_per_host {MAX_IDLE}\n  }}\n }}\n}}\n",
                address.port()
            )?;
        }
        Ok(fs::write(self.caddyfile(), text)?)
    }

    fn caddy(&self, action: &str) -> Command {
        let directory = &self.workspace.directory;
        let mut command = Command::new("caddy");
        command
            .args([action, "--adapter", "caddyfile", "--config"])
            .arg(self.caddyfile())
            // Keep this process away from any other Caddy on the machine.
            .env("HOME", directory)
            .env("XDG_CONFIG_HOME", directory)
            .env("XDG_DATA_HOME", directory)
            .env("GOMAXPROCS", SERVER_THREADS.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    fn spawn_caddy(&self) -> Result<Running, Error> {
        let address = free_address()?;
        self.write_caddyfile(address, self.ports[0])?;
        let child = self.caddy("run").spawn()?;
        Ok(Running::Caddy { address, child })
    }

    /// Move the site to `port` the way each server does it.
    async fn change_release(&self, running: &Running, port: u16) -> Result<String, Error> {
        match running {
            Running::Direct(_) => Err("the application cannot switch itself".into()),
            Running::Prototype(prototype) => Ok(prototype.switch(HOST, port).await?),
            Running::Caddy { address, .. } => {
                self.write_caddyfile(*address, port)?;
                let socket = self.workspace.directory.join("caddy.sock");
                let status = self
                    .caddy("reload")
                    .arg("--address")
                    .arg(format!("unix/{}", socket.display()))
                    .status()
                    .await?;
                Ok(format!("reload {status}"))
            }
        }
    }

    fn target(&self, running: &Running) -> Result<Target, Error> {
        match running {
            Running::Direct(address) => Ok(Target::plain(*address)),
            _ => Target::tls(running.address(), HOST, &self.client),
        }
    }

    fn plan(&self, running: &Running) -> Result<Plan, Error> {
        // HTTP/2 clients multiplex, so the same 64 requests share 8 connections.
        let multiplexed = self.protocol == "h2" && !matches!(running, Running::Direct(_));
        let (connections, streams) = if multiplexed { (8, 8) } else { (64, 1) };
        Ok(Plan {
            target: self.target(running)?,
            host: HOST.into(),
            paths: vec!["/".into()],
            connections,
            streams,
            rate: None,
            duration: Duration::from_secs(4),
        })
    }

    async fn warm_up(&self, server: Server, running: &Running) -> Result<(), Error> {
        let plan = Plan {
            duration: WARM_UP,
            ..self.plan(running)?
        };
        self.record_failures(server, &plan.run().await?);
        sleep(PAUSE).await;
        Ok(())
    }

    /// Count failures and print each distinct one.
    fn record_failures(&self, server: Server, report: &Report) {
        self.failures
            .set(self.failures.get() + report.failures.len());
        for failure in report.failures.iter().collect::<BTreeSet<_>>() {
            println!("# {} failed: {failure}", server.name());
        }
    }

    async fn measure(&self, server: Server, running: &Running, plan: &Plan) -> Result<Case, Error> {
        let connections = self.application_connections().await?;
        let cpu = cpu_time(running.process())?;
        let report = plan.run().await?;
        let cpu = cpu_time(running.process())?.saturating_sub(cpu);
        let connections = self.application_connections().await? - connections - self.ports.len();
        self.record_failures(server, &report);
        let requests = u32::try_from(report.requests)?;
        Ok(Case {
            report,
            cpu: cpu.as_secs_f64() * 1e6 / f64::from(requests),
            connections,
        })
    }

    /// Connections that both releases of the application have accepted so far.
    /// Each reading opens one more to each of them.
    async fn application_connections(&self) -> Result<usize, Error> {
        let mut total = 0;
        for port in self.ports {
            let mut connection =
                Connection::open(&Target::plain(([127, 0, 0, 1], port).into())).await?;
            let request = connection
                .request(&Method::GET, HOST, "/connections")
                .body(empty())?;
            let body = connection.send(request).await?.into_body();
            total += std::str::from_utf8(&body.collect().await?.to_bytes())?.parse::<usize>()?;
        }
        Ok(total)
    }

    async fn throughput(&self) -> Result<(), Error> {
        println!(
            "server\trun\treq_per_s\tp50_us\tp99_us\tcpu_us_per_req\tfailed\treconnects\tapp_connections\tload_average"
        );
        let mut summary = Summary::new("req_per_s");
        for run in 1..=REPEATS {
            for &server in &self.servers {
                let running = self.start(server).await?;
                self.warm_up(server, &running).await?;
                let Case {
                    report,
                    cpu,
                    connections,
                } = self
                    .measure(server, &running, &self.plan(&running)?)
                    .await?;
                summary.add(server, report.throughput());
                println!(
                    "{}\t{run}\t{:.0}\t{}\t{}\t{cpu:.1}\t{}\t{}\t{connections}\t{}",
                    server.name(),
                    report.throughput(),
                    report.latency(500).as_micros(),
                    report.latency(990).as_micros(),
                    report.failures.len(),
                    report.reconnects,
                    load_average()
                );
                running.stop().await?;
            }
        }
        summary.print();
        Ok(())
    }

    async fn latency(&self) -> Result<(), Error> {
        println!("# fixed rate: {LATENCY_RATE} req/s");
        println!(
            "server\trun\tachieved\tp50_us\tp99_us\tp999_us\tcpu_us_per_req\tfailed\treconnects\tapp_connections\tload_average"
        );
        let mut p50 = Summary::new("p50_us");
        let mut p99 = Summary::new("p99_us");
        let mut cpu_time = Summary::new("cpu_us_per_req");
        for run in 1..=REPEATS {
            for &server in &self.servers {
                let running = self.start(server).await?;
                self.warm_up(server, &running).await?;
                let plan = Plan {
                    rate: Some(LATENCY_RATE),
                    ..self.plan(&running)?
                };
                let Case {
                    report,
                    cpu,
                    connections,
                } = self.measure(server, &running, &plan).await?;
                p50.add(server, report.latency(500).as_secs_f64() * 1e6);
                p99.add(server, report.latency(990).as_secs_f64() * 1e6);
                cpu_time.add(server, cpu);
                println!(
                    "{}\t{run}\t{:.0}\t{}\t{}\t{}\t{cpu:.1}\t{}\t{}\t{connections}\t{}",
                    server.name(),
                    report.throughput(),
                    report.latency(500).as_micros(),
                    report.latency(990).as_micros(),
                    report.latency(999).as_micros(),
                    report.failures.len(),
                    report.reconnects,
                    load_average()
                );
                running.stop().await?;
            }
        }
        p50.print();
        p99.print();
        cpu_time.print();
        Ok(())
    }

    async fn switch(&self) -> Result<(), Error> {
        println!(
            "# fixed rate: {SWITCH_RATE} req/s, {SWITCHES} switches a run, 1 in 4 takes 100 ms"
        );
        println!(
            "server\trun\trequests\tfailed\treconnects\tfirst\tsecond\tanswers\tslowest_switch_ms\tapp_connections"
        );
        for run in 1..=REPEATS {
            for server in self.proxies() {
                let running = self.start(server).await?;
                let plan = Plan {
                    paths: ["/", "/", "/", "/slow"].map(Into::into).into(),
                    rate: Some(SWITCH_RATE),
                    duration: Duration::from_secs(6),
                    ..self.plan(&running)?
                };
                let interval = plan.duration / u32::try_from(SWITCHES + 1)?;
                let before = self.application_connections().await?;
                let load = tokio::spawn(async move { plan.run().await });
                let mut answers = Vec::new();
                let mut slowest = Duration::ZERO;
                for port in self.ports.into_iter().rev().cycle().take(SWITCHES) {
                    sleep(interval).await;
                    let begin = Instant::now();
                    answers.push(self.change_release(&running, port).await?);
                    slowest = slowest.max(begin.elapsed());
                }
                let report = load.await??;
                let connections = self.application_connections().await? - before - self.ports.len();
                answers.dedup();
                let served = |name| report.releases.get(name).copied().unwrap_or_default();
                println!(
                    "{}\t{run}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{connections}",
                    server.name(),
                    report.requests,
                    report.failures.len(),
                    report.reconnects,
                    served("first"),
                    served("second"),
                    answers.join(", "),
                    slowest.as_millis()
                );
                self.record_failures(server, &report);
                running.stop().await?;
            }
        }
        Ok(())
    }

    /// Wait for a complete 200 response over a new connection.
    async fn first_response(&self, running: &Running) -> Result<(), Error> {
        let target = self.target(running)?;
        let attempt = async || {
            let mut connection = Connection::open(&target).await?;
            let request = connection.request(&Method::GET, HOST, "/").body(empty())?;
            Ok::<_, Error>(connection.send(request).await?.status())
        };
        let attempts = async {
            while !matches!(attempt().await, Ok(StatusCode::OK)) {
                // Tokio's timer rounds up to a millisecond, too coarse here.
                std::thread::sleep(Duration::from_micros(100));
            }
        };
        Ok(timeout(Duration::from_secs(10), attempts).await?)
    }

    async fn cold_start(&self) -> Result<(), Error> {
        println!("# process start to first response, {COLD_STARTS} starts, files already cached");
        println!("server\trun\tms");
        let mut summary = Summary::new("ms");
        for run in 0..=COLD_STARTS {
            for server in self.proxies() {
                let begin = Instant::now();
                let running = self.spawn(server)?;
                self.first_response(&running).await?;
                let elapsed = begin.elapsed().as_secs_f64() * 1e3;
                running.stop().await?;
                // The first start loads the program from disk.
                if run > 0 {
                    summary.add(server, elapsed);
                    println!("{}\t{run}\t{elapsed:.1}", server.name());
                }
            }
        }
        summary.print();
        Ok(())
    }

    async fn memory(&self) -> Result<(), Error> {
        println!(
            "# resident memory in MiB, {MEMORY_SITES} sites, {MEMORY_CONNECTIONS} open connections"
        );
        println!("server\trun\tidle\tconnected\tafter_load");
        let mut connected = Summary::new("connected");
        for run in 1..=REPEATS {
            for server in self.proxies() {
                let running = self.start(server).await?;
                sleep(PAUSE).await;
                let idle = resident_memory(running.process())?;

                let target = self.target(&running)?;
                let mut connections = Vec::new();
                for _ in 0..MEMORY_CONNECTIONS {
                    let mut connection = Connection::open(&target).await?;
                    let request = connection.request(&Method::GET, HOST, "/").body(empty())?;
                    let status = connection.send(request).await?.status();
                    if status != StatusCode::OK {
                        return Err(format!("{} answered {status}", server.name()).into());
                    }
                    connections.push(connection);
                }
                sleep(PAUSE).await;
                let open = resident_memory(running.process())?;
                connected.add(server, open);

                let report = self.plan(&running)?.run().await?;
                self.record_failures(server, &report);
                let loaded = resident_memory(running.process())?;
                println!(
                    "{}\t{run}\t{idle:.1}\t{open:.1}\t{loaded:.1}",
                    server.name()
                );
                drop(connections);
                running.stop().await?;
            }
        }
        connected.print();
        Ok(())
    }
}

/// Median and range of one metric for each server.
struct Summary {
    metric: &'static str,
    values: Vec<(Server, Vec<f64>)>,
}

impl Summary {
    fn new(metric: &'static str) -> Self {
        Self {
            metric,
            values: Vec::new(),
        }
    }

    fn add(&mut self, server: Server, value: f64) {
        match self.values.iter_mut().find(|(name, _)| *name == server) {
            Some((_, values)) => values.push(value),
            None => self.values.push((server, vec![value])),
        }
    }

    fn print(self) {
        for (server, mut values) in self.values {
            values.sort_unstable_by(f64::total_cmp);
            println!(
                "# {} {}: median {:.1}, range {:.1} to {:.1}",
                server.name(),
                self.metric,
                values[values.len() / 2],
                values[0],
                values[values.len() - 1]
            );
        }
    }
}

/// Wait until closed connections have released their ports, so that one case
/// cannot starve the next. The system keeps each port for 30 to 60 seconds.
async fn settle() {
    const ENOUGH: usize = 1_000;
    let deadline = Instant::now() + Duration::from_secs(60);
    while closing_connections() > ENOUGH {
        if Instant::now() > deadline {
            println!(
                "# warning: {} connections in TIME_WAIT",
                closing_connections()
            );
            return;
        }
        sleep(Duration::from_secs(1)).await;
    }
}

fn closing_connections() -> usize {
    output("netstat", &["-an"]).matches("TIME_WAIT").count()
}

/// Print what a reader needs to judge the numbers, without identifying the machine.
fn describe_run(scenario: &str, protocol: &str) {
    println!("# scenario: {scenario} {protocol}, preliminary, one machine over loopback");
    let commit = output("git", &["describe", "--always", "--dirty", "--exclude=*"]);
    println!("# commit: {commit}");
    println!("# system: {}", output("uname", &["-srm"]));
    if cfg!(target_os = "macos") {
        let macos = output("sw_vers", &["-productVersion"]);
        let hardware = output("sysctl", &["-n", "machdep.cpu.brand_string", "hw.ncpu"]);
        println!("# macos: {macos}, {}", hardware.replace('\n', ", cores: "));
    }
    println!("# rustc: {}", output("rustc", &["--version"]));
    let lock = include_str!("../../../Cargo.lock");
    for name in ["hyper", "hyper-util", "pingora-proxy", "rustls", "tokio"] {
        let version = lock
            .split_once(&format!("name = \"{name}\"\nversion = \""))
            .and_then(|(_, rest)| rest.split('"').next());
        println!("# {name}: {}", version.unwrap_or("unknown"));
    }
    println!("# server threads: {SERVER_THREADS}");
    if env::var_os("SSL_CERT_FILE").is_some() {
        println!("# trust store: SSL_CERT_FILE instead of the system certificates");
    }
    println!("# load average before: {}", load_average());
    println!(
        "# connections in TIME_WAIT before: {}",
        closing_connections()
    );
}

fn output(program: &str, arguments: &[&str]) -> String {
    Tool::new(program)
        .args(arguments)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".into(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
}

fn caddy_version() -> Option<String> {
    let version = output("caddy", &["version"]);
    let version = version.split_whitespace().next()?;
    version.starts_with('v').then(|| version.to_owned())
}

fn load_average() -> String {
    let uptime = output("uptime", &[]);
    let average = uptime.rsplit(": ").next().unwrap_or("unknown");
    average.to_owned()
}

fn process_status(process: Option<u32>, field: &str) -> Result<String, Error> {
    let process = process.ok_or("the process has stopped")?.to_string();
    Ok(output("ps", &["-o", &format!("{field}="), "-p", &process]))
}

fn resident_memory(process: Option<u32>) -> Result<f64, Error> {
    Ok(process_status(process, "rss")?.parse::<f64>()? / 1024.0)
}

/// Read `ps` time, which is `[hours:]minutes:seconds`. The direct target has no proxy process.
fn cpu_time(process: Option<u32>) -> Result<Duration, Error> {
    if process.is_none() {
        return Ok(Duration::ZERO);
    }
    let seconds = process_status(process, "time")?
        .split(':')
        .try_fold(0.0, |total, part| {
            part.parse::<f64>().map(|part| total * 60.0 + part)
        })?;
    Ok(Duration::from_secs_f64(seconds))
}
