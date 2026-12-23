//! A first look at `pitu_http::visitor` beside the server of hyper.
//!
//! Run `cargo run --release -p pitu-bench --bin visitor`. A word behind it picks the
//! cases with this word in their name. Both serve the same small
//! application without a proxy, TLS or the limits of Pitu, each in a process with one
//! thread. The program that asks runs on the same machine, so the numbers only show a
//! direction and decide nothing. RFC 0003 has the rules for that.

use std::convert::Infallible;
use std::env;
use std::net::SocketAddr;
use std::process::Stdio;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderValue, Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use pitu_bench::Error;
use pitu_bench::machine::memory;
use pitu_bench::process::{free_address, wait_for};
use pitu_http::request::Limits;
use pitu_http::visitor::{Connection, Next};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::runtime::Builder;
use tokio::task::JoinSet;

const SERVERS: [&str; 2] = ["hyper", "pitu-http"];
const ROUNDS: usize = 5;
const TIME: Duration = Duration::from_secs(3);
/// What a browser sends beside its cookies.
const HEADERS: &str = "Host: example.com\r\n\
    User-Agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/143.0 Safari/537.36\r\n\
    Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n\
    Accept-Encoding: gzip, deflate, br\r\nAccept-Language: en-GB,en;q=0.9\r\n\
    Cookie: XSRF-TOKEN=eyJpdiI6IkRkRkRkRkRkRkRkRkRkRkQ9PSJ9; shop_session=eyJpdiI6IkFBQUFBQUFB\r\n\
    Sec-Fetch-Mode: navigate\r\nSec-Fetch-Site: same-origin\r\n";

struct Case {
    name: &'static str,
    connections: usize,
    /// Requests that leave together.
    pipelined: usize,
    upload: usize,
    answer: usize,
}

const CASES: [Case; 5] = [
    Case {
        name: "1 KB answers, 64 connections",
        connections: 64,
        pipelined: 1,
        upload: 0,
        answer: 1024,
    },
    Case {
        name: "1 KB answers, 1 connection",
        connections: 1,
        pipelined: 1,
        upload: 0,
        answer: 1024,
    },
    Case {
        name: "1 KB answers, 16 at once",
        connections: 16,
        pipelined: 16,
        upload: 0,
        answer: 1024,
    },
    Case {
        name: "100 KB answers",
        connections: 16,
        pipelined: 1,
        upload: 0,
        answer: 100 * 1024,
    },
    Case {
        name: "100 KB uploads",
        connections: 16,
        pipelined: 1,
        upload: 100 * 1024,
        answer: 1024,
    },
];

fn main() -> Result<(), Error> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if let [server, address] = &arguments[..] {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        return runtime.block_on(serve(server == "hyper", address.parse()?));
    }
    let wanted = arguments.first().map_or("", String::as_str);
    Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()?
        .block_on(compare(wanted))
}

/// The path is the size of the answer.
async fn application<B: http_body_util::BodyExt>(
    request: Request<B>,
    all: Bytes,
) -> Response<Full<Bytes>> {
    let size = request
        .uri()
        .path()
        .trim_start_matches('/')
        .parse()
        .unwrap_or(0);
    // Read the upload as it comes, as a proxy does.
    let mut upload = std::pin::pin!(request.into_body());
    while let Some(Ok(_)) = upload.frame().await {}
    let mut response = Response::new(Full::new(all.slice(..size)));
    for (name, value) in [
        ("content-type", "text/html; charset=utf-8"),
        ("date", "Wed, 23 Dec 2026 05:36:10 GMT"),
        ("cache-control", "no-cache, private"),
        ("x-frame-options", "SAMEORIGIN"),
        ("x-content-type-options", "nosniff"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn serve(is_hyper: bool, address: SocketAddr) -> Result<(), Error> {
    let listener = TcpListener::bind(address).await?;
    let all = Bytes::from(vec![b'x'; 100 * 1024]);
    loop {
        let (socket, _) = listener.accept().await?;
        socket.set_nodelay(true)?;
        let all = all.clone();
        if is_hyper {
            let service = service_fn(move |request| {
                let answer = application(request, all.clone());
                async { Ok::<_, Infallible>(answer.await) }
            });
            let mut server = http1::Builder::new();
            server
                .auto_date_header(false)
                .header_read_timeout(None)
                .max_header_size(32 * 1024);
            tokio::spawn(server.serve_connection(TokioIo::new(socket), service));
        } else {
            tokio::spawn(async move {
                let mut connection = Connection::new(socket, Limits::default());
                while let Ok(Some(head)) = connection.head().await {
                    let answer =
                        connection.answer(head, |request| application(request, all.clone()));
                    // A quiet connection does not keep the room for an answer.
                    if !matches!(Box::pin(answer).await, Ok(Next::Request)) {
                        break;
                    }
                }
            });
        }
    }
}

async fn start(server: &str) -> Result<(SocketAddr, Child), Error> {
    let address = free_address()?;
    let mut child = Command::new(env::current_exe()?)
        .args([server, &address.to_string()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    wait_for(address, &mut child).await?;
    Ok((address, child))
}

/// Send the same requests again and again. Returns how many were answered.
async fn ask(address: SocketAddr, case: &'static Case, end: Instant) -> Result<usize, Error> {
    let mut socket = TcpStream::connect(address).await?;
    socket.set_nodelay(true)?;
    let mut request = if case.upload > 0 {
        format!(
            "POST /{} HTTP/1.1\r\n{HEADERS}Content-Length: {}\r\n\r\n",
            case.answer, case.upload
        )
    } else {
        format!("GET /{} HTTP/1.1\r\n{HEADERS}\r\n", case.answer)
    };
    request.push_str(&"u".repeat(case.upload));
    let requests = request.repeat(case.pipelined);
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    let mut answered = 0;
    while Instant::now() < end {
        socket.write_all(requests.as_bytes()).await?;
        // The first answer says how long the others are.
        if size == 0 {
            size = first_answer(&mut socket, &mut buffer, case).await?;
            let left = size * (case.pipelined - 1);
            read(&mut socket, &mut buffer, left).await?;
        } else {
            read(&mut socket, &mut buffer, size * case.pipelined).await?;
        }
        answered += case.pipelined;
    }
    Ok(answered)
}

async fn first_answer(
    socket: &mut TcpStream,
    buffer: &mut [u8],
    case: &Case,
) -> Result<usize, Error> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await?);
    }
    if !head.starts_with(b"HTTP/1.1 200 OK\r\n") {
        return Err(String::from_utf8_lossy(&head).into());
    }
    read(socket, buffer, case.answer).await?;
    Ok(head.len() + case.answer)
}

async fn read(socket: &mut TcpStream, buffer: &mut [u8], mut left: usize) -> Result<(), Error> {
    while left > 0 {
        let most = left.min(buffer.len());
        match socket.read(&mut buffer[..most]).await? {
            0 => return Err("the server closed the connection".into()),
            read => left -= read,
        }
    }
    Ok(())
}

async fn run(address: SocketAddr, case: &'static Case) -> Result<f64, Error> {
    let start = Instant::now();
    let mut clients = JoinSet::new();
    for _ in 0..case.connections {
        clients.spawn(ask(address, case, start + TIME));
    }
    let mut answered = 0;
    while let Some(client) = clients.join_next().await {
        answered += client??;
    }
    #[expect(clippy::cast_precision_loss, reason = "far below 2^52 requests")]
    Ok(answered as f64 / start.elapsed().as_secs_f64())
}

fn middle(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

async fn compare(wanted: &str) -> Result<(), Error> {
    println!("requests a second\thyper\tpitu-http\tdifference in each round");
    for case in CASES.iter().filter(|case| case.name.contains(wanted)) {
        let mut results = [Vec::new(), Vec::new()];
        for round in 0..ROUNDS {
            // In turn, and each one first in half of the rounds.
            for turn in 0..2 {
                let which = (round + turn) % 2;
                let (address, _child) = start(SERVERS[which]).await?;
                results[which].push(run(address, case).await?);
            }
        }
        let pairs = results[0].iter().zip(&results[1]);
        let changes: Vec<String> = pairs
            .map(|(old, new)| format!("{:+.0}%", (new / old - 1.0) * 100.0))
            .collect();
        let [old, new] = &mut results;
        println!(
            "{}\t{:.0}\t{:.0}\t{}",
            case.name,
            middle(old),
            middle(new),
            changes.join(" ")
        );
    }
    println!("\nmemory for each connection\tquiet after one request\tin the middle of an upload");
    for server in SERVERS {
        println!(
            "{server}\t{:.1} KiB\t{:.1} KiB",
            held(server, false).await?,
            held(server, true).await?
        );
    }
    Ok(())
}

/// How much the process grew for each of many connections, in KiB.
async fn held(server: &str, busy: bool) -> Result<f64, Error> {
    const CONNECTIONS: u32 = 2_000;
    let (address, child) = start(server).await?;
    let process = child.id().ok_or("the server stopped")?;
    let mut buffer = vec![0; 64 * 1024];
    let mut sockets = Vec::new();
    let mut before = 0.0;
    for number in 0..CONNECTIONS + 100 {
        if number == 100 {
            // The first ones pay for what all of them share.
            tokio::time::sleep(Duration::from_millis(300)).await;
            before = memory(process)?.resident;
        }
        let mut socket = TcpStream::connect(address).await?;
        socket
            .write_all(format!("GET /1024 HTTP/1.1\r\n{HEADERS}\r\n").as_bytes())
            .await?;
        first_answer(&mut socket, &mut buffer, &CASES[0]).await?;
        if busy {
            let half = format!("POST /1024 HTTP/1.1\r\n{HEADERS}Content-Length: 2000\r\n\r\nhalf");
            socket.write_all(half.as_bytes()).await?;
        }
        sockets.push(socket);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let grown = memory(process)?.resident - before;
    Ok(grown * 1024.0 / f64::from(CONNECTIONS))
}
