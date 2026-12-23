//! The listener: one receiving thread, and one thread for each core.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pitu::live::Live;
use quinn::{Endpoint, EndpointConfig, Incoming, TokioRuntime};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::connection::serve;
use crate::handshake::Handshakes;
use crate::ids::{Ids, Keys};
use crate::receive::{Core, Receiver};
use crate::socket::{Inside, Outside};

/// The most handshakes with addresses that nobody has proven. Above this, a visitor
/// has to come again with a token that was sent to its address, and Pitu keeps
/// nothing until then.
pub const MOST_UNPROVEN: usize = 100;
/// The longest handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How long open requests may go on after a stop.
const DRAIN: Duration = Duration::from_secs(30);

/// How to run the proof.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// The number of threads that serve connections.
    pub cores: u8,
    /// How many handshakes may have an address that nobody has proven.
    pub most_unproven: usize,
}

/// A running listener.
#[derive(Debug)]
pub struct Server {
    address: SocketAddr,
    stop: watch::Sender<bool>,
    threads: Vec<JoinHandle<()>>,
    connections: Vec<Arc<AtomicUsize>>,
    shared: Arc<Shared>,
}

impl Server {
    /// Start to listen on a UDP port, with the certificates of `live`.
    ///
    /// # Errors
    ///
    /// Returns an error if the address, a thread or random numbers are not to be had.
    pub fn start(address: SocketAddr, live: &Arc<Live>, settings: Settings) -> io::Result<Self> {
        let outside = Arc::new(Outside::bind(address)?);
        let address = outside.address()?;
        let keys = Arc::new(Keys::default());
        let handshakes = Handshakes::new(Arc::clone(live)).map_err(io::Error::other)?;
        let shared = Arc::new(Shared {
            handshakes,
            unproven: Arc::default(),
            most_unproven: settings.most_unproven,
            retries: AtomicUsize::new(0),
        });
        let (stop, stopped) = watch::channel(false);
        let (mut threads, mut cores) = (Vec::new(), Vec::new());
        for core in 0..settings.cores.max(1) {
            let (datagrams, inside) = Inside::new(Arc::clone(&outside));
            let connections = Arc::<AtomicUsize>::default();
            let ids = (Arc::clone(&keys), core);
            let own = OneCore {
                shared: Arc::clone(&shared),
                connections: Arc::clone(&connections),
                stopped: stopped.clone(),
            };
            cores.push(Core {
                datagrams,
                connections,
            });
            threads.push(spawn(format!("quic-{core}"), move |runtime| {
                runtime.block_on(own.run(inside, ids))
            })?);
        }
        let connections = cores.iter().map(|core| Arc::clone(&core.connections));
        let connections = connections.collect();
        let receiver = Receiver::new(keys, cores);
        // It ends with the first datagram after the last core, or with the process.
        spawn("quic-receive".to_owned(), |runtime| {
            runtime.block_on(receiver.run(outside))
        })?;
        Ok(Self {
            address,
            stop,
            threads,
            connections,
            shared,
        })
    }

    /// Where it listens.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The number of connections on each core.
    pub fn connections(&self) -> Vec<usize> {
        let load = |count: &Arc<AtomicUsize>| count.load(Ordering::Relaxed);
        self.connections.iter().map(load).collect()
    }

    /// How often a visitor had to prove its address first.
    pub fn retries(&self) -> usize {
        self.shared.retries.load(Ordering::Relaxed)
    }

    /// Take no more connections and requests, and tell every visitor. The open requests
    /// go on.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Wait for the end after [`Server::stop`].
    pub fn wait(self) {
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

fn spawn(
    name: String,
    run: impl FnOnce(Runtime) -> io::Result<()> + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let label = name.clone();
    thread::Builder::new().name(name).spawn(move || {
        if let Err(error) = run(runtime) {
            eprintln!("{label}: {error}");
        }
    })
}

/// What all cores share.
#[derive(Debug)]
struct Shared {
    handshakes: Handshakes,
    unproven: Arc<AtomicUsize>,
    most_unproven: usize,
    retries: AtomicUsize,
}

struct OneCore {
    shared: Arc<Shared>,
    connections: Arc<AtomicUsize>,
    stopped: watch::Receiver<bool>,
}

impl OneCore {
    async fn run(self, inside: Inside, (keys, core): (Arc<Keys>, u8)) -> io::Result<()> {
        let mut config = EndpointConfig::default();
        config.cid_generator(move || {
            Box::new(Ids {
                keys: Arc::clone(&keys),
                core,
                made: 0,
            })
        });
        let (server, _) = self.shared.handshakes.next().map_err(io::Error::other)?;
        let endpoint = Endpoint::new_with_abstract_socket(
            config,
            Some(server),
            Arc::new(inside),
            Arc::new(TokioRuntime),
        )?;
        let mut stopped = self.stopped.clone();
        loop {
            tokio::select! {
                incoming = endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    self.take(incoming);
                }
                () = until_stopped(&mut stopped) => break,
            }
        }
        endpoint.set_server_config(None);
        let _ = timeout(DRAIN, endpoint.wait_idle()).await;
        Ok(())
    }

    fn take(&self, incoming: Incoming) {
        let is_proven = incoming.remote_address_validated();
        let unproven = &self.shared.unproven;
        if !is_proven && unproven.load(Ordering::Relaxed) >= self.shared.most_unproven {
            self.shared.retries.fetch_add(1, Ordering::Relaxed);
            // It can only fail for an address that is proven.
            let _ = incoming.retry();
            return;
        }
        let Ok((config, choice)) = self.shared.handshakes.next() else {
            return incoming.refuse();
        };
        let connection = Counted::new(&self.connections);
        let shared = Arc::clone(&self.shared);
        let stopped = self.stopped.clone();
        tokio::spawn(async move {
            let _connection = connection;
            let unproven = (!is_proven).then(|| Counted::new(&shared.unproven));
            let Ok(connecting) = incoming.accept_with(Arc::new(config)) else {
                return;
            };
            let Ok(Ok(connection)) = timeout(HANDSHAKE, connecting).await else {
                return;
            };
            drop(unproven);
            serve(connection, choice, stopped).await;
        });
    }
}

/// Wait until [`Server::stop`], or until nobody can call it.
pub(crate) async fn until_stopped(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stopped| *stopped).await;
}

/// Counts something for as long as it exists.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(count))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
