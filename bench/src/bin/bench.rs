//! Compare the prototypes with nginx and Caddy, on one machine or on two.
//!
//! Run `cargo run --release -p pitu-bench --bin bench -- <scenario> <protocol>`.
//! See `bench/README.md` for the scenarios and what the numbers can support.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::env;
use std::fmt::Write;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command as Tool, Stdio};
use std::sync::Arc;
use std::time::Duration;

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use pitu_bench::Error;
use pitu_bench::backend::{Backend, RELEASE};
use pitu_bench::client::{Connection, Target, empty};
use pitu_bench::load::{Plan, Report};
use pitu_bench::machine::{Memory, Snapshot, Usage, cpu_time, memory, output};
use pitu_bench::process::{Prototype, Workspace, free_address, wait_for};
use pitu_bench::remote::{Remote, decode_plan, encode_report};
use pitu_bench::servers::Setup;
use pitu_bench::tls::forgetful;
use rustls::ClientConfig;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

const USAGE: &str = "usage: bench <throughput|latency|handshakes|connections|sites|switch|cold-start|memory|cross-check> <h1|h2> \
     [--listen <address>] [--load-from <user@host>] [--warm-up <seconds>] [--duration <seconds>] \
     [--servers <name,name>]";

/// The site that changes its release. Its first release has the same name.
const HOST: &str = "example.com";
const CANDIDATE: &str = "candidate";

/// The documented server has two CPUs.
const SERVER_THREADS: usize = 2;
const REPEATS: usize = 3;
const PAUSE: Duration = Duration::from_millis(300);
const DRAIN: Duration = Duration::from_secs(5);

const CONCURRENT: u32 = 64;
const LATENCY_RATE: u32 = 5_000;
const SWITCH_RATE: u32 = 500;
const SWITCHES: usize = 4;
const COLD_STARTS: usize = 20;
const SITES: usize = 20;
const MANY_CONNECTIONS: u32 = 1_000;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["backend", address, ref releases @ ..] => serve_backends(address.parse()?, releases).await,
        ["load", ref plan @ ..] => {
            let report = decode_plan(plan, Path::new("."))?.run().await?;
            print!("{}", encode_report(&report)?);
            Ok(())
        }
        [scenario, protocol @ ("h1" | "h2"), ref options @ ..] => {
            compare(scenario, protocol, Settings::parse(options)?).await
        }
        _ => Err(USAGE.into()),
    }
}

/// Serve one release for each `port=name`.
async fn serve_backends(address: IpAddr, releases: &[&str]) -> Result<(), Error> {
    let mut tasks = tokio::task::JoinSet::new();
    for release in releases {
        let (port, name) = release.split_once('=').ok_or("expected port=name")?;
        let listener = TcpListener::bind((address, port.parse::<u16>()?)).await?;
        tasks.spawn(Backend::new(name, usize::MAX).serve(listener));
    }
    while let Some(stopped) = tasks.join_next().await {
        stopped??;
    }
    Ok(())
}

struct Settings {
    /// Where servers listen, so that another machine can reach them.
    listen: IpAddr,
    /// The machine that sends requests, if it is not this one.
    remote: Option<Remote>,
    warm_up: Duration,
    duration: Duration,
    servers: Vec<Server>,
}

impl Settings {
    fn parse(options: &[&str]) -> Result<Self, Error> {
        let mut settings = Self {
            listen: Ipv4Addr::LOCALHOST.into(),
            remote: None,
            warm_up: Duration::from_secs(1),
            duration: Duration::from_secs(4),
            servers: Server::ALL.to_vec(),
        };
        for option in options.chunks(2) {
            let [name, value] = option else {
                return Err(USAGE.into());
            };
            match *name {
                "--listen" => settings.listen = value.parse()?,
                "--load-from" => settings.remote = Some(Remote((*value).to_owned())),
                "--warm-up" => settings.warm_up = Duration::from_secs(value.parse()?),
                "--duration" => settings.duration = Duration::from_secs(value.parse()?),
                "--servers" => {
                    let known = |name| {
                        let server = Server::ALL.into_iter().find(|server| server.name() == name);
                        server.ok_or_else(|| format!("unknown server {name}"))
                    };
                    settings.servers = value.split(',').map(known).collect::<Result<_, _>>()?;
                }
                _ => return Err(USAGE.into()),
            }
        }
        Ok(settings)
    }
}

async fn compare(scenario: &str, protocol: &str, settings: Settings) -> Result<(), Error> {
    describe_run(scenario, protocol, &settings);
    let bench = Bench::prepare(protocol, settings).await?;
    let result = bench.scenario(scenario).await;
    println!("# load average after: {}", load_average());
    fs::remove_dir_all(&bench.workspace.directory)?;
    result?;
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
    Nginx,
    Caddy,
}

impl Server {
    const ALL: [Self; 5] = [
        Self::Direct,
        Self::Hyper,
        Self::Pingora,
        Self::Nginx,
        Self::Caddy,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Hyper => "hyper",
            Self::Pingora => "pingora",
            Self::Nginx => "nginx",
            Self::Caddy => "caddy",
        }
    }

    /// Version of an installed server. The prototypes are always there.
    fn version(self) -> Option<String> {
        match self {
            Self::Direct | Self::Hyper | Self::Pingora => Some("this commit".into()),
            Self::Nginx => {
                // nginx prints its version to the error stream.
                let output = Tool::new("nginx").arg("-V").output().ok()?;
                let text = String::from_utf8_lossy(&output.stderr).into_owned();
                let lines = text.lines().filter_map(|line| {
                    line.strip_prefix("nginx version: ")
                        .or(line.starts_with("built with").then_some(line))
                });
                Some(lines.collect::<Vec<_>>().join(", "))
            }
            Self::Caddy => {
                let version = output("caddy", &["version"]);
                let version = version.split_whitespace().next()?;
                version.starts_with('v').then(|| version.to_owned())
            }
        }
    }
}

/// nginx with its workers.
struct Nginx {
    address: SocketAddr,
    child: Child,
    directory: PathBuf,
}

impl Nginx {
    fn command(directory: &Path) -> Tool {
        let mut command = Tool::new("nginx");
        command
            .arg("-p")
            .arg(directory)
            .arg("-c")
            .arg(directory.join("nginx.conf"))
            .arg("-e")
            .arg(directory.join("nginx-error.log"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn signal(&self, name: &str) -> std::io::Result<std::process::ExitStatus> {
        Self::command(&self.directory).args(["-s", name]).status()
    }
}

impl Drop for Nginx {
    /// Killing the main process would leave its workers behind.
    fn drop(&mut self) {
        let _ = self.signal("stop");
    }
}

/// A server under test. Dropping it stops the process.
enum Running {
    Direct(SocketAddr),
    Prototype(Prototype),
    Nginx(Nginx),
    Caddy { address: SocketAddr, child: Child },
}

impl Running {
    fn address(&self) -> SocketAddr {
        match self {
            Self::Direct(address) | Self::Caddy { address, .. } => *address,
            Self::Prototype(prototype) => prototype.address,
            Self::Nginx(nginx) => nginx.address,
        }
    }

    fn process(&self) -> Option<u32> {
        match self {
            Self::Direct(_) => None,
            Self::Prototype(prototype) => prototype.child.id(),
            Self::Nginx(nginx) => nginx.child.id(),
            Self::Caddy { child, .. } => child.id(),
        }
    }

    fn cpu_time(&self) -> Result<Duration, Error> {
        self.process().map_or(Ok(Duration::ZERO), cpu_time)
    }

    fn memory(&self) -> Result<Memory, Error> {
        self.process().map_or(Ok(Memory::default()), memory)
    }

    async fn stop(self) -> Result<(), Error> {
        match self {
            Self::Direct(_) => {}
            Self::Prototype(mut prototype) => prototype.child.kill().await?,
            Self::Nginx(mut nginx) => {
                nginx.signal("stop")?;
                nginx.child.wait().await?;
            }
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
    /// The most memory the server used, read once a second.
    memory: Memory,
    /// Connections the application accepted. Many more than the concurrent
    /// requests means that the server does not reuse them.
    connections: usize,
    /// How busy this machine was.
    machine: Option<Usage>,
}

struct Bench {
    protocol: &'static str,
    settings: Settings,
    workspace: Workspace,
    client: Arc<ClientConfig>,
    /// One port for each site and a last one for the candidate release.
    ports: Vec<u16>,
    servers: Vec<Server>,
    failures: Cell<usize>,
    _backend: Child,
}

impl Bench {
    async fn prepare(protocol: &str, settings: Settings) -> Result<Self, Error> {
        let mut names = vec![HOST.to_owned()];
        names.extend((1..SITES).map(|number| format!("site-{number}.example.com")));
        let mut ports = Vec::new();
        let mut config = String::new();
        for name in &names {
            let port = free_address()?.port();
            writeln!(config, "[[sites]]\nhost = '{name}'\nport = {port}")?;
            ports.push(port);
        }
        names.push(CANDIDATE.into());
        ports.push(free_address()?.port());

        // A proxy always calls loopback. The direct case needs the other address.
        let address: IpAddr = if settings.remote.is_some() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        let releases = ports.iter().zip(&names);
        let mut backend = Command::new(env::current_exe()?)
            .args(["backend", &address.to_string()])
            .args(releases.map(|(port, name)| format!("{port}={name}")))
            .kill_on_drop(true)
            .spawn()?;
        for port in &ports {
            wait_for((Ipv4Addr::LOCALHOST, *port).into(), &mut backend).await?;
        }

        let directory = env::temp_dir().join(format!("pitu-bench-{}", std::process::id()));
        let mut workspace = Workspace::new(&directory, &config)?;
        workspace.address = settings.listen;
        if let Some(remote) = &settings.remote {
            remote.prepare(&workspace).await?;
        }

        let mut servers = Vec::new();
        for &server in &settings.servers {
            let version = server.version();
            println!(
                "# {}: {}",
                server.name(),
                version.as_deref().unwrap_or("not installed")
            );
            if version.is_some() {
                servers.push(server);
            }
        }
        let protocol = if protocol == "h2" { "h2" } else { "http/1.1" };
        Ok(Self {
            client: workspace.client(protocol)?,
            protocol,
            settings,
            workspace,
            ports,
            servers,
            failures: Cell::new(0),
            _backend: backend,
        })
    }

    async fn scenario(&self, name: &str) -> Result<(), Error> {
        let direct = self.protocol == "http/1.1";
        match name {
            "throughput" => self.measure_all(direct, |_| {}).await,
            "latency" => {
                println!("# fixed rate: {LATENCY_RATE} req/s");
                self.measure_all(direct, |plan| plan.rate = Some(LATENCY_RATE))
                    .await
            }
            "handshakes" => {
                println!("# a new connection with a full handshake for every request");
                self.measure_all(false, |plan| {
                    plan.fresh = true;
                    (plan.connections, plan.streams) = (CONCURRENT, 1);
                })
                .await
            }
            "connections" => {
                println!("# fixed rate: {LATENCY_RATE} req/s over {MANY_CONNECTIONS} connections");
                self.measure_all(false, |plan| {
                    plan.rate = Some(LATENCY_RATE);
                    (plan.connections, plan.streams) = (MANY_CONNECTIONS, 1);
                })
                .await
            }
            "sites" => {
                println!(
                    "# fixed rate: {LATENCY_RATE} req/s, connections spread over {SITES} sites"
                );
                println!("# an answer from another site counts as a failed request");
                self.measure_all(false, |plan| {
                    plan.rate = Some(LATENCY_RATE);
                    plan.named = true;
                    (plan.connections, plan.streams) = (CONCURRENT, 1);
                    let sites = &self.workspace.config.sites;
                    plan.hosts = sites.iter().map(|site| site.host.clone()).collect();
                })
                .await
            }
            "switch" => self.switch().await,
            "cold-start" => self.cold_start().await,
            "memory" => self.memory().await,
            "cross-check" => self.cross_check().await,
            _ => Err(USAGE.into()),
        }
    }

    fn proxies(&self) -> impl Iterator<Item = Server> {
        self.servers
            .iter()
            .copied()
            .filter(|server| *server != Server::Direct)
    }

    /// Start a process without waiting for it to accept connections.
    fn spawn(&self, server: Server) -> Result<Running, Error> {
        let directory = &self.workspace.directory;
        let address = SocketAddr::new(self.settings.listen, free_address()?.port());
        let program = match server {
            Server::Direct => {
                let address = SocketAddr::new(self.settings.listen, self.ports[0]);
                return Ok(Running::Direct(address));
            }
            Server::Nginx => {
                self.configure(server, address, self.ports[0])?;
                let child = Command::from(Nginx::command(directory)).spawn()?;
                return Ok(Running::Nginx(Nginx {
                    address,
                    child,
                    directory: directory.clone(),
                }));
            }
            Server::Caddy => {
                self.configure(server, address, self.ports[0])?;
                let child = self.caddy("run").spawn()?;
                return Ok(Running::Caddy { address, child });
            }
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
            Running::Nginx(Nginx { address, child, .. }) | Running::Caddy { address, child } => {
                wait_for(*address, child).await?;
            }
        }
        // The first request may still find a process that has only just bound its port.
        self.first_response(&running).await?;
        Ok(running)
    }

    /// Write the configuration of nginx or Caddy with the first site on `active`.
    fn configure(&self, server: Server, listen: SocketAddr, active: u16) -> Result<(), Error> {
        let setup = Setup {
            sites: &self.workspace.config,
            directory: &self.workspace.directory,
            listen,
            threads: SERVER_THREADS,
            active,
        };
        let (name, text) = match server {
            Server::Nginx => ("nginx.conf", setup.nginx()),
            Server::Caddy => ("Caddyfile", setup.caddy()),
            _ => return Err("only nginx and Caddy have a configuration file".into()),
        };
        Ok(fs::write(self.workspace.directory.join(name), text)?)
    }

    fn caddy(&self, action: &str) -> Command {
        let directory = &self.workspace.directory;
        let mut command = Command::new("caddy");
        command
            .args([action, "--adapter", "caddyfile", "--config"])
            .arg(directory.join("Caddyfile"))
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

    /// Move the first site to `port` the way each server does it.
    async fn change_release(&self, running: &Running, port: u16) -> Result<String, Error> {
        match running {
            Running::Direct(_) => Err("the application cannot switch itself".into()),
            Running::Prototype(prototype) => Ok(prototype.switch(HOST, port).await?),
            Running::Nginx(nginx) => {
                self.configure(Server::Nginx, nginx.address, port)?;
                Ok(format!("reload {}", nginx.signal("reload")?))
            }
            Running::Caddy { address, .. } => {
                self.configure(Server::Caddy, *address, port)?;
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

    fn plan(&self, running: &Running) -> Plan {
        // HTTP/2 clients multiplex, so the same 64 requests share 8 connections.
        let direct = matches!(running, Running::Direct(_));
        let (connections, streams) = if self.protocol == "h2" && !direct {
            (CONCURRENT / 8, 8)
        } else {
            (CONCURRENT, 1)
        };
        Plan {
            address: running.address(),
            tls: (!direct).then(|| Arc::clone(&self.client)),
            hosts: vec![HOST.into()],
            paths: vec!["/".into()],
            connections,
            streams,
            rate: None,
            duration: self.settings.duration,
            fresh: false,
            named: false,
        }
    }

    /// Count failures and print each distinct one.
    fn record_failures(&self, server: Server, report: &Report) {
        self.failures
            .set(self.failures.get() + report.failures.len());
        for failure in report.failures.iter().collect::<BTreeSet<_>>() {
            println!("# {} failed: {failure}", server.name());
        }
    }

    /// Warm up, then run the plan and watch the server.
    async fn measure(&self, server: Server, running: &Running, plan: &Plan) -> Result<Case, Error> {
        let warm_up = Plan {
            duration: self.settings.warm_up,
            ..plan.clone()
        };
        self.record_failures(
            server,
            &generate(self.settings.remote.as_ref(), &warm_up).await?,
        );
        sleep(PAUSE).await;

        let connections = self.application_connections().await?;
        let cpu = running.cpu_time()?;
        let before = Snapshot::now();
        let mut memory = Memory::default();
        let mut load = Box::pin(generate(self.settings.remote.as_ref(), plan));
        let report = loop {
            tokio::select! {
                report = &mut load => break report?,
                () = sleep(Duration::from_secs(1)) => {
                    let now = running.memory()?;
                    if now.resident > memory.resident {
                        memory = now;
                    }
                }
            }
        };
        let machine = Snapshot::now()
            .zip(before)
            .map(|(now, before)| now.since(before));
        let cpu = running.cpu_time()?.saturating_sub(cpu);
        let connections = self.application_connections().await? - connections - self.ports.len();
        self.record_failures(server, &report);
        let requests = u32::try_from(report.requests)?;
        Ok(Case {
            report,
            cpu: cpu.as_secs_f64() * 1e6 / f64::from(requests),
            memory,
            connections,
            machine,
        })
    }

    /// Connections that all releases have accepted so far. Each reading opens
    /// one more to each of them.
    async fn application_connections(&self) -> Result<usize, Error> {
        let mut total = 0;
        for port in &self.ports {
            let address = (Ipv4Addr::LOCALHOST, *port).into();
            let mut connection = Connection::open(&Target::plain(address)).await?;
            let request = connection
                .request(&Method::GET, HOST, "/connections")
                .body(empty())?;
            let body = connection.send(request).await?.into_body();
            total += std::str::from_utf8(&body.collect().await?.to_bytes())?.parse::<usize>()?;
        }
        Ok(total)
    }

    /// Run one kind of load against every server in turn, three times.
    async fn measure_all(&self, direct: bool, adjust: impl Fn(&mut Plan)) -> Result<(), Error> {
        println!(
            "server\trun\treq_per_s\tp50_us\tp99_us\tp999_us\tcpu_us_per_req\trss_mib\tpss_mib\t\
             failed\treconnects\tapp_connections\tserver_busy_pct\tserver_steal_pct\t\
             generator_busy_pct\tgenerator_steal_pct"
        );
        let mut summaries = [
            Summary::new("req_per_s"),
            Summary::new("p50_us"),
            Summary::new("p99_us"),
            Summary::new("p999_us"),
            Summary::new("cpu_us_per_req"),
            Summary::new("rss_mib"),
        ];
        for run in 1..=REPEATS {
            for &server in &self.servers {
                if server == Server::Direct && !direct {
                    continue;
                }
                let running = self.start(server).await?;
                if run == 1 && server != Server::Direct {
                    let client = forgetful(&self.client);
                    let target = Target::tls(running.address(), HOST, &client)?;
                    let connection = Connection::open(&target).await?;
                    if let Some((version, cipher, group)) = connection.negotiated {
                        println!(
                            "# {} negotiates {version:?}, {cipher:?}, {group:?}",
                            server.name()
                        );
                    }
                }
                let mut plan = self.plan(&running);
                adjust(&mut plan);
                let case = self.measure(server, &running, &plan).await?;
                running.stop().await?;

                let microseconds = |permille| case.report.latency(permille).as_secs_f64() * 1e6;
                let values = [
                    case.report.throughput(),
                    microseconds(500),
                    microseconds(990),
                    microseconds(999),
                    case.cpu,
                    case.memory.resident,
                ];
                for (summary, value) in summaries.iter_mut().zip(values) {
                    summary.add(server, value);
                }
                let [rate, p50, p99, p999, cpu, resident] = values;
                println!(
                    "{}\t{run}\t{rate:.0}\t{p50:.0}\t{p99:.0}\t{p999:.0}\t{cpu:.1}\t{resident:.1}\t\
                     {}\t{}\t{}\t{}\t{}\t{}",
                    server.name(),
                    optional(case.memory.proportional),
                    case.report.failures.len(),
                    case.report.reconnects,
                    case.connections,
                    usage(case.machine),
                    usage(case.report.generator),
                );
            }
        }
        summaries.into_iter().for_each(Summary::print);
        Ok(())
    }

    async fn switch(&self) -> Result<(), Error> {
        println!(
            "# fixed rate: {SWITCH_RATE} req/s, {SWITCHES} switches a run, 1 in 4 takes 100 ms"
        );
        println!("# command: until the switch or reload command ends");
        println!("# effective: until a new connection reaches the other release");
        println!(
            "server\trun\trequests\tfailed\treconnects\tfirst\tsecond\tanswers\t\
             slowest_command_ms\tslowest_effective_ms\tapp_connections"
        );
        for run in 1..=REPEATS {
            for server in self.proxies() {
                let running = self.start(server).await?;
                let plan = Plan {
                    paths: ["/", "/", "/", "/slow"].map(Into::into).into(),
                    rate: Some(SWITCH_RATE),
                    duration: self.settings.duration.max(Duration::from_secs(6)),
                    ..self.plan(&running)
                };
                let interval = plan.duration / u32::try_from(SWITCHES + 1)?;
                let before = self.application_connections().await?;
                let remote = self.settings.remote.clone();
                let load = tokio::spawn(async move { generate(remote.as_ref(), &plan).await });
                let mut answers = Vec::new();
                let mut slowest = [Duration::ZERO; 2];
                let releases = [(self.ports[SITES], CANDIDATE), (self.ports[0], HOST)];
                for (port, name) in releases.into_iter().cycle().take(SWITCHES) {
                    sleep(interval).await;
                    let begin = Instant::now();
                    let (command, effective) = tokio::join!(
                        async { (self.change_release(&running, port).await, begin.elapsed()) },
                        async { (self.reach(&running, name).await, begin.elapsed()) },
                    );
                    answers.push(command.0?);
                    effective.0?;
                    slowest = [slowest[0].max(command.1), slowest[1].max(effective.1)];
                }
                let report = load.await??;
                let connections = self.application_connections().await? - before - self.ports.len();
                answers.dedup();
                let served = |name| report.releases.get(name).copied().unwrap_or_default();
                println!(
                    "{}\t{run}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{connections}",
                    server.name(),
                    report.requests,
                    report.failures.len(),
                    report.reconnects,
                    served(HOST),
                    served(CANDIDATE),
                    answers.join(", "),
                    slowest[0].as_millis(),
                    slowest[1].as_millis(),
                );
                self.record_failures(server, &report);
                running.stop().await?;
            }
        }
        Ok(())
    }

    /// The release that answers over a new connection.
    async fn release(&self, running: &Running) -> Result<Option<String>, Error> {
        let mut connection = Connection::open(&self.target(running)?).await?;
        let request = connection.request(&Method::GET, HOST, "/").body(empty())?;
        let response = connection.send(request).await?;
        let name = response.headers().get(RELEASE);
        let name = name.and_then(|name| name.to_str().ok());
        Ok(name
            .filter(|_| response.status() == StatusCode::OK)
            .map(ToOwned::to_owned))
    }

    /// Wait until new connections reach the release called `name`.
    async fn reach(&self, running: &Running, name: &str) -> Result<(), Error> {
        let attempts = async {
            while !matches!(self.release(running).await, Ok(Some(release)) if release == name) {
                sleep(Duration::from_millis(1)).await;
            }
        };
        Ok(timeout(Duration::from_secs(10), attempts).await?)
    }

    /// Wait for a complete 200 response over a new connection.
    async fn first_response(&self, running: &Running) -> Result<(), Error> {
        let attempts = async {
            while !matches!(self.release(running).await, Ok(Some(_))) {
                // Tokio's timer rounds up to a millisecond, too coarse here.
                std::thread::sleep(Duration::from_micros(100));
            }
        };
        Ok(timeout(Duration::from_secs(10), attempts).await?)
    }

    async fn cold_start(&self) -> Result<(), Error> {
        println!("# process start to first response, {COLD_STARTS} starts, files already cached");
        println!("# the client is on this machine");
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
        println!("# resident memory in MiB, {SITES} sites, {MANY_CONNECTIONS} open connections");
        println!("# the client is on this machine");
        println!("server\trun\tidle\tidle_pss\tconnected\tconnected_pss");
        let mut idle_summary = Summary::new("idle");
        let mut connected_summary = Summary::new("connected");
        for run in 1..=REPEATS {
            for server in self.proxies() {
                let running = self.start(server).await?;
                sleep(PAUSE).await;
                let idle = running.memory()?;

                let target = self.target(&running)?;
                let mut connections = Vec::new();
                for _ in 0..MANY_CONNECTIONS {
                    let mut connection = Connection::open(&target).await?;
                    let request = connection.request(&Method::GET, HOST, "/").body(empty())?;
                    let status = connection.send(request).await?.status();
                    if status != StatusCode::OK {
                        return Err(format!("{} answered {status}", server.name()).into());
                    }
                    connections.push(connection);
                }
                sleep(PAUSE).await;
                let connected = running.memory()?;
                idle_summary.add(server, idle.resident);
                connected_summary.add(server, connected.resident);
                println!(
                    "{}\t{run}\t{:.1}\t{}\t{:.1}\t{}",
                    server.name(),
                    idle.resident,
                    optional(idle.proportional),
                    connected.resident,
                    optional(connected.proportional),
                );
                drop(connections);
                running.stop().await?;
            }
        }
        idle_summary.print();
        connected_summary.print();
        Ok(())
    }

    /// Repeat throughput and latency with `oha`, to check this crate's own generator.
    async fn cross_check(&self) -> Result<(), Error> {
        println!("server\tload\treq_per_s\tp50_ms\tp99_ms\tp999_ms\tstatus");
        for server in self.proxies() {
            let running = self.start(server).await?;
            let plan = self.plan(&running);
            for rate in [None, Some(LATENCY_RATE)] {
                let port = running.address().port();
                let mut arguments: Vec<String> = [
                    "--no-tui",
                    "--insecure",
                    "--disable-compression",
                    "--wait-ongoing-requests-after-deadline",
                    "--time-unit",
                    "ms",
                    "-z",
                    &format!("{}s", plan.duration.as_secs()),
                    "-c",
                    &plan.connections.to_string(),
                    "-p",
                    &plan.streams.to_string(),
                    "--connect-to",
                    &format!("{HOST}:{port}:{}:{port}", running.address().ip()),
                ]
                .map(ToOwned::to_owned)
                .into();
                if self.protocol == "h2" {
                    arguments.push("--http2".into());
                }
                if let Some(rate) = rate {
                    arguments.extend([
                        "-q".into(),
                        rate.to_string(),
                        "--latency-correction".into(),
                    ]);
                }
                arguments.push(format!("https://{HOST}:{port}/"));
                let text = if let Some(remote) = &self.settings.remote {
                    remote.output("oha", &arguments).await?
                } else {
                    let output = Command::new("oha").args(&arguments).output().await?;
                    String::from_utf8(output.stdout)?
                };
                // Lines look like `Requests/sec: 5000.0`, `99.00% in 0.9 ms` and
                // `[200] 300000 responses`.
                let value = |name: &str| {
                    let line = text.lines().find(|line| line.trim().starts_with(name));
                    let value = line.and_then(|line| line.trim().strip_prefix(name));
                    value
                        .and_then(|value| {
                            value
                                .split_whitespace()
                                .find(|word| word.parse::<f64>().is_ok())
                        })
                        .unwrap_or("-")
                        .to_owned()
                };
                let statuses: Vec<_> = text
                    .lines()
                    .skip_while(|line| !line.starts_with("Status code distribution"))
                    .skip(1)
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    server.name(),
                    rate.map_or("full".into(), |rate| rate.to_string()),
                    value("Requests/sec:"),
                    value("50.00% in"),
                    value("99.00% in"),
                    value("99.90% in"),
                    statuses.join("; "),
                );
            }
            running.stop().await?;
        }
        Ok(())
    }
}

/// Run a plan on the other machine if there is one, else here.
async fn generate(remote: Option<&Remote>, plan: &Plan) -> Result<Report, Error> {
    match remote {
        Some(remote) => Box::pin(remote.run(plan)).await,
        None => Box::pin(plan.run()).await,
    }
}

fn optional(value: Option<f64>) -> String {
    value.map_or("-".into(), |value| format!("{value:.1}"))
}

fn usage(usage: Option<Usage>) -> String {
    let busy = optional(usage.map(|usage| usage.busy));
    let stolen = optional(usage.map(|usage| usage.stolen));
    format!("{busy}\t{stolen}")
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
    if cfg!(target_os = "linux") {
        let sockets = output("ss", &["-Htan", "state", "time-wait"]);
        sockets.lines().filter(|line| !line.is_empty()).count()
    } else {
        output("netstat", &["-an"]).matches("TIME_WAIT").count()
    }
}

/// Print what a reader needs to judge the numbers, without identifying the machine.
fn describe_run(scenario: &str, protocol: &str, settings: &Settings) {
    let place = if settings.remote.is_some() {
        "load from a second machine"
    } else {
        "preliminary, one machine over loopback"
    };
    println!("# scenario: {scenario} {protocol}, {place}");
    println!(
        "# warm-up: {} s, run: {} s, {REPEATS} runs",
        settings.warm_up.as_secs(),
        settings.duration.as_secs()
    );
    // A copy without Git history names its commit in the environment.
    let commit = env::var("PITU_BENCH_COMMIT")
        .unwrap_or_else(|_| output("git", &["describe", "--always", "--dirty", "--exclude=*"]));
    println!("# commit: {commit}");
    println!("# system: {}", output("uname", &["-srm"]));
    if cfg!(target_os = "macos") {
        let macos = output("sw_vers", &["-productVersion"]);
        let hardware = output("sysctl", &["-n", "machdep.cpu.brand_string", "hw.ncpu"]);
        println!("# macos: {macos}, {}", hardware.replace('\n', ", cores: "));
    }
    if let Ok(release) = fs::read_to_string("/etc/os-release") {
        let name = release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="));
        println!("# distribution: {}", name.unwrap_or("unknown"));
        println!("# processors: {}", output("nproc", &[]));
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

fn load_average() -> String {
    let uptime = output("uptime", &[]);
    let average = uptime.rsplit(": ").next().unwrap_or("unknown");
    average.to_owned()
}
