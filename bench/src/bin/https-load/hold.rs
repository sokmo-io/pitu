//! Connections that do nothing after one answer, or take an answer slowly.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use pitu_bench::Error;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::{Notify, Semaphore};
use tokio::task::spawn_local;
use tokio::time::sleep;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::client::{HOST, connector};
use crate::{Options, h1, h2};

/// What a slow client takes each second, and the size of its socket buffer.
const PART: usize = 4096;
/// Connections that open at the same time.
const OPENING: usize = 32;
/// Time for the server to come to rest.
const SETTLE: Duration = Duration::from_secs(3);

struct Plan {
    address: String,
    request: Vec<u8>,
    size: usize,
    slow: bool,
    count: usize,
    gate: Semaphore,
    /// Connections that got their answer and are open. The others are still opening, or
    /// they are closed.
    held: Cell<usize>,
    closed: Cell<usize>,
    changed: Notify,
}

/// Hold connections, and print `READY 0` when all of them are open and at rest. The number
/// is that of the closed ones.
///
/// A run in which a connection closes measures something else, so it ends with an error,
/// also after that line.
pub async fn run(options: &Options) -> Result<(), Error> {
    let h2 = options.text("proto", "h1") == "h2";
    let size = options.number("size", 1.0)? as usize;
    let path = format!("/{size}k");
    let plan = Rc::new(Plan {
        address: options.text("to", "127.0.0.1:8443").to_owned(),
        request: if h2 {
            h2::request(&path)
        } else {
            h1::request(&path, 0, true)
        },
        size: size * 1024,
        slow: options.text("slow", "0") == "1",
        count: options.number("n", 1000.0)? as usize,
        gate: Semaphore::new(OPENING),
        held: Cell::new(0),
        closed: Cell::new(0),
        changed: Notify::new(),
    });
    let tls = connector(h2)?;
    for _ in 0..plan.count {
        let (plan, tls) = (Rc::clone(&plan), tls.clone());
        spawn_local(async move { plan.follow(open(&plan, &tls)).await });
    }
    plan.ready().await?;
    println!("READY 0");
    Err(plan.closed().await)
}

async fn open(plan: &Plan, tls: &TlsConnector) -> Result<TlsStream<TcpStream>, Error> {
    let socket = TcpSocket::new_v4()?;
    if plan.slow {
        socket.set_recv_buffer_size(PART as u32)?;
    }
    let stream = socket.connect(plan.address.parse()?).await?;
    Ok(tls.connect(ServerName::try_from(HOST)?, stream).await?)
}

impl Plan {
    /// Count a connection from its start until the server closes it.
    async fn follow<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        opening: impl Future<Output = Result<S, Error>>,
    ) {
        let end = match self.first_answer(opening).await {
            Ok(stream) => {
                self.held.set(self.held.get() + 1);
                self.changed.notify_one();
                let end = self.rest(stream).await;
                self.held.set(self.held.get() - 1);
                end
            }
            Err(error) => Err(error),
        };
        if let Err(error) = end {
            eprintln!("{error}");
        }
        self.closed.set(self.closed.get() + 1);
        self.changed.notify_one();
    }

    async fn first_answer<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        opening: impl Future<Output = Result<S, Error>>,
    ) -> Result<S, Error> {
        let _place = self.gate.acquire().await?;
        let mut stream = opening.await?;
        stream.write_all(&self.request).await?;
        stream.flush().await?;
        let mut buffer = vec![0; PART];
        let mut left = if self.slow { 1 } else { self.size };
        while left > 0 {
            let read = stream.read(&mut buffer).await?;
            if read == 0 {
                return Err("closed during the answer".into());
            }
            left = left.saturating_sub(read);
        }
        Ok(stream)
    }

    /// Ends when the server closes the connection.
    async fn rest(&self, mut stream: impl AsyncRead + Unpin) -> Result<(), Error> {
        let mut buffer = vec![0; PART];
        loop {
            if self.slow {
                sleep(Duration::from_secs(1)).await;
            }
            if stream.read(&mut buffer).await? == 0 {
                return Ok(());
            }
        }
    }

    /// Wait until every connection is held and the server is at rest.
    async fn ready(&self) -> Result<(), Error> {
        let opened = async {
            while self.held.get() < self.count {
                self.changed.notified().await;
                if self.closed.get() > 0 {
                    return;
                }
            }
            sleep(SETTLE).await;
        };
        opened.await;
        match self.closed.get() {
            0 => Ok(()),
            _ => Err(self.closed().await),
        }
    }

    /// Wait for the first connection that closes.
    async fn closed(&self) -> Error {
        while self.closed.get() == 0 {
            self.changed.notified().await;
        }
        format!("{} of {} connections closed", self.closed.get(), self.count).into()
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::duplex;
    use tokio::task::LocalSet;
    use tokio::time::{Instant, timeout};

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// Hold one connection for each pair: when its answer comes, and how long it stays
    /// open after that. Returns the result of `ready` and when it came, and when a
    /// connection closed.
    async fn hold(times: &'static [(u32, u32)]) -> (Result<(), String>, u64, u64) {
        let plan = Rc::new(Plan {
            address: String::new(),
            request: b"?".to_vec(),
            size: 1,
            slow: false,
            count: times.len(),
            gate: Semaphore::new(OPENING),
            held: Cell::new(0),
            closed: Cell::new(0),
            changed: Notify::new(),
        });
        let work = async {
            let start = Instant::now();
            for &(answer, stay) in times {
                let (near, mut far) = duplex(64);
                let plan = Rc::clone(&plan);
                spawn_local(async move { plan.follow(async { Ok(near) }).await });
                spawn_local(async move {
                    sleep(SECOND * answer).await;
                    far.write_all(b"!").await.unwrap();
                    sleep(SECOND * stay).await;
                });
            }
            let ready = plan.ready().await.map_err(|error| error.to_string());
            let at = start.elapsed().as_secs();
            plan.closed().await;
            (ready, at, start.elapsed().as_secs())
        };
        let ended = timeout(SECOND * 100, work);
        let ended = LocalSet::new().run_until(ended).await;
        ended.expect("it waits for a connection that is gone")
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_closes_is_not_ready() {
        // All are there after two seconds, and three later the server is at rest.
        let all = hold(&[(1, 90), (1, 60), (2, 90), (2, 90)]).await;
        assert_eq!(all, (Ok(()), 5, 61));
        // Two close right after their answer, before the others have one.
        let (ready, at, _) = hold(&[(1, 0), (1, 0), (9, 90), (9, 90)]).await;
        assert!(ready.unwrap_err().ends_with("of 4 connections closed"));
        assert_eq!(at, 1);
        // One closes while the server comes to rest.
        let (ready, at, _) = hold(&[(1, 2), (1, 90)]).await;
        assert_eq!(ready.unwrap_err(), "1 of 2 connections closed");
        assert_eq!(at, 4);
    }
}
