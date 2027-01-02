//! One single-threaded runtime for each CPU core, and the choice of a core for
//! each connection.
//!
//! One thread accepts connections and gives each to the core that has the
//! fewest. The connection stays there, so its requests never wait for a lock or
//! a thread of another core. This module does not know the engine.

mod progress;

pub(crate) use progress::Reporting;
pub use progress::Watchdog;

use std::future::Future;
use std::num::NonZero;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use std::{io, thread};

use tokio::runtime;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::load::{Gauge, Requests, Taken};

/// Open files that must be allowed for each core. A server that may open so few
/// files has no use for more cores, and its connections need the files.
const FILES_FOR_A_CORE: u64 = 64;

/// The number of cores to use: those that the system gives to this process,
/// unless it may open very few files.
pub fn count(open_files: u64) -> usize {
    let available = thread::available_parallelism().map_or(1, NonZero::get);
    let affordable = usize::try_from(open_files / FILES_FOR_A_CORE).unwrap_or(usize::MAX);
    available.min(affordable).max(1)
}

/// Counts the work of one core that goes on after its connection closed. A core that stops
/// waits for that too.
#[derive(Debug, Clone, Default)]
pub struct Later(watch::Sender<()>);

/// Some work that [`Later`] counts until this is dropped.
#[derive(Debug)]
pub struct Working {
    _counted: watch::Receiver<()>,
}

impl Later {
    /// Count some work.
    pub fn begin(&self) -> Working {
        Working {
            _counted: self.0.subscribe(),
        }
    }
}

/// The cores of a running server. Dropping this tells them to stop.
#[derive(Debug)]
pub struct Cores<T> {
    monitor: JoinSet<()>,
    #[expect(clippy::struct_field_names, reason = "the same cores as in Load")]
    cores: Vec<Core<T>>,
    /// Each result is the number of connections that a core cut off, with those to PHP that
    /// only finish some work.
    results: JoinSet<Result<usize, oneshot::error::RecvError>>,
}

#[derive(Debug)]
struct Core<T> {
    /// Its length is bounded by the cap on connections.
    queue: mpsc::UnboundedSender<(T, Taken)>,
    open: Arc<Gauge>,
    requests: Arc<Requests>,
}

/// What every core runs on.
pub(crate) fn runtime() -> runtime::Builder {
    let mut builder = runtime::Builder::new_current_thread();
    builder
        .enable_io()
        .enable_time()
        .on_thread_park(crate::batch::release);
    builder
}

impl<T: Send + 'static> Cores<T> {
    /// Start a thread for each gauge in `open`, which counts its connections.
    ///
    /// `prepare` makes the function that serves the connections of one core.
    /// That function also gets a signal to finish. A core that stops has
    /// `drain` to finish its connections and what [`Later`] counts.
    ///
    /// # Errors
    ///
    /// Returns an error if the system refuses a runtime or a thread. No core
    /// keeps running then.
    pub fn start<Serve, Serving>(
        open: &[Arc<Gauge>],
        drain: Duration,
        prepare: impl Fn(usize, &Later) -> Serve,
    ) -> io::Result<Self>
    where
        Serve: Fn(T, watch::Receiver<bool>) -> Serving + Send + 'static,
        Serving: Future<Output = ()> + Send + 'static,
    {
        Self::start_with(open, drain, None, |i, later| {
            (Requests::new(&Arc::default()), prepare(i, later))
        })
    }

    pub(crate) fn start_with<Serve, Serving>(
        open: &[Arc<Gauge>],
        drain: Duration,
        reporting: Option<Reporting>,
        prepare: impl Fn(usize, &Later) -> (Arc<Requests>, Serve),
    ) -> io::Result<Self>
    where
        Serve: Fn(T, watch::Receiver<bool>) -> Serving + Send + 'static,
        Serving: Future<Output = ()> + Send + 'static,
    {
        let start_time = Instant::now();
        let mut beats = Vec::new();
        let mut cores = Vec::with_capacity(open.len());
        let mut results = JoinSet::new();
        for (index, open) in open.iter().enumerate() {
            let (queue, connections) = mpsc::unbounded_channel();
            let (report, result) = oneshot::channel();
            let (started, start) = std::sync::mpsc::channel();
            let later = Later::default();
            let (requests, serve) = prepare(index, &later);
            let period = reporting.as_ref().map(|report| report.period);
            thread::Builder::new()
                .name(format!("core-{index}"))
                .spawn(move || {
                    let runtime = runtime().build();
                    match runtime {
                        Ok(runtime) => {
                            // Even the first signal has to come from the core itself.
                            let (beat, reading) = period
                                .map(|period| progress::Beat::new(start_time, period))
                                .unzip();
                            let _ = started.send(Ok(reading));
                            let cut_off =
                                runtime.block_on(run(connections, serve, later, drain, beat));
                            // Ends every task that is left, before anyone hears of it.
                            drop(runtime);
                            let _ = report.send(cut_off);
                        }
                        Err(error) => drop(started.send(Err(error))),
                    }
                })?;
            beats.extend(start.recv().map_err(|_| failure())??);
            results.spawn(result);
            let open = Arc::clone(open);
            cores.push(Core {
                queue,
                open,
                requests,
            });
        }
        let mut monitor = JoinSet::new();
        if let Some(reporting) = reporting {
            reporting.start(start_time, beats, &mut monitor)?;
        }
        Ok(Self {
            monitor,
            cores,
            results,
        })
    }

    /// Give a connection to the core with the fewest, breaking ties by open requests.
    pub fn assign(&self, connection: T) {
        let Some(core) = self
            .cores
            .iter()
            .min_by_key(|core| (core.open.count(), core.requests.count()))
        else {
            return;
        };
        if let Some(place) = core.open.take(usize::MAX) {
            // It fails only after a core stopped, which `failed` reports.
            let _ = core.queue.send((connection, place));
        }
    }

    /// Wait until a core stops that was not asked to.
    pub async fn failed(&mut self) -> io::Error {
        self.results.join_next().await;
        failure()
    }

    /// Let every core finish. Returns the number of connections that were
    /// still busy after the time to drain and had to be cut off.
    ///
    /// # Errors
    ///
    /// Returns an error if a core failed.
    pub async fn stop(self) -> io::Result<usize> {
        let Self {
            cores,
            mut results,
            monitor,
        } = self;
        // Stop watching before asking even the first core to drain.
        drop(monitor);
        drop(cores);
        let mut cut_off = 0;
        while let Some(result) = results.join_next().await {
            cut_off += result.ok().and_then(Result::ok).ok_or_else(failure)?;
        }
        Ok(cut_off)
    }
}

fn failure() -> io::Error {
    io::Error::other("a core stopped unexpectedly")
}

/// Serve the connections of one core until its queue closes and is empty.
async fn run<T, Serving>(
    mut queue: mpsc::UnboundedReceiver<(T, Taken)>,
    serve: impl Fn(T, watch::Receiver<bool>) -> Serving,
    later: Later,
    drain: Duration,
    beat: Option<progress::Beat>,
) -> usize
where
    Serving: Future<Output = ()> + Send + 'static,
{
    // Every connection watches this signal, so each core has its own.
    let (stop, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    {
        let beats = progress::beat(beat);
        tokio::pin!(beats);
        loop {
            tokio::select! {
                () = &mut beats => {}
                next = queue.recv() => {
                    let Some((connection, place)) = next else { break };
                    let serving = serve(connection, stopping.clone());
                    connections.spawn(Placed { serving, _place: place });
                }
                // A connection that panicked ends here too, alone.
                Some(_) = connections.join_next() => {}
            }
        }
    }
    let _ = stop.send(true);
    let finished = async {
        while connections.join_next().await.is_some() {}
        // Only a connection begins such work, so no more of it comes now.
        later.0.closed().await;
    };
    let _ = timeout(drain, finished).await;
    connections.len() + later.0.receiver_count()
}

pin_project_lite::pin_project! {
    /// A connection and its place on the core. An `async` block would do the same, but it
    /// holds the connection twice.
    struct Placed<F> {
        #[pin]
        serving: F,
        // Dropped after the connection, which it counts.
        _place: Taken,
    }
}

impl<F: Future<Output = ()>> Future for Placed<F> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.project().serving.poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    const DRAIN: Duration = Duration::from_millis(200);

    fn gauges(count: usize) -> Vec<Arc<Gauge>> {
        (0..count).map(|_| Arc::default()).collect()
    }

    fn counts(open: &[Arc<Gauge>]) -> Vec<usize> {
        open.iter().map(|gauge| gauge.count()).collect()
    }

    fn log() -> (crate::failures::Writer, mpsc::UnboundedReceiver<String>) {
        let (send, lines) = mpsc::unbounded_channel();
        let writer = crate::failures::Writer::start(move |line| {
            send.send(line.to_owned()).unwrap();
        })
        .unwrap();
        (writer, lines)
    }

    #[tokio::test]
    async fn a_blocked_core_is_reported_until_it_serves_again() {
        let (writer, mut lines) = log();
        let reporting = Reporting {
            log: Some(writer.failures()),
            period: Duration::from_millis(20),
            stalls: None,
            watchdog: None,
        };
        let cores = Cores::start_with(&gauges(1), DRAIN, Some(reporting), |_, _| {
            let serve = |gate: std::sync::mpsc::Receiver<()>, _| async move {
                gate.recv_timeout(Duration::from_secs(30)).unwrap();
            };
            (Requests::new(&Arc::default()), serve)
        })
        .unwrap();
        let (release, gate) = std::sync::mpsc::channel();
        cores.assign(gate);
        let wait = Duration::from_secs(15);
        let warning = timeout(wait, lines.recv())
            .await
            .expect("no warning")
            .unwrap();
        assert!(
            warning.contains("Z Core 0 has made no progress since "),
            "{warning}"
        );
        release.send(()).unwrap();
        let recovery = timeout(wait, lines.recv())
            .await
            .expect("no recovery")
            .unwrap();
        assert!(recovery.contains("Z Core 0 resumed after "), "{recovery}");
        assert_eq!(cores.stop().await.unwrap(), 0);
        writer.finish().await;
    }

    #[test]
    fn few_open_files_mean_few_cores() {
        assert_eq!(count(0), 1);
        assert_eq!(count(64), 1);
        assert!(count(256) <= 4);
        assert!(count(u64::MAX) >= count(256));
    }

    fn pair() -> (Cores<()>, impl Fn() -> [usize; 2]) {
        let mut cores = Vec::new();
        let all = Arc::default();
        let queues = std::array::from_fn(|_| {
            let (queue, receive) = mpsc::unbounded_channel();
            cores.push(Core {
                queue,
                open: Arc::default(),
                requests: Requests::new(&all),
            });
            receive
        });
        let pair = Cores {
            monitor: JoinSet::new(),
            cores,
            results: JoinSet::new(),
        };
        (pair, move || {
            queues.each_ref().map(mpsc::UnboundedReceiver::len)
        })
    }

    #[test]
    fn requests_break_only_a_tie_in_connections() {
        let (pair, queued) = pair();
        let _second = pair.cores[1].open.take(10).unwrap();
        let _one = pair.cores[0].requests.take(3).unwrap();
        let _another = pair.cores[1].requests.take(3).unwrap();
        let _busy = pair.cores[0].requests.take(3).unwrap();
        assert!(pair.cores[1].requests.take(3).is_none());
        pair.assign(());
        assert_eq!(queued(), [1, 0]);
        pair.assign(());
        assert_eq!(queued(), [1, 1]);
        pair.assign(());
        assert_eq!(queued(), [2, 1]);
    }

    #[tokio::test]
    async fn each_connection_goes_to_the_core_with_the_fewest() {
        let open = gauges(3);
        let (closed, _) = tokio::sync::broadcast::channel::<usize>(100);
        let cores = Cores::start(&open, DRAIN, |core, _| {
            let closed = closed.clone();
            // Each connection ends when its core is named.
            move |(), _| {
                let mut closed = closed.subscribe();
                async move { while closed.recv().await != Ok(core) {} }
            }
        })
        .unwrap();
        for number in 0..100 {
            cores.assign(());
            let counts = counts(&open);
            let spread = counts.iter().max().unwrap() - counts.iter().min().unwrap();
            assert!(spread <= 1, "{counts:?} after {number}");
        }

        // One core loses all of its connections, and gets the next ones.
        while closed.receiver_count() < 100 {
            tokio::task::yield_now().await;
        }
        closed.send(1).unwrap();
        while open[1].count() > 0 {
            tokio::task::yield_now().await;
        }
        let before = counts(&open);
        for _ in 0..30 {
            cores.assign(());
        }
        assert_eq!(counts(&open), [before[0], 30, before[2]]);
        assert_eq!(cores.stop().await.unwrap(), before[0] + 30 + before[2]);
        assert_eq!(counts(&open), [0, 0, 0]);
    }

    #[tokio::test]
    async fn a_connection_that_panics_ends_alone() {
        let open = gauges(2);
        let mut cores = Cores::start(&open, DRAIN, |_, _| {
            |panics: bool, _| async move {
                assert!(!panics, "expected in this test");
                pending::<()>().await;
            }
        })
        .unwrap();
        for panics in [false, true, true, false] {
            cores.assign(panics);
        }
        while counts(&open).iter().sum::<usize>() > 2 {
            tokio::task::yield_now().await;
        }
        assert!(timeout(DRAIN, cores.failed()).await.is_err());
        assert_eq!(cores.stop().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_core_that_fails_is_reported() {
        let open = gauges(2);
        for stopping in [false, true] {
            let mut cores = Cores::start(&open, DRAIN, |core, _| {
                move |(), _| {
                    assert_ne!(core, 1, "expected in this test");
                    pending()
                }
            })
            .unwrap();
            cores.assign(());
            assert!(timeout(DRAIN, cores.failed()).await.is_err());
            cores.assign(());
            if stopping {
                assert!(cores.stop().await.is_err());
            } else {
                cores.failed().await;
                drop(cores);
            }
            while counts(&open) != [0, 0] {
                tokio::task::yield_now().await;
            }
        }
    }
}
