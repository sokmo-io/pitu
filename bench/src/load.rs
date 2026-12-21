//! Load generation with a fixed request rate or as fast as responses arrive.

use std::collections::BTreeMap;
use std::time::Duration;

use http::{Method, StatusCode};
use http_body_util::BodyExt;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until};

use crate::Error;
use crate::backend::RELEASE;
use crate::client::{Connection, Target, empty};

const RECONNECT_DELAY: Duration = Duration::from_millis(10);

/// One run against one server.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Server under test.
    pub target: Target,
    /// Host each request names.
    pub host: String,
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
    latencies: Vec<Duration>,
}

impl Report {
    /// Successful responses per second.
    pub fn throughput(&self) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "far below 2^52 requests")]
        let responses = self.latencies.len() as f64;
        responses / self.elapsed.as_secs_f64()
    }

    /// Latency that `permille` of successful requests did not exceed.
    pub fn latency(&self, permille: usize) -> Duration {
        let rank = (self.latencies.len() * permille).div_ceil(1000);
        self.latencies
            .get(rank.saturating_sub(1))
            .copied()
            .unwrap_or_default()
    }

    fn merge(&mut self, other: Self) {
        self.requests += other.requests;
        self.reconnects += other.reconnects;
        self.failures.extend(other.failures);
        self.latencies.extend(other.latencies);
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
        let mut clients = Vec::new();
        for _ in 0..self.connections {
            let connection = Connection::open(&self.target).await?;
            for _ in 1..self.streams {
                clients.push(connection.share().ok_or("HTTP/1.1 has no streams")?);
            }
            clients.push(connection);
        }

        let count = u32::try_from(clients.len())?;
        let start = Instant::now();
        let mut tasks = JoinSet::new();
        for (index, connection) in (0..).zip(clients) {
            let plan = self.clone();
            // Spread the clients evenly over one interval.
            let pace = self.rate.map(|rate| {
                let interval = Duration::from_secs(1) * count / rate;
                (start + interval * index / count, interval)
            });
            tasks.spawn(async move { plan.client(connection, start, pace).await });
        }
        let mut report = Report::default();
        while let Some(client) = tasks.join_next().await {
            report.merge(client?);
        }
        report.elapsed = start.elapsed();
        report.latencies.sort_unstable();
        Ok(report)
    }

    async fn client(
        &self,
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
            let mut result = self.request(&mut connection, path).await;
            if result.as_ref().is_err_and(never_sent) {
                // Servers may close idle connections, for example to reload.
                // Clients open another one, so only a second error counts.
                report.reconnects += 1;
                result = match Connection::open(&self.target).await {
                    Ok(open) => {
                        connection = open;
                        self.request(&mut connection, path).await
                    }
                    Err(error) => Err(error),
                };
            }
            match result {
                Ok(release) => {
                    report.latencies.push(sent.elapsed());
                    *report.releases.entry(release).or_default() += 1;
                }
                Err(error) => {
                    report.failures.push(describe(error.as_ref()));
                    match Connection::open(&self.target).await {
                        Ok(open) => connection = open,
                        Err(_) => sleep(RECONNECT_DELAY).await,
                    }
                }
            }
            due = due.zip(pace).map(|(due, (_, interval))| due + interval);
        }
    }

    async fn request(&self, connection: &mut Connection, path: &str) -> Result<String, Error> {
        let request = connection
            .request(&Method::GET, &self.host, path)
            .body(empty())?;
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
        if status == StatusCode::OK {
            Ok(release)
        } else {
            Err(format!("status {status}").into())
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
