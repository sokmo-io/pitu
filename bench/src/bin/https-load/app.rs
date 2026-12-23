//! An application that answers from memory, over TCP and over a Unix socket.

use std::cell::Cell;
use std::fs;
use std::rc::Rc;

use pitu_bench::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::spawn_local;

const SIZES: [usize; 4] = [1, 10, 100, 1024];
const COOKIE: &[u8] = b"session=";

/// An answer that is ready, except for the start of its cookie.
struct Answer {
    path: String,
    bytes: Vec<u8>,
    cookie: usize,
}

impl Answer {
    fn new(kilobytes: usize) -> Self {
        let size = kilobytes * 1024;
        // The headers and the length of the cookie are those of a Laravel page.
        let mut bytes = format!(
            "HTTP/1.1 200 OK\r\nDate: Wed, 23 Dec 2026 00:00:00 GMT\r\n\
             Content-Type: text/html; charset=utf-8\r\nContent-Length: {size}\r\n\
             Cache-Control: no-cache, private\r\nVary: X-Inertia\r\n\
             Set-Cookie: session=00000000{}; path=/; secure; httponly; samesite=lax\r\n\r\n",
            "eyJpdiI6Ik".repeat(16)
        )
        .into_bytes();
        let cookie = bytes.windows(COOKIE.len()).position(|part| part == COOKIE);
        let letters = b"abcdefghijklmnopqrstuvwxyz012345";
        bytes.extend((0..size).map(|index| letters[(index * 7 + index / 32) % letters.len()]));
        Self {
            path: format!("/{kilobytes}k "),
            bytes,
            cookie: cookie.map_or(0, |start| start + COOKIE.len()),
        }
    }
}

struct App {
    answers: Vec<Answer>,
    count: Cell<u32>,
}

impl App {
    /// Answer requests without a body until the proxy closes the connection.
    async fn connection(self: Rc<Self>, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let mut request = vec![0; 16 * 1024];
        let mut filled = 0;
        loop {
            match stream.read(&mut request[filled..]).await {
                Ok(0) | Err(_) => return,
                Ok(read) => filled += read,
            }
            if !request[..filled].ends_with(b"\r\n\r\n") {
                continue;
            }
            filled = 0;
            let target = &request["GET ".len()..];
            let answer = |answer: &&Answer| target.starts_with(answer.path.as_bytes());
            let Some(answer) = self.answers.iter().find(answer) else {
                return;
            };
            // Each answer sets a new cookie, as Laravel does.
            self.count.set(self.count.get().wrapping_add(1));
            let mut bytes = answer.bytes.clone();
            let number = format!("{:08x}", self.count.get());
            bytes[answer.cookie..][..number.len()].copy_from_slice(number.as_bytes());
            if stream.write_all(&bytes).await.is_err() {
                return;
            }
        }
    }
}

/// Serve on `address`, and on a Unix socket if there is a path for one.
pub async fn serve(address: &str, socket: Option<&String>) -> Result<(), Error> {
    let app = Rc::new(App {
        answers: SIZES.map(Answer::new).into(),
        count: Cell::new(0),
    });
    if let Some(path) = socket {
        // A socket of an earlier run blocks the path.
        let _ = fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        let app = Rc::clone(&app);
        spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                spawn_local(Rc::clone(&app).connection(stream));
            }
        });
    }
    let listener = TcpListener::bind(address).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        stream.set_nodelay(true)?;
        spawn_local(Rc::clone(&app).connection(stream));
    }
}
