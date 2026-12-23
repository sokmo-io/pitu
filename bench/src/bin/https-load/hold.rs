//! Connections that do nothing after one answer, or take an answer slowly.

use std::cell::Cell;
use std::future::pending;
use std::rc::Rc;
use std::time::Duration;

use pitu_bench::Error;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;
use tokio::sync::Semaphore;
use tokio::task::spawn_local;
use tokio::time::sleep;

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
    gate: Semaphore,
    ready: Cell<usize>,
    closed: Cell<usize>,
}

/// Print READY and the number of closed connections, then hold the others.
pub async fn run(options: &Options) -> Result<(), Error> {
    let h2 = options.text("proto", "h1") == "h2";
    let size = options.number("size", 1.0)? as usize;
    let count = options.number("n", 1000.0)? as usize;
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
        gate: Semaphore::new(OPENING),
        ready: Cell::new(0),
        closed: Cell::new(0),
    });
    let tls = connector(h2)?;
    for _ in 0..count {
        let (plan, tls) = (Rc::clone(&plan), tls.clone());
        spawn_local(async move {
            if let Err(error) = connection(&plan, &tls).await {
                eprintln!("{error}");
            }
            plan.closed.set(plan.closed.get() + 1);
        });
    }
    while plan.ready.get() + plan.closed.get() < count {
        sleep(Duration::from_millis(50)).await;
    }
    sleep(SETTLE).await;
    println!("READY {}", plan.closed.get());
    pending().await
}

/// Ends when the server closes the connection.
async fn connection(plan: &Plan, tls: &tokio_rustls::TlsConnector) -> Result<(), Error> {
    let place = plan.gate.acquire().await?;
    let socket = TcpSocket::new_v4()?;
    if plan.slow {
        socket.set_recv_buffer_size(PART as u32)?;
    }
    let stream = socket.connect(plan.address.parse()?).await?;
    let mut stream = tls.connect(ServerName::try_from(HOST)?, stream).await?;
    stream.write_all(&plan.request).await?;
    stream.flush().await?;
    let mut buffer = vec![0; PART];
    let mut left = if plan.slow { 1 } else { plan.size };
    while left > 0 {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            return Err("closed during the answer".into());
        }
        left = left.saturating_sub(read);
    }
    drop(place);
    plan.ready.set(plan.ready.get() + 1);
    loop {
        if plan.slow {
            sleep(Duration::from_secs(1)).await;
        }
        if stream.read(&mut buffer).await? == 0 {
            return Ok(());
        }
    }
}
