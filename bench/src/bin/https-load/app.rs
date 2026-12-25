//! An application that answers from memory, over TCP and over a Unix socket.

use std::cell::Cell;
use std::fs;
use std::io;
use std::mem;
use std::rc::Rc;

use bytes::Buf;
use pitu_bench::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::spawn_local;

use crate::check;

const SIZES: [usize; 4] = [1, 10, 100, 1024];
const COOKIE: &[u8] = b"session=";
/// Room for the head of a request.
const REQUEST: usize = 16 * 1024;
/// How much of an upload is read at once.
const UPLOAD: usize = 64 * 1024;
/// The end of an upload in chunks. The load sends only the letter `x`, so nothing
/// before the end looks like it.
const LAST_CHUNK: &[u8] = b"0\r\n\r\n";

/// An answer that is ready, except for the start of its cookie.
struct Answer {
    path: String,
    head: Vec<u8>,
    /// Where the start of the cookie is in the head.
    cookie: usize,
    body: Vec<u8>,
    closes: bool,
}

impl Answer {
    fn new(kilobytes: usize, closes: bool) -> Self {
        let size = kilobytes * 1024;
        // The headers and the length of the cookie are those of a Laravel page.
        let connection = if closes { "Connection: close\r\n" } else { "" };
        let head = format!(
            "HTTP/1.1 200 OK\r\nDate: Wed, 23 Dec 2026 00:00:00 GMT\r\n\
             Content-Type: text/html; charset=utf-8\r\nContent-Length: {size}\r\n\
             Cache-Control: no-cache, private\r\nVary: X-Inertia\r\n{connection}\
             Set-Cookie: session=00000000{}; path=/; secure; httponly; samesite=lax\r\n\r\n",
            "eyJpdiI6Ik".repeat(16)
        )
        .into_bytes();
        let cookie = head.windows(COOKIE.len()).position(|part| part == COOKIE);
        let letters = b"abcdefghijklmnopqrstuvwxyz012345";
        let body = (0..size).map(|index| letters[(index * 7 + index / 32) % letters.len()]);
        Self {
            path: format!("/{kilobytes}k{} ", if closes { "-close" } else { "" }),
            head,
            cookie: cookie.map_or(0, |start| start + COOKIE.len()),
            body: body.collect(),
            closes,
        }
    }

    /// Send this answer with a cookie of its own.
    ///
    /// The body is not copied. That would be work of the processor that the load needs too.
    async fn send(&self, stream: &mut (impl AsyncWrite + Unpin), count: u32) -> io::Result<()> {
        let mut head = self.head.clone();
        let number = format!("{count:08x}");
        head[self.cookie..][..number.len()].copy_from_slice(number.as_bytes());
        // Both leave together where the system can write two parts at once.
        let mut parts = Buf::chain(head.as_slice(), self.body.as_slice());
        stream.write_all_buf(&mut parts).await
    }
}

struct App {
    answers: Vec<Answer>,
    count: Cell<u32>,
}

impl App {
    /// Answer requests until the proxy closes the connection.
    async fn connection(self: Rc<Self>, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let mut request = vec![0; REQUEST];
        let mut upload = Vec::new();
        let mut filled = 0;
        loop {
            let Some(head) = check::head(&request[..filled]) else {
                match stream.read(&mut request[filled..]).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => filled += read,
                }
                continue;
            };
            let end = mem::take(&mut filled);
            // The method is GET, HEAD or POST.
            let start = if request[0] == b'G' {
                "GET ".len()
            } else {
                "POST ".len()
            };
            let target = &request[start..];
            if target.starts_with(b"/check/") {
                let next = check::answer(&mut stream, &request[..head], &request[head..end]);
                let Some(next) = next.await else {
                    return;
                };
                filled = next.len();
                request.resize(filled.max(REQUEST), 0);
                request[..filled].copy_from_slice(&next);
                continue;
            }
            if check::is_chunked(&request[..head]) {
                upload.resize(UPLOAD, 0);
                if to_last_chunk(&mut stream, &request[head..end], &mut upload)
                    .await
                    .is_none()
                {
                    return;
                }
            }
            let mut left = check::length(&request[..head]).saturating_sub(end - head);
            if left > 0 {
                upload.resize(UPLOAD, 0);
            }
            while left > 0 {
                match stream.read(&mut upload).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => left = left.saturating_sub(read),
                }
            }
            let answer = |answer: &&Answer| target.starts_with(answer.path.as_bytes());
            let Some(answer) = self.answers.iter().find(answer) else {
                return;
            };
            // Each answer sets a new cookie, as Laravel does.
            self.count.set(self.count.get().wrapping_add(1));
            let sent = answer.send(&mut stream, self.count.get()).await;
            if sent.is_err() || answer.closes {
                return;
            }
        }
    }
}

/// Read an upload in chunks to its end. `None` if the connection ends before that.
async fn to_last_chunk(
    stream: &mut (impl AsyncRead + Unpin),
    start: &[u8],
    buffer: &mut [u8],
) -> Option<()> {
    // The last bytes so far, because the end can arrive in two parts.
    let mut last = start[start.len().saturating_sub(LAST_CHUNK.len())..].to_vec();
    while last != LAST_CHUNK {
        let read = stream.read(buffer).await.ok().filter(|&read| read > 0)?;
        last.extend(&buffer[read.saturating_sub(LAST_CHUNK.len())..read]);
        last.drain(..last.len().saturating_sub(LAST_CHUNK.len()));
    }
    Some(())
}

/// Serve on `address`, and on a Unix socket if there is a path for one.
pub async fn serve(address: &str, socket: Option<&String>) -> Result<(), Error> {
    let app = Rc::new(App {
        answers: SIZES
            .into_iter()
            .flat_map(|size| [false, true].map(|closes| Answer::new(size, closes)))
            .collect(),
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

#[cfg(test)]
mod tests {
    use tokio::net::UnixStream;

    use super::*;

    #[tokio::test]
    async fn an_answer_arrives_whole_with_a_cookie_of_its_own() {
        // The large one does not fit in the socket, so it leaves in several parts.
        for (kilobytes, closes) in [(1, false), (1024, true)] {
            let answer = Answer::new(kilobytes, closes);
            let (mut near, mut far) = UnixStream::pair().unwrap();
            let mut all = vec![0; answer.head.len() + kilobytes * 1024];
            let (sent, read) = tokio::join!(answer.send(&mut near, 0x2a), far.read_exact(&mut all));
            sent.unwrap();
            read.unwrap();
            let (head, body) = all.split_at(answer.head.len());
            let head = String::from_utf8_lossy(head);
            assert!(
                head.contains("\r\nSet-Cookie: session=0000002aeyJ"),
                "{head}"
            );
            assert!(head.contains(&format!("\r\nContent-Length: {}\r\n", body.len())));
            assert!(head.ends_with("\r\n\r\n"));
            assert!(body == answer.body);
            // Nothing follows.
            drop(near);
            assert_eq!(far.read(&mut all).await.unwrap(), 0);
        }
    }
}
