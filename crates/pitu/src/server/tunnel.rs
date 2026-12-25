//! What follows after the answer 101: bytes in both directions that Pitu does not read.

use std::future::poll_fn;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::Bytes;
use tokio::io::{AsyncWriteExt, copy, split};

use super::Transfer;
use super::exchange::Socket;
use crate::early::Early;
use crate::watch::{Alarm, ClientSocket, Watch, Watched};

/// The socket to an application that agreed to a WebSocket.
pub(super) struct Tunnel {
    application: Early<Socket>,
    /// The longest time without a byte in any direction.
    idle: Duration,
    /// Keeps the place of the request that started it.
    _transfer: Arc<Transfer>,
}

impl Tunnel {
    /// `unread` is what the application sent right behind its answer.
    pub(super) fn new(
        socket: Socket,
        unread: Bytes,
        idle: Duration,
        transfer: Arc<Transfer>,
    ) -> Self {
        Self {
            application: Early::new(socket, unread.into()),
            idle,
            _transfer: transfer,
        }
    }

    /// Pass bytes both ways until one side closes or nothing moves for too long.
    ///
    /// The first side that closes ends both directions. A WebSocket says goodbye with
    /// a message, so nobody waits for more after that.
    pub(super) async fn run<S>(self: Box<Self>, client: Early<S>, watch: Arc<Watch>)
    where
        S: ClientSocket,
    {
        // Every byte passes the socket of the client, so its watch sees them all.
        watch.answering(self.idle);
        // A quiet one keeps its place too, so one that does not read may do the same.
        watch.limit_patience(None);
        let client = Watched::new(client, Arc::clone(&watch));
        let (mut from_client, mut to_client) = split(client);
        let (mut from_application, mut to_application) = split(self.application);
        let mut alarm = Alarm::default();
        let mut late = |cx: &mut Context<'_>| {
            let deadline = watch.deadline();
            deadline.map_or(Poll::Pending, |deadline| alarm.poll(cx, deadline))
        };
        tokio::select! {
            _ = copy(&mut from_client, &mut to_application) => {}
            _ = copy(&mut from_application, &mut to_client) => {}
            () = poll_fn(&mut late) => return,
        }
        // Over TLS, only this tells the client that nothing was cut off.
        tokio::select! {
            _ = to_client.shutdown() => {}
            () = poll_fn(&mut late) => {}
        }
    }
}
