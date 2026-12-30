//! Requests to an issuer on a real socket with TLS, which answers as each test wants.

use std::fs;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::time::{Instant, pause, sleep};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use super::*;
use crate::acme::order::issue::{KINDS, issue};

/// What the issuer does with a connection.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// Say that this was all, and close.
    Close,
    /// Close without a word, as if the line broke.
    Cut,
    /// Leave the connection open.
    Stay,
    /// Close before the request arrived.
    Leave,
    /// Close before TLS.
    Hang,
    /// Say nothing, not even for TLS.
    Mute,
}

struct Issuer {
    http: Http,
    address: Address,
    /// Every request, as it came.
    heard: Arc<Mutex<Vec<String>>>,
    /// The issuer did all it wants to do with a connection.
    done: Arc<Notify>,
}

impl Issuer {
    /// Answers every connection with the same parts.
    async fn start(names: &[&str], parts: &[&[u8]], then: Then) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let (der, certificate, key) = issue(&KINDS[0], names);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let file = format!("pitu-issuer-{}-{count}.pem", std::process::id());
        let file = std::env::temp_dir().join(file);
        fs::write(&file, certificate).unwrap();
        let http = Http::new(Some(&file)).unwrap();
        fs::remove_file(file).unwrap();
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
        let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(der)], key)
            .unwrap();
        // It would like HTTP/2 more. Pitu does not offer it.
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (heard, done) = (Arc::default(), Arc::new(Notify::new()));
        let parts: Arc<[Vec<u8>]> = parts.iter().map(|part| part.to_vec()).collect();
        let (all, end) = (Arc::clone(&heard), Arc::clone(&done));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (acceptor, parts) = (acceptor.clone(), Arc::clone(&parts));
                let (all, end) = (Arc::clone(&all), Arc::clone(&end));
                tokio::spawn(async move {
                    serve(stream, acceptor, &parts, then, &all, &end).await;
                });
            }
        });
        Self {
            http,
            address: Address::parse(&format!("https://localhost:{port}/order?a=b")).unwrap(),
            heard,
            done,
        }
    }

    async fn get(&self) -> Result<Answer, Failure> {
        self.http.send(Method::GET, &self.address, None, None).await
    }

    fn heard(&self) -> Vec<String> {
        self.heard.lock().unwrap().clone()
    }
}

async fn serve(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    parts: &[Vec<u8>],
    then: Then,
    heard: &Mutex<Vec<String>>,
    done: &Notify,
) {
    stream.set_nodelay(true).unwrap();
    if then == Then::Hang {
        return;
    }
    if then == Then::Mute {
        done.notify_one();
        sleep(Duration::from_secs(3600)).await;
    }
    let Ok(mut stream) = acceptor.accept(stream).await else {
        return;
    };
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    if then == Then::Leave {
        let _ = stream.shutdown().await;
        return;
    }
    let request = request(&mut stream).await;
    heard.lock().unwrap().push(request);
    for part in parts {
        // Pitu may have closed the connection already.
        if stream.write_all(part).await.is_err() || stream.flush().await.is_err() {
            return;
        }
        // So that parts arrive one by one.
        tokio::task::yield_now().await;
    }
    done.notify_one();
    match then {
        Then::Close => stream.shutdown().await.unwrap_or_default(),
        Then::Stay => sleep(Duration::from_secs(3600)).await,
        _ => {}
    }
}

/// A whole request.
async fn request(stream: &mut TlsStream<TcpStream>) -> String {
    let mut bytes = Vec::new();
    loop {
        let text = String::from_utf8(bytes.clone()).unwrap();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.split("\r\ncontent-length: ").nth(1);
            let length = length.map_or(0, |rest| rest.lines().next().unwrap().parse().unwrap());
            if body.len() >= length {
                return text;
            }
        }
        if stream.read_buf(&mut bytes).await.unwrap_or(0) == 0 {
            return text;
        }
    }
}

/// The status and the body, or why there is no answer.
fn short(answer: Result<Answer, Failure>) -> Result<(u16, String), String> {
    let answer = answer.map_err(|failure| failure.why)?;
    let body = String::from_utf8(answer.body).unwrap();
    Ok((answer.status.as_u16(), body))
}

const CLOSED: &str = "connection closed before message completed";
const BROKEN: &str = "connection error";
const BODY: &str = "error reading a body from connection";

#[tokio::test]
async fn an_answer_is_read_in_every_form_whole_and_byte_by_byte() {
    for (text, then, status, body) in [
        // The connection stays open, and Pitu does not wait for its end.
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab",
            Then::Stay,
            200,
            "ab",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;x=y\r\nab\r\n1\r\nc\r\n0\r\nd: e\r\n\r\n",
            Then::Stay,
            200,
            "abc",
        ),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: a\r\n\r\n\
             HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nab",
            Then::Stay,
            201,
            "ab",
        ),
        ("HTTP/1.1 204 No Content\r\n\r\n", Then::Stay, 204, ""),
        (
            "HTTP/1.1 429\r\nContent-Length: 0\r\n\r\n",
            Then::Stay,
            429,
            "",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab",
            Then::Cut,
            200,
            "ab",
        ),
        // Only the end of the connection ends these.
        ("HTTP/1.1 200 OK\r\n\r\nab", Then::Close, 200, "ab"),
        ("HTTP/1.0 500 X\r\n\r\nab", Then::Close, 500, "ab"),
    ] {
        let bytes: Vec<_> = text.as_bytes().chunks(1).collect();
        for parts in [&[text.as_bytes()][..], &bytes] {
            let issuer = Issuer::start(&["localhost"], parts, then).await;
            let answer = short(issuer.get().await);
            assert_eq!(answer, Ok((status, body.to_owned())), "{text}");
        }
    }
}

#[tokio::test]
async fn a_bad_answer_says_why() {
    // The issuer closed before the request left. On a socket that is a matter of luck.
    assert_eq!(why(&Error::Unsent), CLOSED);
    let many = format!("HTTP/1.1 200 OK\r\n{}\r\n", "a: b\r\n".repeat(101));
    let large = format!("HTTP/1.1 200 OK\r\na: {}", "b".repeat(HEADER_BYTES));
    let interim = "HTTP/1.1 100 Continue\r\n\r\n";
    for (text, then, why) in [
        // The connection ends at each stage.
        ("", Then::Leave, CLOSED),
        ("", Then::Close, CLOSED),
        ("", Then::Cut, BROKEN),
        ("HTTP/1.1 20", Then::Close, CLOSED),
        ("HTTP/1.1 200 OK\r\nContent-Le", Then::Close, CLOSED),
        (interim, Then::Close, CLOSED),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab",
            Then::Close,
            BODY,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab",
            Then::Cut,
            BODY,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n",
            Then::Close,
            BODY,
        ),
        // Somebody on the way could have cut this one short.
        ("HTTP/1.1 200 OK\r\n\r\nab", Then::Cut, BODY),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nab",
            Then::Stay,
            BODY,
        ),
        (
            "SSH-2.0-OpenSSH\r\n",
            Then::Stay,
            "invalid HTTP status line",
        ),
        (
            "HTTP/2.0 200 OK\r\n\r\n",
            Then::Stay,
            "invalid HTTP status line",
        ),
        (
            "HTTP/1.1 200 OK\r\nno colon\r\n\r\n",
            Then::Stay,
            "invalid HTTP header parsed",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n",
            Then::Stay,
            "invalid content-length parsed",
        ),
        (
            "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            Then::Stay,
            "unexpected transfer-encoding parsed",
        ),
        (&many, Then::Stay, "message head is too large"),
        (&large, Then::Stay, "message head is too large"),
    ] {
        let issuer = Issuer::start(&["localhost"], &[text.as_bytes()], then).await;
        let answer = short(issuer.get().await);
        assert_eq!(answer, Err(format!("localhost: {why}")), "{text:.60}");
    }
}

/// These can be read in two ways, or nobody asked for them.
#[tokio::test]
async fn an_unclear_answer_is_refused() {
    for (text, why) in [
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n",
            "the answer was refused: the body has a length and a transfer coding",
        ),
        (
            "HTTP/1.1 200 OK\nContent-Length: 0\n\n",
            "the answer was refused: a line does not end in CR LF",
        ),
        (
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: a\r\n\r\n",
            "the answer was refused: nobody asked to switch to this protocol",
        ),
    ] {
        let issuer = Issuer::start(&["localhost"], &[text.as_bytes()], Then::Stay).await;
        let answer = short(issuer.get().await);
        assert_eq!(answer, Err(format!("localhost: {why}")), "{text}");
    }
}

#[tokio::test]
async fn an_answer_has_a_largest_size_in_every_form() {
    for (size, fits) in [(MOST_BYTES, true), (MOST_BYTES + 1, false)] {
        let body = "a".repeat(size);
        for (text, then) in [
            (
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n{body}"),
                Then::Stay,
            ),
            (
                format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{size:x}\r\n{body}\r\n0\r\n\r\n"
                ),
                Then::Stay,
            ),
            (format!("HTTP/1.1 200 OK\r\n\r\n{body}"), Then::Close),
        ] {
            let issuer = Issuer::start(&["localhost"], &[text.as_bytes()], then).await;
            let answer = short(issuer.get().await).map(|(_, body)| body.len());
            let expected = if fits {
                Ok(size)
            } else {
                Err("localhost: length limit exceeded".to_owned())
            };
            assert_eq!(answer, expected, "{text:.60}");
        }
    }
}

#[tokio::test]
async fn an_issuer_that_says_nothing_more_is_left_after_a_while() {
    for (text, then) in [
        ("", Then::Mute),
        ("", Then::Stay),
        ("HTTP/1.1 100 Continue\r\n\r\n", Then::Stay),
        ("HTTP/1.1 200 OK\r\nContent-Le", Then::Stay),
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", Then::Stay),
        ("HTTP/1.1 200 OK\r\n\r\nab", Then::Stay),
    ] {
        let issuer = Issuer::start(&["localhost"], &[text.as_bytes()], then).await;
        let silence = async {
            let _ = timeout(LIMIT / 2, issuer.done.notified()).await;
            // From here on nobody has anything to do, so the clock jumps.
            pause();
        };
        let start = Instant::now();
        // The limit below only ends a test that would hang.
        let asked = timeout(2 * LIMIT, issuer.get());
        let (answer, ()) = tokio::join!(asked, silence);
        tokio::time::resume();
        let why = "localhost: no answer within 30 seconds".to_owned();
        assert_eq!(answer.map(short), Ok(Err(why)), "{text}");
        assert!(start.elapsed() >= LIMIT, "{text}");
    }
}

#[tokio::test]
async fn an_issuer_with_a_wrong_certificate_hears_nothing() {
    let answer = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".as_bytes();
    let good = Issuer::start(&["localhost"], &[answer], Then::Close).await;
    let other = Issuer::start(&["example.com"], &[answer], Then::Close).await;
    let mut stranger = Issuer::start(&["localhost"], &[answer], Then::Close).await;
    stranger.http = good.http.clone();
    for (issuer, reason) in [
        (&other, "certificate not valid for name \"localhost\""),
        // Its authority has the name of the trusted one, and another key.
        (&stranger, "invalid peer certificate: BadSignature"),
    ] {
        let why = short(issuer.get().await).unwrap_err();
        assert!(why.starts_with("localhost: no TLS connection: "), "{why}");
        assert!(why.contains(reason), "{why}");
        assert_eq!(issuer.heard(), [""; 0]);
    }
    assert_eq!(short(good.get().await), Ok((200, String::new())));
}

#[tokio::test]
async fn every_request_is_whole_and_has_a_connection_of_its_own() {
    let answer =
        "HTTP/1.1 200 OK\r\nReplay-Nonce: n\r\nLink: a\r\nLink: b\r\nContent-Length: 2\r\n\r\nab";
    // The issuer closes after each answer, breaks the line, or would take more requests. It
    // reads one request from each connection.
    for then in [Then::Close, Then::Cut, Then::Stay] {
        let issuer = Issuer::start(&["localhost"], &[answer.as_bytes()], then).await;
        let head = issuer.http.send(Method::HEAD, &issuer.address, None, None);
        let head = head.await.unwrap();
        assert_eq!(head.header("replay-nonce"), Some("n"));
        assert_eq!(head.headers.get_all("link").iter().count(), 2);
        // An answer to HEAD ends with its head, whatever follows.
        assert_eq!(short(Ok(head)), Ok((200, String::new())));

        let large = "x".repeat(100_000);
        let kind = HeaderValue::from_static("application/jose+json");
        let content = Some((header::CONTENT_TYPE, kind, large.clone()));
        let accept = Some(HeaderValue::from_static(
            "application/pem-certificate-chain",
        ));
        let post = issuer
            .http
            .send(Method::POST, &issuer.address, content, accept);
        assert_eq!(short(post.await), Ok((200, "ab".to_owned())));

        let host = issuer.address.0.authority().unwrap();
        let common = format!("host: {host}\r\nuser-agent: {AGENT}\r\nconnection: close\r\n");
        let expected = [
            format!("HEAD /order?a=b HTTP/1.1\r\n{common}\r\n"),
            format!(
                "POST /order?a=b HTTP/1.1\r\n{common}content-type: application/jose+json\r\n\
                 accept: application/pem-certificate-chain\r\ncontent-length: 100000\r\n\r\n{large}"
            ),
        ];
        assert_eq!(issuer.heard(), expected);
    }
}
