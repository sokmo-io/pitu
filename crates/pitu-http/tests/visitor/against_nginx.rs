//! The same bytes for this reader and for nginx.
//!
//! nginx is a program and not a library, so this runs only on request:
//!
//! ```sh
//! PITU_NGINX=/usr/sbin/nginx cargo test -p pitu-http --test visitor -- --ignored nginx
//! ```

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{fs, thread};

use pitu_http::request::{Limits, status};

use crate::hostile::{Random, requests};
use crate::invariants::{End, Seen, read};

/// An nginx of its own in a folder of its own. It listens on a socket in there and
/// answers every request with 200.
struct Nginx {
    process: Child,
    folder: PathBuf,
}

impl Nginx {
    fn start(program: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("pitu-nginx-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let config = "daemon off; master_process off; pid nginx.pid; error_log stderr crit;\n\
            events {}\n\
            http { access_log off; client_body_temp_path a; proxy_temp_path b;\n\
            large_client_header_buffers 4 32k;\n\
            server { listen unix:nginx.sock; return 200; } }\n";
        let config = config.replace("nginx.sock", &folder.join("nginx.sock").to_string_lossy());
        fs::write(folder.join("nginx.conf"), config).unwrap();
        let process = Command::new(program)
            .arg("-p")
            .arg(&folder)
            .args(["-e", "stderr", "-c", "nginx.conf"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let nginx = Self { process, folder };
        for _ in 0..100 {
            if UnixStream::connect(nginx.socket()).is_ok() {
                return nginx;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("nginx does not listen");
    }

    fn socket(&self) -> PathBuf {
        Path::new(&self.folder).join("nginx.sock")
    }

    /// The status of every final answer until nginx closes the connection.
    fn ask(&self, bytes: &[u8]) -> Vec<u16> {
        let mut client = UnixStream::connect(self.socket()).unwrap();
        let _ = client.set_read_timeout(Some(Duration::from_secs(10)));
        // It may refuse and close before it took everything.
        let _ = client.write_all(bytes);
        let _ = client.shutdown(Shutdown::Write);
        let mut heard = Vec::new();
        let _ = client.read_to_end(&mut heard);
        let heard = String::from_utf8_lossy(&heard);
        let starts = heard.split("HTTP/1.1 ").skip(1);
        let codes = starts.map(|rest| rest[..3].parse().unwrap());
        codes.filter(|&code| code >= 200).collect()
    }
}

impl Drop for Nginx {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Why the two may disagree. Where a request ends is never among it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Difference {
    /// Only this reader refuses.
    Stricter,
    /// Both refuse, with another status.
    Status,
    /// nginx has no tunnels, unlike the reader, which leaves that to Pitu.
    Connect,
    /// nginx also looks at the value of Host. In Pitu that check is behind the reader
    /// and the same for every version of HTTP.
    HostValue,
    /// nginx takes only methods in capital letters. RFC 9110, section 9.1, allows any
    /// token, and what a method means is up to the application.
    MethodName,
    /// The input stops in the middle of a request, which nginx refuses. The reader only
    /// says that a part is missing.
    Cut,
    /// nginx does not know `OPTIONS *`. See RFC 9112, section 3.2.4.
    WholeServer,
    /// nginx refuses some headers when they are repeated, also with the same value.
    /// For a length, RFC 9110, section 8.6, allows both, and hyper takes it.
    Repeated,
    /// nginx takes a tab beside a value for a part of the value. RFC 9110, section
    /// 5.6.3, does not.
    Tab,
    /// nginx looks for `close` and `keep-alive` anywhere in the Connection header, also
    /// inside of a longer word, and the last one counts. Here `close` always wins.
    Persistence,
}

fn difference(nginx: &Nginx, bytes: &[u8]) -> Result<Option<Difference>, String> {
    let (seen, end) = read(&[bytes], &Limits::default());
    let whole = seen.iter().filter(|one| one.end.is_some()).count();
    let theirs = nginx.ask(bytes);
    let served = theirs.iter().take_while(|&&code| code == 200).count();
    let refused = theirs.iter().copied().find(|&code| code != 200);
    let ours = match end {
        End::Refused(refusal) => status(refusal).map(|status| status.as_u16()),
        End::Waits | End::Closes => None,
    };
    // nginx answers before the body is there, so it may be ahead by one.
    let started = seen.len();
    if (whole..=started).contains(&served) && refused == ours {
        return Ok(None);
    }
    let methods = seen.iter().map(|one| one.head.request.method().as_str());
    let methods: Vec<_> = methods.collect();
    let shown = bytes.escape_ascii();
    let what = format!("\"{shown}\"\nours: {whole} of {started}, {end:?}\nnginx: {theirs:?}");
    if methods.contains(&"CONNECT") {
        return Ok(Some(Difference::Connect));
    }
    // As it came, because nginx takes a tab at its end for a part of it.
    let has_usual_host = |one: &Seen| {
        let head = bytes[one.start..one.head_end].escape_ascii().to_string();
        head.contains("Host: example.com\\r\\n")
    };
    if refused == Some(400) && seen.get(served).is_some_and(|one| !has_usual_host(one)) {
        return Ok(Some(Difference::HostValue));
    }
    let star = |one: &Seen| one.head.request.uri().path() == "*";
    if refused == Some(400) && seen.get(served).is_some_and(star) {
        return Ok(Some(Difference::WholeServer));
    }
    let repeated = |one: &Seen| {
        let head = bytes[one.start..one.head_end].to_ascii_lowercase();
        let count = |name: &[u8]| {
            head.windows(name.len())
                .filter(|part| *part == name)
                .count()
        };
        count(b"content-length:") > 1 || count(b"expect:") > 1
    };
    if refused == Some(400) && seen.get(served).is_some_and(repeated) {
        return Ok(Some(Difference::Repeated));
    }
    let has_tab = |one: &Seen| bytes[one.start..one.head_end].contains(&b'\t');
    if refused.is_some() && seen.get(served).is_some_and(has_tab) {
        return Ok(Some(Difference::Tab));
    }
    let is_usual = |byte: u8| byte.is_ascii_uppercase() || b"-_".contains(&byte);
    let method = methods.get(served).copied().unwrap_or_default();
    if refused == Some(400) && !method.bytes().all(is_usual) {
        return Ok(Some(Difference::MethodName));
    }
    if end == End::Waits && refused.is_some() && (whole..=started).contains(&served) {
        return Ok(Some(Difference::Cut));
    }
    let odd = |one: &Seen| {
        let options = one.head.request.headers().get_all("connection").iter();
        options
            .into_iter()
            .any(|option| option != "close" && option != "keep-alive")
    };
    if end == End::Closes || (served < whole && refused.is_none() && seen.iter().any(odd)) {
        return Ok(Some(Difference::Persistence));
    }
    if matches!(end, End::Refused(_)) {
        let same = (whole..=started).contains(&served);
        if refused.is_some() && same {
            return Ok(Some(Difference::Status));
        }
        if served < whole {
            return Err(what);
        }
        return Ok(Some(Difference::Stricter));
    }
    Err(what)
}

#[test]
#[ignore = "needs nginx"]
fn every_disagreement_with_nginx_is_known() {
    const ROUNDS: usize = 20_000;
    let program = std::env::var("PITU_NGINX").expect("PITU_NGINX is the path of nginx");
    let nginx = Nginx::start(&program);
    let mut random = Random(0x5eed);
    let (mut kinds, mut unexplained) = (BTreeMap::new(), Vec::new());
    for round in 0..ROUNDS {
        let mut input = requests(&mut random);
        if round % 2 == 0 {
            random.damage(&mut input);
        }
        match difference(&nginx, &input) {
            Ok(found) => *kinds.entry(found).or_insert(0) += 1,
            Err(what) => unexplained.push(what),
        }
    }
    println!("{kinds:?}");
    let some = &unexplained[..unexplained.len().min(10)];
    assert!(some.is_empty(), "{}", some.join("\n\n"));
    assert!(kinds[&None] > ROUNDS / 2, "{kinds:?}");
}
