//! The thread that receives every datagram and gives it to the core of its
//! connection.
//!
//! The address of the visitor plays no part. So a connection stays on its core when
//! the visitor changes from Wi-Fi to a mobile network.

use std::collections::{HashMap, VecDeque};
use std::io::{self, IoSliceMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use quinn::udp::{BATCH_SIZE, RecvMeta};
use tokio::io::Interest;
use tokio::sync::mpsc;

use crate::ids::{self, Keys};
use crate::socket::{Datagram, Outside};

/// A client has to fill its first datagrams up to this size, so that the answer is
/// not much larger than the question. See RFC 9000, section 14.1.
const FIRST_BYTES: usize = 1200;
const LONG_HEADER: u8 = 0x80;
/// The longest ID in version 1 of QUIC.
const LONGEST_ID: usize = 20;
/// How long an ID that a client chose leads to the same core. After the first answer
/// the client uses an ID of ours.
const REMEMBERED: Duration = Duration::from_secs(10);
const MOST_REMEMBERED: usize = 4096;

/// A core, as the receiving thread sees it.
#[derive(Debug)]
pub(crate) struct Core {
    pub datagrams: mpsc::Sender<Datagram>,
    /// Its connections, with those that are not open yet.
    pub connections: Arc<AtomicUsize>,
}

/// Decides which core gets a datagram.
#[derive(Debug)]
pub(crate) struct Receiver {
    keys: Arc<Keys>,
    cores: Vec<Core>,
    recent: HashMap<Box<[u8]>, usize>,
    order: VecDeque<(Instant, Box<[u8]>)>,
}

impl Receiver {
    pub fn new(keys: Arc<Keys>, cores: Vec<Core>) -> Self {
        Self {
            keys,
            cores,
            recent: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Receive until every core has stopped.
    pub async fn run(mut self, outside: Arc<Outside>) -> io::Result<()> {
        let size = outside.most_segments() * 1500;
        let mut memory = vec![0; size * BATCH_SIZE];
        let mut buffers: Vec<_> = memory.chunks_mut(size).map(IoSliceMut::new).collect();
        let mut about = [RecvMeta::default(); BATCH_SIZE];
        let socket = outside.to_tokio()?;
        while self.cores.iter().any(|core| !core.datagrams.is_closed()) {
            socket.readable().await?;
            let receive = || outside.receive(&mut buffers, &mut about);
            let count = match socket.try_io(Interest::READABLE, receive) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            };
            let now = Instant::now();
            for (buffer, about) in buffers.iter().zip(&about).take(count) {
                for datagram in buffer[..about.len].chunks(about.stride.max(1)) {
                    self.forward(datagram, *about, now);
                }
            }
        }
        Ok(())
    }

    fn forward(&mut self, datagram: &[u8], mut about: RecvMeta, now: Instant) {
        let Some(core) = self.core(datagram, now) else {
            return;
        };
        (about.len, about.stride) = (datagram.len(), datagram.len());
        let bytes = Bytes::copy_from_slice(datagram);
        // A core that is behind loses datagrams, and the visitor sends them again.
        let _ = self.cores[core]
            .datagrams
            .try_send(Datagram { bytes, about });
    }

    /// The core for a datagram, or `None` when nobody can use it.
    fn core(&mut self, datagram: &[u8], now: Instant) -> Option<usize> {
        let is_long = datagram.first()? & LONG_HEADER != 0;
        let id = if is_long {
            let length = usize::from(*datagram.get(5)?);
            datagram.get(6..6 + length)?
        } else {
            datagram.get(1..=ids::LENGTH)?
        };
        let own = self.keys.core(id).map(usize::from);
        if let Some(core) = own.filter(|&core| core < self.cores.len()) {
            return Some(core);
        }
        let is_first = is_long && datagram.len() >= FIRST_BYTES && id.len() <= LONGEST_ID;
        is_first.then(|| self.core_for_new(id, now))
    }

    /// The core with the fewest connections. All datagrams with this ID go there, for a
    /// first message can take more than one.
    fn core_for_new(&mut self, id: &[u8], now: Instant) -> usize {
        while let Some((since, id)) = self.order.front() {
            if now.duration_since(*since) < REMEMBERED {
                break;
            }
            self.recent.remove(id);
            self.order.pop_front();
        }
        if let Some(&core) = self.recent.get(id) {
            return core;
        }
        if self.recent.len() >= MOST_REMEMBERED {
            // Without memory every datagram has to lead to the same core by itself.
            return id.iter().map(|&byte| usize::from(byte)).sum::<usize>() % self.cores.len();
        }
        let load = |core: &usize| self.cores[*core].connections.load(Ordering::Relaxed);
        let core = (0..self.cores.len()).min_by_key(load).unwrap_or(0);
        self.recent.insert(id.into(), core);
        self.order.push_back((now, id.into()));
        core
    }
}
