//! One UDP socket for all cores.
//!
//! Only the receiving thread reads from it. Every core sends on it directly, because
//! a socket can send from several threads at once.

use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use quinn_udp::{UdpSockRef, UdpSocketState};
use tokio::sync::mpsc;
use tokio::time::{Sleep, sleep};

/// The most datagrams that wait for one core. More are lost, as in the network.
const MOST_WAITING: usize = 1024;
/// How long a core waits when the system takes no more datagrams. That is rare,
/// because congestion control limits what is under way. A timer costs nothing until
/// then, and waiting for the socket would wake every core for each datagram.
const FULL: Duration = Duration::from_millis(1);

/// The socket itself.
#[derive(Debug)]
pub(crate) struct Outside {
    socket: UdpSocket,
    state: UdpSocketState,
}

impl Outside {
    pub fn bind(address: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(address)?;
        socket.set_nonblocking(true)?;
        let state = UdpSocketState::new(UdpSockRef::from(&socket))?;
        Ok(Self { socket, state })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn most_segments(&self) -> usize {
        self.state.gro_segments()
    }

    /// The same socket, to wait for datagrams on.
    pub fn to_tokio(&self) -> io::Result<tokio::net::UdpSocket> {
        tokio::net::UdpSocket::from_std(self.socket.try_clone()?)
    }

    pub fn receive(
        &self,
        buffers: &mut [IoSliceMut<'_>],
        about: &mut [RecvMeta],
    ) -> io::Result<usize> {
        let socket = UdpSockRef::from(&self.socket);
        self.state.recv(socket, buffers, about)
    }
}

/// One datagram, on its way to a core.
#[derive(Debug)]
pub(crate) struct Datagram {
    pub bytes: Bytes,
    pub about: RecvMeta,
}

/// What a core sees as its socket.
pub(crate) struct Inside {
    outside: Arc<Outside>,
    arrived: Mutex<mpsc::Receiver<Datagram>>,
    /// The system took no more datagrams the last time.
    is_full: Arc<AtomicBool>,
}

impl Inside {
    pub fn new(outside: Arc<Outside>) -> (mpsc::Sender<Datagram>, Self) {
        let (sender, arrived) = mpsc::channel(MOST_WAITING);
        let inside = Self {
            outside,
            arrived: Mutex::new(arrived),
            is_full: Arc::default(),
        };
        (sender, inside)
    }
}

impl fmt::Debug for Inside {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inside").finish_non_exhaustive()
    }
}

impl AsyncUdpSocket for Inside {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Pause {
            is_full: Arc::clone(&self.is_full),
            sleep: None,
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let socket = UdpSockRef::from(&self.outside.socket);
        let sent = self.outside.state.send(socket, transmit);
        if let Err(error) = &sent {
            let is_full = error.kind() == io::ErrorKind::WouldBlock;
            self.is_full.store(is_full, Ordering::Relaxed);
        }
        sent
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        buffers: &mut [IoSliceMut<'_>],
        about: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut arrived = self.arrived.lock().unwrap_or_else(PoisonError::into_inner);
        let mut count = 0;
        while let Some(buffer) = buffers.get_mut(count) {
            let datagram = match arrived.poll_recv(cx) {
                Poll::Ready(Some(datagram)) => datagram,
                _ if count > 0 => break,
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            };
            // No connection announced that it takes larger ones.
            if let Some(place) = buffer.get_mut(..datagram.bytes.len()) {
                place.copy_from_slice(&datagram.bytes);
                about[count] = datagram.about;
                count += 1;
            }
        }
        Poll::Ready(Ok(count))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.outside.address()
    }

    fn max_transmit_segments(&self) -> usize {
        self.outside.state.max_gso_segments()
    }

    fn may_fragment(&self) -> bool {
        self.outside.state.may_fragment()
    }
}

/// Waits a moment after the system took no more. quinn asks before each datagram.
#[derive(Debug)]
struct Pause {
    is_full: Arc<AtomicBool>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl UdpPoller for Pause {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.is_full.load(Ordering::Relaxed) {
            let sleep = self.sleep.get_or_insert_with(|| Box::pin(sleep(FULL)));
            ready!(sleep.as_mut().poll(cx));
            self.is_full.store(false, Ordering::Relaxed);
        }
        self.sleep = None;
        Poll::Ready(Ok(()))
    }
}
