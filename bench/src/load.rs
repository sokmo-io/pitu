//! Load generation with a fixed request rate or as fast as responses arrive.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use rustls::ClientConfig;
use rustls::client::Resumption;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until};

use crate::Error;
use crate::backend::RELEASE;
use crate::client::{Connection, Target, empty};
use crate::machine::{Snapshot, Usage};

const RECONNECT_DELAY: Duration = Duration::from_millis(10);

/// One run against one server.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Server under test.
    pub address: SocketAddr,
    /// TLS settings, or plain HTTP/1.1.
    pub tls: Option<Arc<ClientConfig>>,
    /// Hosts to visit. Each connection keeps one, and connections take turns.
    pub hosts: Vec<String>,
    /// Paths to request in turn.
    pub paths: Vec<String>,
    /// Open connections.
    pub connections: u32,
    /// Concurrent requests on each connection. Only HTTP/2 allows more than one.
    pub streams: u32,
    /// Total requests per second, or as many as possible.
    pub rate: Option<u32>,
    /// Length of the run.
    pub duration: Duration,
    /// Open a new connection with a full TLS handshake for every request.
    pub fresh: bool,
    /// Expect the release to carry the name of its host. Any other answer
    /// came from the wrong site and is a failure.
    pub named: bool,
}

/// What the clients saw.
#[derive(Debug, Default)]
pub struct Report {
    /// Requests that were sent.
    pub requests: usize,
    /// Descriptions of requests without a complete 200 response.
    pub failures: Vec<String>,
    /// Connections replaced because the server had closed them between requests.
    pub reconnects: usize,
    /// Successful responses by release.
    pub releases: BTreeMap<String, usize>,
    /// Time from the first request to the last response.
    pub elapsed: Duration,
    /// How busy the machine that sent the requests was, if it can tell.
    pub generator: Option<Usage>,
    /// Successful responses by latency in microseconds.
    pub latencies: BTreeMap<u64, usize>,
}

impl Report {
    /// Successful responses per second.
    pub fn throughput(&self) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "far below 2^52 requests")]
        let responses = self.responses() as f64;
        responses / self.elapsed.as_secs_f64()
    }

    /// Complete 200 responses.
    fn responses(&self) -> usize {
        self.latencies.values().sum()
    }

    /// Latency that `permille` of successful requests did not exceed.
    pub fn latency(&self, permille: usize) -> Duration {
        let rank = (self.responses() * permille).div_ceil(1000);
        let mut seen = 0;
        let slowest = self.latencies.iter().find(|(_, count)| {
            seen += **count;
            seen >= rank
        });
        Duration::from_micros(slowest.map_or(0, |(latency, _)| *latency))
    }

    fn merge(&mut self, other: Self) {
        self.requests += other.requests;
        self.reconnects += other.reconnects;
        self.failures.extend(other.failures);
        for (latency, count) in other.latencies {
            *self.latencies.entry(latency).or_default() += count;
        }
        for (release, count) in other.releases {
            *self.releases.entry(release).or_default() += count;
        }
    }
}

impl Plan {
    /// Open the connections, then send requests for the planned time.
    ///
    /// # Errors
    ///
    /// Returns an error if a connection cannot be opened before the run starts.
    pub async fn run(&self) -> Result<Report, Error> {
        if self.fresh && self.streams > 1 {
            return Err("a new connection for each request has one stream".into());
        }
        let mut clients = Vec::new();
        for host in self.hosts.iter().cycle().take(self.connections as usize) {
            let target = self.target(host)?;
            let connection = Connection::open(&target).await?;
            for _ in 1..self.streams {
                let connection = connection.share().ok_or("HTTP/1.1 has no streams")?;
                clients.push((host.clone(), target.clone(), connection));
            }
            clients.push((host.clone(), target, connection));
        }

        let count = u32::try_from(clients.len())?;
        let before = Snapshot::now();
        let start = Instant::now();
        let mut tasks = JoinSet::new();
        for (index, (host, target, connection)) in (0..).zip(clients) {
            let plan = self.clone();
            // Spread the clients evenly over one interval.
            let pace = self.rate.map(|rate| {
                let interval = Duration::from_secs(1) * count / rate;
                (start + interval * index / count, interval)
            });
            tasks.spawn(async move { plan.client(&host, &target, connection, start, pace).await });
        }
        let mut report = Report::default();
        while let Some(client) = tasks.join_next().await {
            report.merge(client?);
        }
        report.elapsed = start.elapsed();
        report.generator = Snapshot::now()
            .zip(before)
            .map(|(now, before)| now.since(before));
        Ok(report)
    }

    fn target(&self, host: &str) -> Result<Target, Error> {
        let Some(tls) = &self.tls else {
            return Ok(Target::plain(self.address));
        };
        if !self.fresh {
            return Target::tls(self.address, host, tls);
        }
        let mut tls = ClientConfig::clone(tls);
        tls.resumption = Resumption::disabled();
        Target::tls(self.address, host, &Arc::new(tls))
    }

    async fn client(
        &self,
        host: &str,
        target: &Target,
        mut connection: Connection,
        start: Instant,
        pace: Option<(Instant, Duration)>,
    ) -> Report {
        let end = start + self.duration;
        let mut report = Report::default();
        let mut paths = self.paths.iter().cycle();
        let mut due = pace.map(|(first, _)| first);
        loop {
            let mut sent = Instant::now();
            if let Some(due) = due {
                if due > sent {
                    // The timer may fire late. That delay belongs to the load
                    // generator, so the clock starts when the request does.
                    sleep_until(due).await;
                    sent = Instant::now();
                } else {
                    // A slow response delayed this request. The wait counts.
                    sent = due;
                }
            }
            if sent >= end {
                return report;
            }
            let path = paths.next().map_or("/", String::as_str);
            report.requests += 1;
            let mut result = if self.fresh {
                self.reopen(&mut connection, host, target, path).await
            } else {
                self.request(&mut connection, host, path).await
            };
            if !self.fresh && result.as_ref().is_err_and(never_sent) {
                // Servers may close idle connections, for example to reload.
                // Clients open another one, so only a second error counts.
                report.reconnects += 1;
                result = self.reopen(&mut connection, host, target, path).await;
            }
            match result {
                Ok(release) => {
                    let latency = u64::try_from(sent.elapsed().as_micros()).unwrap_or(u64::MAX);
                    *report.latencies.entry(latency).or_default() += 1;
                    *report.releases.entry(release).or_default() += 1;
                }
                Err(error) => {
                    report.failures.push(describe(error.as_ref()));
                    match Connection::open(target).await {
                        Ok(open) => connection = open,
                        Err(_) => sleep(RECONNECT_DELAY).await,
                    }
                }
            }
            due = due.zip(pace).map(|(due, (_, interval))| due + interval);
        }
    }

    async fn reopen(
        &self,
        connection: &mut Connection,
        host: &str,
        target: &Target,
        path: &str,
    ) -> Result<String, Error> {
        *connection = Connection::open(target).await?;
        self.request(connection, host, path).await
    }

    async fn request(
        &self,
        connection: &mut Connection,
        host: &str,
        path: &str,
    ) -> Result<String, Error> {
        let request = connection.request(&Method::GET, host, path).body(empty())?;
        let response = connection.send(request).await?;
        let status = response.status();
        let release = response
            .headers()
            .get(RELEASE)
            .and_then(|name| name.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut body = response.into_body();
        while let Some(frame) = body.frame().await {
            frame?;
        }
        if status != StatusCode::OK {
            Err(format!("status {status}").into())
        } else if self.named && release != host {
            Err(format!("{release} answered for {host}").into())
        } else {
            Ok(release)
        }
    }
}

/// Whether the connection closed before this request used it.
fn never_sent(error: &Error) -> bool {
    error
        .downcast_ref::<hyper::Error>()
        .is_some_and(|error| error.is_canceled() || error.is_closed())
}

/// The error with its causes, which hold the useful part of an HTTP/2 error.
fn describe(error: &(dyn std::error::Error + 'static)) -> String {
    std::iter::successors(Some(error), |error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
