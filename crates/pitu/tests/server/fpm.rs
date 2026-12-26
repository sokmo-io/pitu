//! A small PHP-FPM for the tests, as strict as the real one and without PHP.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// The names and values of one request.
pub type Names = BTreeMap<String, String>;

/// One request at a process.
pub struct Asked {
    stream: UnixStream,
    pub names: Names,
}

pub fn record(kind: u8, content: &[u8]) -> Vec<u8> {
    let length = u16::try_from(content.len()).unwrap();
    let mut record = vec![1, kind, 0, 1, 0, 0, 0, 0];
    record[4..6].copy_from_slice(&length.to_be_bytes());
    record.extend_from_slice(content);
    record
}

/// The next record of a request: its kind and its content.
fn next(stream: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut start = [0; 8];
    stream.read_exact(&mut start)?;
    let [version, kind, 0, 1, high, low, padding, _] = start else {
        panic!("another request: {start:?}");
    };
    assert_eq!(version, 1);
    let mut content = vec![0; usize::from(u16::from_be_bytes([high, low]))];
    stream.read_exact(&mut content)?;
    stream.read_exact(&mut vec![0; padding.into()])?;
    Ok((kind, content))
}

/// Read the pairs of one record. PHP closes the connection when one does not end in it.
fn pairs(mut content: &[u8], names: &mut Names) {
    let length = |content: &mut &[u8]| {
        let (&first, rest) = content.split_first().expect("half a length");
        *content = rest;
        if first < 128 {
            return usize::from(first);
        }
        let (more, rest) = content.split_first_chunk::<3>().expect("half a length");
        *content = rest;
        let four = [first & 0x7f, more[0], more[1], more[2]];
        usize::try_from(u32::from_be_bytes(four)).unwrap()
    };
    while !content.is_empty() {
        let (name, value) = (length(&mut content), length(&mut content));
        assert!(name + value <= content.len(), "a pair crosses two records");
        let (pair, rest) = content.split_at(name + value);
        content = rest;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let last = names.insert(text(&pair[..name]), text(&pair[name..]));
        assert_eq!(last, None, "{} is there twice", text(&pair[..name]));
    }
}

impl Asked {
    /// `None` if the connection says nothing, which holds a real process for five seconds.
    fn new(mut stream: UnixStream) -> Option<Self> {
        let (kind, content) = next(&mut stream).ok()?;
        // An answer, and then the connection closes.
        assert_eq!((kind, &content[..3]), (1, &[0, 1, 0][..]));
        let mut names = Names::new();
        loop {
            let (kind, content) = next(&mut stream).ok()?;
            assert_eq!(kind, 4);
            if content.is_empty() {
                return Some(Self { stream, names });
            }
            pairs(&content, &mut names);
        }
    }

    /// The next part of the body, `None` at its end, or an error if it broke off.
    pub fn part(&mut self) -> io::Result<Option<Vec<u8>>> {
        let (kind, content) = next(&mut self.stream)?;
        assert_eq!(kind, 5);
        Ok((!content.is_empty()).then_some(content))
    }

    /// The body, and whether its end came.
    pub fn body(&mut self) -> (Vec<u8>, bool) {
        let mut body = Vec::new();
        loop {
            match self.part() {
                Ok(Some(part)) => body.extend(part),
                Ok(None) => return (body, true),
                Err(_) => return (body, false),
            }
        }
    }

    /// The same request for another thread, which can write while this one reads.
    pub fn other(&self) -> Self {
        let stream = self.stream.try_clone().unwrap();
        let names = self.names.clone();
        Self { stream, names }
    }

    /// Write a part of the answer. Returns whether somebody is there to read it.
    pub fn say(&mut self, text: impl AsRef<[u8]>) -> bool {
        let mut parts = text.as_ref().chunks(8192);
        parts.all(|part| self.raw(record(6, part)))
    }

    /// Write something for the log.
    pub fn complain(&mut self, text: impl AsRef<[u8]>) {
        self.raw(record(7, text.as_ref()));
    }

    pub fn end(&mut self) {
        self.raw(record(3, &[0; 8]));
    }

    /// Write a short answer and its end at once, so that Pitu knows its length from the start.
    pub fn answer(&mut self, text: impl AsRef<[u8]>) {
        self.raw([record(6, text.as_ref()), record(3, &[0; 8])].concat());
    }

    pub fn raw(&mut self, bytes: impl AsRef<[u8]>) -> bool {
        self.stream.write_all(bytes.as_ref()).is_ok()
    }

    /// Wait until the other end closes the whole connection.
    pub fn wait_for_close(&mut self) {
        // Writing notices it, and reading only that nothing more is sent.
        while self.raw(record(6, b"")) {
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Some processes that wait on one socket, each for one connection at a time.
pub struct Fpm {
    pub socket: PathBuf,
    processes: usize,
    is_over: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Names>>>,
}

/// The path of a socket has room for about 100 characters, so it cannot be next to the other
/// files of a test.
pub fn socket() -> PathBuf {
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let id = std::process::id();
    let path = PathBuf::from(format!("/tmp/pitu-fpm-{id}-{number}.sock"));
    let _ = fs::remove_file(&path);
    path
}

impl Fpm {
    /// Call `script` for each request. It has to write the head too.
    pub fn start(processes: usize, script: impl Fn(&mut Asked) + Send + Sync + 'static) -> Self {
        Self::start_on(&socket(), processes, script)
    }

    pub fn start_on(
        socket: &Path,
        processes: usize,
        script: impl Fn(&mut Asked) + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(UnixListener::bind(socket).unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(script);
        let is_over = Arc::new(AtomicBool::new(false));
        for _ in 0..processes {
            let (listener, script) = (Arc::clone(&listener), Arc::clone(&script));
            let (connections, seen) = (Arc::clone(&connections), Arc::clone(&seen));
            let is_over = Arc::clone(&is_over);
            thread::spawn(move || {
                loop {
                    let stream = listener.accept().unwrap().0;
                    if is_over.load(Ordering::Acquire) {
                        return;
                    }
                    connections.fetch_add(1, Ordering::Relaxed);
                    let Some(mut asked) = Asked::new(stream) else {
                        continue;
                    };
                    seen.lock().unwrap().push(asked.names.clone());
                    if Path::new(&asked.names["SCRIPT_FILENAME"]).is_file() {
                        script(&mut asked);
                    } else {
                        // What the real one says when the path leads to nothing.
                        asked.complain("Primary script unknown");
                        asked.answer("Status: 404 Not Found\r\n\r\nFile not found.\n");
                    }
                    // Like PHP, take the next one only when the other end is done.
                    let _ = asked.stream.shutdown(std::net::Shutdown::Write);
                    let _ = io::copy(&mut asked.stream, &mut io::sink());
                }
            });
        }
        Self {
            socket: socket.to_owned(),
            processes,
            is_over,
            connections,
            seen,
        }
    }

    /// Answer each request with this page.
    pub fn page(processes: usize, page: &'static str) -> Self {
        Self::start(processes, move |asked| {
            asked.body();
            asked.answer(format!("Content-Type: text/plain\r\n\r\n{page}"));
        })
    }

    /// How many connections Pitu opened.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }

    /// The names of every request so far.
    pub fn seen(&self) -> Vec<Names> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Fpm {
    fn drop(&mut self) {
        // One connection wakes one process, or waits until its script is done.
        self.is_over.store(true, Ordering::Release);
        for _ in 0..self.processes {
            let _ = UnixStream::connect(&self.socket);
        }
        let _ = fs::remove_file(&self.socket);
    }
}
