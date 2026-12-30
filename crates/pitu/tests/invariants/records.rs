//! What must hold for any TLS client, however hostile.
//!
//! The tests in `records.rs` and the fuzz targets `records` and `handshake`
//! share these checks. Randomness, key exchange and signatures are fixed, so an
//! input always does the same, and a client can seal whatever it wants with the
//! right keys.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{ErrorKind, IoSlice, Read};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll, Wake};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::hkdf::{HKDF_SHA384, KeyType, Prk};
use pitu::records::Records;
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    ActiveKeyExchange, CryptoProvider, GetRandomFailed, SecureRandom, SharedSecret,
    SupportedKxGroup, aws_lc_rs as provider,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, Signer, SigningKey};
use rustls::version::{TLS12, TLS13};
use rustls::{
    ClientConfig, ClientConnection, ConnectionTrafficSecrets, DigitallySignedStruct, Error, KeyLog,
    NamedGroup, ServerConfig, SignatureAlgorithm, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const TEXT: u8 = 23;
/// The most text in one record.
const RECORD: usize = 16 * 1024;

/// Cryptography without chance and without secrets.
#[derive(Debug)]
struct Fixed;

impl SecureRandom for Fixed {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), GetRandomFailed> {
        bytes.fill(0x42);
        Ok(())
    }
}

impl SupportedKxGroup for Fixed {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        Ok(Box::new(Self))
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

impl ActiveKeyExchange for Fixed {
    fn complete(self: Box<Self>, _: &[u8]) -> Result<SharedSecret, Error> {
        Ok(SharedSecret::from(&[7; 32][..]))
    }

    fn pub_key(&self) -> &[u8] {
        &[9; 32]
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

impl SigningKey for Fixed {
    fn choose_scheme(&self, _: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        Some(Box::new(Self))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

impl Signer for Fixed {
    fn sign(&self, _: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(vec![5; 64])
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

impl ResolvesServerCert for Fixed {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let certificate = CertificateDer::from(vec![3; 200]);
        Some(Arc::new(CertifiedKey::new(
            vec![certificate],
            Arc::new(Self),
        )))
    }
}

impl ServerCertVerifier for Fixed {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// The secrets of the last handshake, which are those of every handshake.
#[derive(Debug, Default)]
struct Secrets(Mutex<HashMap<String, Vec<u8>>>);

impl KeyLog for Secrets {
    fn log(&self, label: &str, _: &[u8], secret: &[u8]) {
        let mut secrets = self.0.lock().unwrap();
        secrets.insert(label.to_owned(), secret.to_vec());
    }
}

struct Settings {
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
    secrets: Arc<Secrets>,
}

impl Settings {
    fn new(old: bool) -> Self {
        let versions = if old { &[&TLS12] } else { &[&TLS13] };
        let provider = Arc::new(CryptoProvider {
            kx_groups: vec![&Fixed],
            secure_random: &Fixed,
            ..provider::default_provider()
        });
        let secrets = Arc::new(Secrets::default());
        let mut client = ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(versions)
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Fixed))
            .with_no_client_auth();
        client.key_log = Arc::clone(&secrets) as Arc<dyn KeyLog>;
        client.enable_secret_extraction = true;
        client.resumption = Resumption::disabled();
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13, &TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Fixed));
        Self {
            client: Arc::new(client),
            server: Arc::new(server),
            secrets,
        }
    }

    fn secret(&self, label: &str) -> Vec<u8> {
        self.secrets.0.lock().unwrap()[label].clone()
    }
}

static NEW: LazyLock<Settings> = LazyLock::new(|| Settings::new(false));
static OLD: LazyLock<Settings> = LazyLock::new(|| Settings::new(true));

fn settings(old: bool) -> &'static Settings {
    if old { &OLD } else { &NEW }
}

/// Seals records for the server.
pub struct Keys {
    key: LessSafeKey,
    iv: Vec<u8>,
    number: u64,
    /// Where the next keys come from. TLS 1.2 has none.
    secret: Option<Vec<u8>>,
}

struct Size(usize);

impl KeyType for Size {
    fn len(&self) -> usize {
        self.0
    }
}

/// `HKDF-Expand-Label`. See RFC 8446, section 7.1.
fn expand(secret: &[u8], label: &str, size: usize) -> Vec<u8> {
    let label = [b"tls13 ", label.as_bytes()].concat();
    let sizes = [0, u8::try_from(size).unwrap()];
    let info = [
        &sizes[..],
        &[u8::try_from(label.len()).unwrap()],
        &label,
        &[0],
    ];
    let mut bytes = vec![0; size];
    Prk::new_less_safe(HKDF_SHA384, secret)
        .expand(&info, Size(size))
        .unwrap()
        .fill(&mut bytes)
        .unwrap();
    bytes
}

impl Keys {
    fn sealing(key: &[u8]) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap())
    }

    fn of(secret: Vec<u8>) -> Self {
        Self {
            key: Self::sealing(&expand(&secret, "key", 32)),
            iv: expand(&secret, "iv", 12),
            number: 0,
            secret: Some(secret),
        }
    }

    /// The keys after a finished handshake.
    fn finished(old: bool) -> Self {
        // A client gives away its keys or stays a client, and this one is spare.
        static SPARE: LazyLock<(Vec<u8>, Vec<u8>, u64)> = LazyLock::new(|| {
            let (_, _, client) = connect(true);
            let (number, secrets) = client.dangerous_extract_secrets().unwrap().tx;
            let ConnectionTrafficSecrets::Aes256Gcm { key, iv } = secrets else {
                panic!("another cipher");
            };
            (key.as_ref().to_vec(), iv.as_ref()[..4].to_vec(), number)
        });
        if old {
            let (key, iv, number) = &*SPARE;
            return Self {
                key: Self::sealing(key),
                iv: iv.clone(),
                number: *number,
                secret: None,
            };
        }
        Self::of(settings(false).secret("CLIENT_TRAFFIC_SECRET_0"))
    }

    /// Use new keys from now on.
    fn next(&mut self) {
        if let Some(secret) = &self.secret {
            *self = Self::of(expand(secret, "traffic upd", 48));
        }
    }

    /// One record. See RFC 8446, section 5.2, and RFC 5288, section 3.
    pub fn seal(&mut self, kind: u8, content: &[u8]) -> Vec<u8> {
        let number = self.number.to_be_bytes();
        self.number += 1;
        let size = |more: usize| u16::try_from(content.len() + more).unwrap().to_be_bytes();
        let mut nonce = [0; 12];
        nonce[..self.iv.len()].copy_from_slice(&self.iv);
        for (byte, number) in nonce[4..].iter_mut().zip(number) {
            *byte ^= number;
        }
        let nonce = Nonce::assume_unique_for_key(nonce);
        let (mut record, mut sealed, more);
        if self.secret.is_some() {
            let length = size(17);
            record = vec![TEXT, 3, 3, length[0], length[1]];
            more = record.clone();
            sealed = [content, &[kind]].concat();
        } else {
            let (length, plain) = (size(24), size(0));
            record = vec![kind, 3, 3, length[0], length[1]];
            more = [&number[..], &[kind, 3, 3], &plain].concat();
            record.extend(number);
            sealed = content.to_vec();
        }
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(more), &mut sealed)
            .unwrap();
        record.append(&mut sealed);
        record
    }
}

/// The network between a client and Pitu.
struct Wire {
    incoming: VecDeque<u8>,
    /// The most that one read returns.
    part: usize,
    /// The client sends nothing more.
    ended: bool,
    outgoing: Vec<u8>,
    /// How much the client still takes.
    room: usize,
    /// Who would be woken.
    reader: bool,
    writer: bool,
}

#[derive(Clone)]
struct Pipe(Rc<RefCell<Wire>>);

/// Whether a connection asked for another poll by itself.
#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl AsyncRead for Pipe {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        reader: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let mut wire = self.0.borrow_mut();
        if wire.incoming.is_empty() && !wire.ended {
            wire.reader = true;
            return Poll::Pending;
        }
        let size = wire.incoming.len().min(wire.part).min(reader.remaining());
        let bytes: Vec<u8> = wire.incoming.drain(..size).collect();
        reader.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let mut wire = self.0.borrow_mut();
        let size = bytes.len().min(wire.room);
        if size == 0 && !bytes.is_empty() {
            wire.writer = true;
            return Poll::Pending;
        }
        wire.room -= size;
        wire.outgoing.extend_from_slice(&bytes[..size]);
        Poll::Ready(Ok(size))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl Pipe {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Wire {
            incoming: VecDeque::new(),
            part: usize::MAX,
            ended: false,
            outgoing: Vec::new(),
            room: usize::MAX,
            reader: false,
            writer: false,
        })))
    }

    fn send(&self, bytes: &[u8]) {
        let mut wire = self.0.borrow_mut();
        if !wire.ended {
            wire.incoming.extend(bytes);
        }
    }

    /// Poll once. What waits has to be woken by the side that it waits for.
    fn poll<T>(&self, poll: impl FnOnce(&mut Context<'_>) -> Poll<T>) -> Option<T> {
        {
            let mut wire = self.0.borrow_mut();
            (wire.reader, wire.writer) = (false, false);
        }
        let woken = Arc::new(Woken::default());
        let done = poll(&mut Context::from_waker(&Arc::clone(&woken).into()));
        let wire = self.0.borrow();
        match done {
            Poll::Ready(done) => Some(done),
            Poll::Pending => {
                let is_awake = woken.0.load(Ordering::Relaxed);
                let is_woken = is_awake || wire.reader || wire.writer;
                assert!(is_woken, "nobody wakes this connection");
                None
            }
        }
    }
}

/// A finished handshake between Pitu and a real client.
fn connect(old: bool) -> (Records<Pipe>, Pipe, ClientConnection) {
    let settings = settings(old);
    let name = "example.com".try_into().unwrap();
    let mut client = ClientConnection::new(Arc::clone(&settings.client), name).unwrap();
    let pipe = Pipe::new();
    let mut accept = std::pin::pin!(Records::accept(pipe.clone(), |_| {
        Some(Arc::clone(&settings.server))
    }));
    loop {
        let mut bytes = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut bytes).unwrap();
        }
        pipe.send(&bytes);
        let done = pipe.poll(|cx| accept.as_mut().poll(cx));
        let answer = std::mem::take(&mut pipe.0.borrow_mut().outgoing);
        let mut answer = &answer[..];
        while !answer.is_empty() {
            client.read_tls(&mut answer).unwrap();
            client.process_new_packets().unwrap();
        }
        if let Some(server) = done {
            return (server.unwrap(), pipe, client);
        }
    }
}

/// Reads an input as a list of steps. What is missing is zero.
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> u8 {
        let Some((&first, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        first
    }

    fn size(&mut self) -> usize {
        usize::from(u16::from_be_bytes([self.byte(), self.byte()]))
    }

    fn bytes(&mut self) -> &'a [u8] {
        let size = usize::from(self.byte()).min(self.0.len());
        let (now, later) = self.0.split_at(size);
        self.0 = later;
        now
    }
}

/// What a client did and got, to compare with what Pitu says.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each says something else about the client"
)]
struct Session {
    server: Records<Pipe>,
    pipe: Pipe,
    client: ClientConnection,
    keys: Keys,
    /// Text that Pitu may receive, and what it received.
    sent: Vec<u8>,
    received: Vec<u8>,
    /// Text that Pitu wrote, and what the client could read.
    written: Vec<u8>,
    arrived: Vec<u8>,
    /// Nothing in this order is against the rules.
    correct: bool,
    /// Nothing that follows is text of this client.
    over: bool,
    updates: u8,
    /// Pitu saw an error, saw the end, or said goodbye.
    broken: bool,
    ended: bool,
    closed: bool,
    /// The client cannot follow any more.
    lost: bool,
}

impl Session {
    fn new(old: bool) -> Self {
        let (server, pipe, client) = connect(old);
        Self {
            server,
            pipe,
            client,
            keys: Keys::finished(old),
            sent: Vec::new(),
            received: Vec::new(),
            written: Vec::new(),
            arrived: Vec::new(),
            correct: true,
            over: false,
            updates: 0,
            broken: false,
            ended: false,
            closed: false,
            lost: false,
        }
    }

    fn seal(&mut self, kind: u8, content: &[u8]) {
        let record = self.keys.seal(kind, content);
        self.pipe.send(&record);
        // In TLS 1.3 zeros are padding, and the type is the last byte before them.
        let (kind, content) = match content.iter().rposition(|&byte| byte != 0) {
            Some(last) if kind == 0 && self.keys.secret.is_some() => {
                (content[last], &content[..last])
            }
            _ => (kind, content),
        };
        match kind {
            TEXT => {
                // rustls counts records without text.
                self.correct &= (1..=RECORD).contains(&content.len()) && !self.over;
                if !self.over {
                    self.sent.extend_from_slice(content);
                }
            }
            // A goodbye. Its level means nothing in TLS 1.3.
            ALERT if matches!(content, [1 | 2, 0]) => {
                self.correct = false;
                self.over = true;
            }
            _ => self.correct = false,
        }
    }

    /// Bytes that no key fits.
    fn send_raw(&mut self, bytes: &[u8]) {
        self.correct = false;
        self.over |= !bytes.is_empty();
        self.pipe.send(bytes);
    }

    fn update_keys(&mut self, asks: bool) {
        self.updates = self.updates.saturating_add(1);
        let correct = self.correct && self.updates < 32 && self.keys.secret.is_some();
        self.seal(HANDSHAKE, &[24, 0, 0, 1, u8::from(asks)]);
        self.correct = correct;
        self.keys.next();
    }

    fn read(&mut self, size: usize) -> bool {
        let mut room = vec![0; size];
        let mut reader = ReadBuf::new(&mut room);
        let server = Pin::new(&mut self.server);
        let Some(done) = self.pipe.poll(|cx| server.poll_read(cx, &mut reader)) else {
            assert!(!self.broken, "a broken connection waits for more");
            return false;
        };
        let text = reader.filled();
        self.received.extend_from_slice(text);
        assert!(self.sent.starts_with(&self.received), "text of nobody");
        match done {
            Ok(()) => {
                assert!(!self.broken, "a broken connection goes on");
                self.ended |= text.is_empty() && size > 0;
                assert!(
                    !self.ended || self.over || self.closed,
                    "an end without a goodbye"
                );
                !text.is_empty()
            }
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
                assert!(self.pipe.0.borrow().ended && !self.broken);
                false
            }
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
                assert!(!self.correct, "{error}");
                self.broken = true;
                false
            }
        }
    }

    fn write(&mut self, sizes: &[usize]) {
        let first = self.written.len();
        // The place of each byte shows if one is lost.
        let text: Vec<u8> = (first..first + sizes.iter().sum::<usize>())
            .map(|place| u8::try_from(place % 251).unwrap())
            .collect();
        let mut rest = &text[..];
        let parts: Vec<_> = sizes
            .iter()
            .map(|&size| {
                let (now, later) = rest.split_at(size);
                rest = later;
                IoSlice::new(now)
            })
            .collect();
        let server = Pin::new(&mut self.server);
        match self.pipe.poll(|cx| server.poll_write_vectored(cx, &parts)) {
            None => assert!(!self.broken && !self.closed),
            Some(Ok(taken)) => {
                assert!(!self.broken && !self.closed, "text after the end");
                assert!(taken > 0 || text.is_empty());
                self.written.extend_from_slice(&text[..taken]);
            }
            Some(Err(error)) => assert!(self.broken || self.closed, "{error}"),
        }
    }

    fn flush(&mut self) -> bool {
        let server = Pin::new(&mut self.server);
        let done = self.pipe.poll(|cx| server.poll_flush(cx));
        self.follow();
        let Some(done) = done else { return false };
        done.unwrap();
        if !self.lost {
            assert!(self.arrived == self.written, "text is missing");
        }
        true
    }

    fn shut(&mut self) {
        self.closed = true;
        let server = Pin::new(&mut self.server);
        if let Some(done) = self.pipe.poll(|cx| server.poll_shutdown(cx)) {
            done.unwrap();
        }
    }

    /// Let the client read what arrived.
    fn follow(&mut self) {
        let bytes = std::mem::take(&mut self.pipe.0.borrow_mut().outgoing);
        let mut bytes = &bytes[..];
        while !bytes.is_empty() && !self.lost {
            self.client.read_tls(&mut bytes).unwrap();
            if let Err(error) = self.client.process_new_packets() {
                // Pitu tells a client that breaks the rules.
                assert!(!self.correct, "{error}");
                self.lost = true;
            }
            let mut text = [0; 4096];
            while let Ok(size @ 1..) = self.client.reader().read(&mut text) {
                self.arrived.extend_from_slice(&text[..size]);
            }
        }
        assert!(
            self.written.starts_with(&self.arrived),
            "changed on its way"
        );
    }

    fn step(&mut self, input: &mut Input<'_>) {
        match input.byte() % 16 {
            0 | 1 => {
                let text = input.bytes();
                self.seal(TEXT, text);
            }
            2 => {
                // Some are one byte too long.
                let text = vec![input.byte(); input.size() % (RECORD + 2)];
                self.seal(TEXT, &text);
            }
            3 => {
                let kind = input.byte();
                let content = input.bytes();
                self.seal(kind, content);
            }
            4 => {
                let content = input.bytes();
                self.seal(HANDSHAKE, content);
            }
            5 => self.update_keys(input.byte() % 2 == 1),
            6 => {
                let alert = [input.byte(), input.byte()];
                self.seal(ALERT, &alert);
            }
            7 => {
                let bytes = input.bytes();
                self.send_raw(bytes);
            }
            8 => {
                let text = input.bytes();
                let mut record = self.keys.seal(TEXT, text);
                let at = input.size() % record.len();
                record[at] ^= input.byte().max(1);
                // rustls does not look at the outer type and version, which say
                // nothing in TLS 1.3. The text is still the client's own.
                if at < 3 && !self.over {
                    self.sent.extend_from_slice(text);
                    self.correct = false;
                    self.pipe.send(&record);
                    return;
                }
                self.send_raw(&record);
            }
            9 | 10 => {
                self.read(1 + usize::from(input.byte()) * 64);
            }
            11 | 12 => {
                let sizes: Vec<_> = (0..=input.byte() % 4)
                    .map(|_| input.size().saturating_mul(2))
                    .collect();
                self.write(&sizes);
            }
            13 => {
                let part = input.size();
                self.pipe.0.borrow_mut().part = part.max(1);
            }
            14 => {
                let room = input.size();
                self.pipe.0.borrow_mut().room = room;
                self.flush();
            }
            _ => match input.byte() % 4 {
                0 => {
                    self.correct = false;
                    self.pipe.0.borrow_mut().ended = true;
                }
                1 => self.shut(),
                _ => {
                    self.flush();
                }
            },
        }
    }

    /// Everything that is on its way arrives.
    fn finish(&mut self) {
        {
            let mut wire = self.pipe.0.borrow_mut();
            wire.room = usize::MAX;
            wire.part = wire.part.max(512);
        }
        while self.read(RECORD) {}
        if self.correct && !self.closed {
            assert!(self.received == self.sent, "text is missing");
        }
        assert!(self.flush());
        self.shut();
        self.follow();
    }
}

/// What became of the steps of a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// All of its text arrived.
    Served,
    /// Pitu ended the connection, because the client broke the rules.
    Refused,
    /// Something else, such as a goodbye.
    Other,
}

/// Check the steps of a client after its handshake.
pub fn check_records(input: &[u8]) -> Outcome {
    let mut input = Input(input);
    let mut session = Session::new(input.byte() % 2 == 1);
    while !input.0.is_empty() {
        session.step(&mut input);
    }
    session.finish();
    match (session.correct, session.broken) {
        (true, _) => Outcome::Served,
        (_, true) => Outcome::Refused,
        _ => Outcome::Other,
    }
}

/// The bytes of a client during a handshake without errors, for seeds.
#[allow(dead_code, reason = "only the tests write seeds")]
pub fn handshake(old: bool) -> Vec<u8> {
    let settings = settings(old);
    let name = "example.com".try_into().unwrap();
    let mut client = ClientConnection::new(Arc::clone(&settings.client), name).unwrap();
    let mut server = rustls::ServerConnection::new(Arc::clone(&settings.server)).unwrap();
    let mut sent = Vec::new();
    while client.is_handshaking() || client.wants_write() {
        let mut bytes = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut bytes).unwrap();
        }
        sent.extend_from_slice(&bytes);
        let mut bytes = &bytes[..];
        while !bytes.is_empty() {
            server.read_tls(&mut bytes).unwrap();
            server.process_new_packets().unwrap();
        }
        let mut answer = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut answer).unwrap();
        }
        let mut answer = &answer[..];
        while !answer.is_empty() {
            client.read_tls(&mut answer).unwrap();
            client.process_new_packets().unwrap();
        }
    }
    sent
}

/// The last message of a client in TLS 1.3, for `check_handshake`.
#[allow(dead_code, reason = "only the tests write seeds")]
pub fn finished() -> Vec<u8> {
    let sent = handshake(false);
    // Its type and 48 bytes of a hash, with a type and a tag around them.
    let start = sent.len() - (4 + 48 + 1 + 16);
    let keys = Keys::of(settings(false).secret("CLIENT_HANDSHAKE_TRAFFIC_SECRET"));
    let nonce = Nonce::try_assume_unique_for_key(&keys.iv).unwrap();
    let mut message = sent[start..].to_vec();
    let more = Aad::from(&sent[start - 5..start]);
    let message = keys.key.open_in_place(nonce, more, &mut message).unwrap();
    message[..message.len() - 1].to_vec()
}

/// Check a handshake. The first byte says how the bytes after it are cut, and
/// whether they are the content of records that are sealed after a correct first
/// message.
///
/// Returns whether Pitu accepted the client.
pub fn check_handshake(input: &[u8]) -> bool {
    static HELLO: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let name = "example.com".try_into().unwrap();
        let mut client = ClientConnection::new(Arc::clone(&NEW.client), name).unwrap();
        let mut hello = Vec::new();
        client.write_tls(&mut hello).unwrap();
        // The secrets are there after the first whole handshake.
        connect(false);
        hello
    });
    let mut input = Input(input);
    let first = input.byte();
    let pipe = Pipe::new();
    if first >= 128 {
        let hello = &*HELLO;
        let mut keys = Keys::of(settings(false).secret("CLIENT_HANDSHAKE_TRAFFIC_SECRET"));
        pipe.send(hello);
        while !input.0.is_empty() {
            let kind = input.byte();
            let record = keys.seal(kind, input.bytes());
            pipe.send(&record);
        }
    } else {
        pipe.send(input.0);
    }
    {
        let mut wire = pipe.0.borrow_mut();
        wire.part = match first % 64 {
            0 => usize::MAX,
            part => usize::from(part),
        };
        wire.ended = true;
        wire.room = if first % 128 < 64 { usize::MAX } else { 100 };
    }
    let mut accept = pin!(Records::accept(pipe.clone(), |hello| {
        // What Pitu looks at.
        let _ = (hello.server_name(), hello.named_groups());
        Some(Arc::clone(&NEW.server))
    }));
    let done = loop {
        if let Some(done) = pipe.poll(|cx| accept.as_mut().poll(cx)) {
            break done;
        }
        // It waits only for a client that takes too little.
        let mut wire = pipe.0.borrow_mut();
        assert!(wire.writer && wire.room == 0, "waits without a reason");
        wire.room = 100;
    };
    let Ok(mut server) = done else { return false };
    pipe.0.borrow_mut().room = usize::MAX;
    // What follows is a goodbye, an end or an error, but no wait.
    let mut room = [0; 100];
    loop {
        let mut reader = ReadBuf::new(&mut room);
        let read = pipe.poll(|cx| Pin::new(&mut server).poll_read(cx, &mut reader));
        if read.unwrap().is_err() || reader.filled().is_empty() {
            return true;
        }
    }
}
