//! TLS on a socket, without buffers that belong to a connection.
//!
//! rustls can also keep its buffers itself, and then a connection holds 4 KiB of
//! them for as long as it lives. Here all connections of a core share one set,
//! which they need only while they are polled. A connection keeps what is not
//! finished: a part of a record, text that nobody read yet, and records that the
//! socket has no room for.

use std::cell::RefCell;
use std::fmt;
use std::future::poll_fn;
use std::io::{self, ErrorKind, IoSlice};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use rustls::ServerConfig;
use rustls::server::{Acceptor, ClientHello, UnbufferedServerConnection};
use rustls::unbuffered::{ConnectionState, EncodeError, EncodeTlsData, UnbufferedStatus};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The most text in one record.
const RECORD: usize = 16 * 1024;
/// The most text that is encrypted at once, so that a large part of an answer
/// needs one system call.
const MOST: usize = 4 * RECORD;
/// The largest record on the wire. See RFC 5246, section 6.2.3.
const LARGEST: usize = RECORD + 2048 + 5;
/// The most that may wait for the rest of a message, as in rustls itself.
const UNFINISHED: usize = 0xffff;
/// Room for what encryption adds to [`MOST`], and for a change of keys.
const EXTRA: usize = 2048;

/// Buffers that hold nothing between two polls.
struct Shared {
    incoming: Vec<u8>,
    text: Vec<u8>,
    outgoing: Vec<u8>,
}

thread_local! {
    static SHARED: RefCell<Shared> = RefCell::new(Shared {
        incoming: vec![0; UNFINISHED + LARGEST],
        text: vec![0; RECORD],
        outgoing: vec![0; MOST + EXTRA],
    });
}

/// The server's end of a TLS connection.
pub struct Records<S> {
    socket: S,
    tls: UnbufferedServerConnection,
    /// The start of a record or of a handshake message.
    unfinished: Vec<u8>,
    /// Text from the client that nobody read yet, and how much of it is read.
    text: Vec<u8>,
    read: usize,
    /// Records that the socket did not take yet, and how much of them it took.
    unsent: Vec<u8>,
    sent: usize,
    /// The client said that nothing follows.
    ended: bool,
    /// The same from this side.
    closing: bool,
    /// The client broke the rules, and nothing that it sends is read any more.
    broken: bool,
}

impl<S> fmt::Debug for Records<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Records").finish_non_exhaustive()
    }
}

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, error)
}

/// Append a message of rustls itself to the records that wait.
fn queue<Data>(mut message: EncodeTlsData<'_, Data>, unsent: &mut Vec<u8>) -> io::Result<()> {
    let start = unsent.len();
    let Err(EncodeError::InsufficientSize(size)) = message.encode(&mut []) else {
        return Err(invalid("a TLS message without a length"));
    };
    unsent.resize(start + size.required_size, 0);
    message.encode(&mut unsent[start..]).map_err(invalid)?;
    Ok(())
}

impl<S: AsyncRead + AsyncWrite + Unpin> Records<S> {
    /// Finish a handshake with the settings that `choose` picks for the first
    /// message of the client.
    ///
    /// # Errors
    ///
    /// Returns an error if the client leaves, breaks the rules, or gets no
    /// settings. rustls tells the client the reason where TLS has a word for it.
    pub async fn accept(
        mut socket: S,
        choose: impl FnOnce(&ClientHello<'_>) -> Option<Arc<ServerConfig>>,
    ) -> io::Result<Self> {
        let mut hello = Vec::new();
        let mut acceptor = Acceptor::default();
        let accepted = loop {
            let start = hello.len();
            poll_fn(|cx| receive(&mut socket, cx, &mut hello)).await?;
            let mut part = &hello[start..];
            let accepted = loop {
                if part.is_empty() {
                    break None;
                }
                acceptor.read_tls(&mut part)?;
                match acceptor.accept() {
                    Ok(None) => {}
                    Ok(accepted) => break accepted,
                    Err((error, mut alert)) => {
                        let mut bytes = Vec::new();
                        alert.write_all(&mut bytes)?;
                        // A client that does not take it learns no reason.
                        poll_fn(|cx| Pin::new(&mut socket).poll_write(cx, &bytes)).await?;
                        return Err(invalid(error));
                    }
                }
            };
            if let Some(accepted) = accepted {
                break accepted;
            }
        };
        let settings = choose(&accepted.client_hello()).ok_or(ErrorKind::ConnectionRefused)?;
        drop(accepted);
        // The connection reads the message again, because rustls cannot hand it
        // over to one without buffers.
        let mut records = Self {
            socket,
            tls: UnbufferedServerConnection::new(settings).map_err(invalid)?,
            unfinished: Vec::new(),
            text: Vec::new(),
            read: 0,
            unsent: Vec::new(),
            sent: 0,
            ended: false,
            closing: false,
            broken: false,
        };
        let mut nobody = ReadBuf::new(&mut []);
        let done = records.open(&mut hello, &mut nobody);
        records.finish_alert(&done).await;
        hello.drain(..done?);
        hello.shrink_to_fit();
        records.unfinished = hello;
        loop {
            poll_fn(|cx| records.poll_send(cx)).await?;
            if !records.tls.is_handshaking() {
                return Ok(records);
            }
            let received = poll_fn(|cx| records.poll_records(cx, &mut nobody)).await;
            records.finish_alert(&received).await;
            if received? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// Tell the client why its handshake failed.
    async fn finish_alert<T>(&mut self, result: &io::Result<T>) {
        if result.is_err() {
            let _ = poll_fn(|cx| self.poll_send(cx)).await;
        }
    }

    /// The protocol that both sides agreed on.
    pub fn protocol(&self) -> Option<&[u8]> {
        self.tls.alpn_protocol()
    }

    /// Read from the socket once and work through the records. Returns how many
    /// bytes arrived, and zero at the end.
    fn poll_records(
        &mut self,
        cx: &mut Context<'_>,
        reader: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<usize>> {
        SHARED.with_borrow_mut(|shared| {
            let start = self.unfinished.len();
            if start > UNFINISHED {
                return Poll::Ready(Err(invalid("a TLS message that is too long")));
            }
            let room = &mut shared.incoming[start..start + LARGEST];
            let mut room = ReadBuf::new(room);
            ready!(Pin::new(&mut self.socket).poll_read(cx, &mut room))?;
            let received = room.filled().len();
            if received == 0 {
                return Poll::Ready(Ok(0));
            }
            let records = &mut shared.incoming[..start + received];
            records[..start].copy_from_slice(&self.unfinished);
            let opened = self.open(records, reader);
            if opened.is_err() {
                self.broken = true;
                // The reason is on its way to the client, if it takes it.
                let _ = self.poll_send(cx);
            }
            let rest = &records[opened?..];
            // Nothing after most reads, and then this takes no memory.
            self.unfinished = rest.to_vec();
            Poll::Ready(Ok(received))
        })
    }

    /// Work through complete records. Text goes to `reader` as far as it has
    /// room. Returns how many bytes are done with.
    fn open(&mut self, records: &mut [u8], reader: &mut ReadBuf<'_>) -> io::Result<usize> {
        let mut done = 0;
        loop {
            let UnbufferedStatus { discard, state } =
                self.tls.process_tls_records(&mut records[done..]);
            done += discard;
            match state {
                Ok(ConnectionState::ReadTraffic(mut traffic)) => {
                    while let Some(record) = traffic.next_record() {
                        let record = record.map_err(invalid)?;
                        done += record.discard;
                        let room = if self.text.is_empty() {
                            reader.remaining().min(record.payload.len())
                        } else {
                            0
                        };
                        let (now, later) = record.payload.split_at(room);
                        reader.put_slice(now);
                        self.text.extend_from_slice(later);
                    }
                }
                Ok(ConnectionState::EncodeTlsData(message)) => {
                    queue(message, &mut self.unsent)?;
                }
                Ok(ConnectionState::TransmitTlsData(message)) => message.done(),
                Ok(ConnectionState::PeerClosed) => self.ended = true,
                Ok(
                    ConnectionState::WriteTraffic(_)
                    | ConnectionState::BlockedHandshake
                    | ConnectionState::Closed,
                ) => return Ok(done),
                // Early data is off, so this never happens.
                Ok(_) => return Err(invalid("a TLS state that Pitu does not know")),
                Err(error) => {
                    self.take_alert(&mut records[done..])?;
                    return Err(invalid(error));
                }
            }
        }
    }

    /// Queue what rustls has to say about an error in `records`.
    fn take_alert(&mut self, records: &mut [u8]) -> io::Result<()> {
        // Without something to say it would look at the records again.
        while self.tls.wants_write() {
            let Ok(ConnectionState::EncodeTlsData(message)) =
                self.tls.process_tls_records(records).state
            else {
                break;
            };
            queue(message, &mut self.unsent)?;
        }
        Ok(())
    }

    /// Encrypt `text`, or say goodbye without one. Returns the size of the
    /// records.
    fn seal(&mut self, text: Option<&[u8]>, outgoing: &mut [u8]) -> io::Result<usize> {
        let mut size = 0;
        loop {
            let outgoing = &mut outgoing[size..];
            // rustls remembers how much of a message it has seen, and panics
            // without these bytes. It is done with all that is complete in them.
            let UnbufferedStatus { discard, state } =
                self.tls.process_tls_records(&mut self.unfinished);
            if discard > 0 {
                return Err(invalid("a TLS record that was left behind"));
            }
            match state {
                Ok(ConnectionState::WriteTraffic(mut traffic)) => {
                    let sealed = match text {
                        Some(text) => traffic.encrypt(text, outgoing),
                        None => traffic.queue_close_notify(outgoing),
                    };
                    return Ok(size + sealed.map_err(invalid)?);
                }
                // In its place between the records.
                Ok(ConnectionState::EncodeTlsData(mut message)) => {
                    size += message.encode(outgoing).map_err(invalid)?;
                }
                Ok(ConnectionState::TransmitTlsData(message)) => message.done(),
                Ok(ConnectionState::PeerClosed) => self.ended = true,
                Ok(_) => return Err(ErrorKind::NotConnected.into()),
                Err(error) => return Err(invalid(error)),
            }
        }
    }

    /// Send the records that wait.
    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.sent < self.unsent.len() {
            let rest = &self.unsent[self.sent..];
            let taken = ready!(Pin::new(&mut self.socket).poll_write(cx, rest))?;
            if taken == 0 {
                return Poll::Ready(Err(ErrorKind::WriteZero.into()));
            }
            self.sent += taken;
        }
        if self.sent > 0 {
            self.unsent = Vec::new();
            self.sent = 0;
        }
        Poll::Ready(Ok(()))
    }

    /// Send new records, after those that wait. The socket may take only a part.
    fn send(&mut self, cx: &mut Context<'_>, records: &[u8]) -> io::Result<()> {
        let mut taken = 0;
        if self.unsent.is_empty() {
            while taken < records.len() {
                match Pin::new(&mut self.socket).poll_write(cx, &records[taken..]) {
                    Poll::Ready(Ok(0)) => return Err(ErrorKind::WriteZero.into()),
                    Poll::Ready(more) => taken += more?,
                    Poll::Pending => break,
                }
            }
        }
        self.unsent.extend_from_slice(&records[taken..]);
        Ok(())
    }
}

/// Append what arrives on `socket` to `bytes`.
fn receive<S: AsyncRead + Unpin>(
    socket: &mut S,
    cx: &mut Context<'_>,
    bytes: &mut Vec<u8>,
) -> Poll<io::Result<()>> {
    SHARED.with_borrow_mut(|shared| {
        let mut room = ReadBuf::new(&mut shared.incoming[..LARGEST]);
        ready!(Pin::new(socket).poll_read(cx, &mut room))?;
        if room.filled().is_empty() {
            return Poll::Ready(Err(ErrorKind::UnexpectedEof.into()));
        }
        bytes.extend_from_slice(room.filled());
        Poll::Ready(Ok(()))
    })
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Records<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        reader: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = reader.filled().len();
        if this.broken {
            return Poll::Ready(Err(invalid("the client broke the rules of TLS")));
        }
        loop {
            let waiting = &this.text[this.read..];
            if !waiting.is_empty() {
                let now = waiting.len().min(reader.remaining());
                reader.put_slice(&waiting[..now]);
                this.read += now;
                if this.read == this.text.len() {
                    this.text = Vec::new();
                    this.read = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if this.ended || reader.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            if ready!(this.poll_records(cx, reader))? == 0 {
                // Without a goodbye the client may have been cut off.
                return Poll::Ready(Err(ErrorKind::UnexpectedEof.into()));
            }
            if reader.filled().len() > before {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Records<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        text: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[IoSlice::new(text)])
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.closing || this.broken {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        }
        // A client that is behind gets one record at a time, because the rest
        // would only wait here.
        let most = if this.unsent.is_empty() { MOST } else { RECORD };
        ready!(this.poll_send(cx))?;
        SHARED.with_borrow_mut(|shared| {
            let Shared { text, outgoing, .. } = shared;
            let (mut taken, mut gathered, mut sealed) = (0, 0, 0);
            for (index, part) in parts.iter().enumerate() {
                let mut part = &**part;
                while !part.is_empty() && taken < most {
                    let now;
                    let last = index + 1 == parts.len();
                    if gathered == 0 && (part.len() >= RECORD || last) {
                        // Whole records, or the end, need no copy.
                        let whole = part.len() / RECORD * RECORD;
                        let size = if whole > 0 { whole } else { part.len() };
                        (now, part) = part.split_at(size.min(most - taken));
                        sealed += this.seal(Some(now), &mut outgoing[sealed..])?;
                    } else {
                        let room = (RECORD - gathered).min(most - taken).min(part.len());
                        (now, part) = part.split_at(room);
                        text[gathered..][..room].copy_from_slice(now);
                        gathered += room;
                        if gathered == RECORD {
                            sealed += this.seal(Some(text), &mut outgoing[sealed..])?;
                            gathered = 0;
                        }
                    }
                    taken += now.len();
                }
            }
            if gathered > 0 {
                sealed += this.seal(Some(&text[..gathered]), &mut outgoing[sealed..])?;
            }
            this.send(cx, &outgoing[..sealed])?;
            Poll::Ready(Ok(taken))
        })
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_send(cx))?;
        Pin::new(&mut this.socket).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        // After an error the client got an alert in place of a goodbye.
        if !this.closing && !this.broken {
            this.closing = true;
            let mut goodbye = [0; 256];
            let size = this.seal(None, &mut goodbye)?;
            this.unsent.extend_from_slice(&goodbye[..size]);
        }
        ready!(this.poll_send(cx))?;
        match ready!(Pin::new(&mut this.socket).poll_shutdown(cx)) {
            Err(error) if error.kind() != ErrorKind::NotConnected => Poll::Ready(Err(error)),
            _ => Poll::Ready(Ok(())),
        }
    }
}

#[cfg(test)]
#[path = "../tests/issue/mod.rs"]
mod issue;

#[cfg(test)]
mod tests {
    use ::aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    use rustls::crypto::{CryptoProvider, aws_lc_rs};
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use rustls::{ClientConfig, ConnectionTrafficSecrets, RootCertStore};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
    use tokio_rustls::TlsConnector;

    use super::*;

    const HANDSHAKE: u8 = 22;
    const TEXT: u8 = 23;
    /// A message that asks for new keys, without its last two bytes.
    const HALF: &[u8] = &[24, 0, 0];

    fn provider() -> Arc<CryptoProvider> {
        Arc::new(aws_lc_rs::default_provider())
    }

    /// A client that finished its handshake and now writes records that no
    /// TLS library writes.
    struct Forger {
        socket: DuplexStream,
        key: LessSafeKey,
        iv: [u8; 12],
        number: u64,
    }

    impl Forger {
        async fn connect() -> (Records<DuplexStream>, Self) {
            let (der, certificate, key) = issue::issue(&issue::KINDS[0], &["example.com"]);
            let settings = ServerConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()],
                    PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
                )
                .unwrap();
            let mut roots = RootCertStore::empty();
            roots.add(CertificateDer::from(der)).unwrap();
            let mut config = ClientConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            config.enable_secret_extraction = true;
            let (client, server) = duplex(1 << 16);
            let connector = TlsConnector::from(Arc::new(config));
            let (server, client) = tokio::join!(
                Records::accept(server, |_| Some(Arc::new(settings))),
                connector.connect("example.com".try_into().unwrap(), client),
            );
            let (socket, session) = client.unwrap().into_inner();
            let (number, secrets) = session.dangerous_extract_secrets().unwrap().tx;
            let ConnectionTrafficSecrets::Aes256Gcm { key, iv } = secrets else {
                panic!("another cipher");
            };
            let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key.as_ref()).unwrap());
            let iv = iv.as_ref().try_into().unwrap();
            let forger = Self {
                socket,
                key,
                iv,
                number,
            };
            (server.unwrap(), forger)
        }

        /// See RFC 8446, section 5.2.
        fn record(&mut self, kind: u8, content: &[u8]) -> Vec<u8> {
            let mut nonce = self.iv;
            for (byte, number) in nonce[4..].iter_mut().zip(self.number.to_be_bytes()) {
                *byte ^= number;
            }
            self.number += 1;
            let length = u16::try_from(content.len() + 17).unwrap().to_be_bytes();
            let header = [23, 3, 3, length[0], length[1]];
            let mut sealed = [content, &[kind]].concat();
            self.key
                .seal_in_place_append_tag(
                    Nonce::assume_unique_for_key(nonce),
                    Aad::from(header),
                    &mut sealed,
                )
                .unwrap();
            [&header[..], &sealed].concat()
        }
    }

    async fn read(server: &mut Records<DuplexStream>) -> io::Result<Vec<u8>> {
        let mut text = [0; 100];
        let size = server.read(&mut text).await?;
        Ok(text[..size].to_vec())
    }

    #[tokio::test]
    async fn an_answer_can_leave_while_half_a_message_waits() {
        let (mut server, mut client) = Forger::connect().await;
        let sent = [
            client.record(TEXT, b"hello"),
            client.record(HANDSHAKE, HALF),
        ]
        .concat();
        client.socket.write_all(&sent).await.unwrap();
        assert_eq!(read(&mut server).await.unwrap(), b"hello");
        server.write_all(b"answer").await.unwrap();
        // The keys that this asks for are used for what follows.
        let rest = client.record(HANDSHAKE, &[1, 0]);
        client.socket.write_all(&rest).await.unwrap();
        drop(client.socket);
        let end = read(&mut server).await.unwrap_err();
        assert_eq!(end.kind(), ErrorKind::UnexpectedEof);
        server.shutdown().await.unwrap_err();
    }

    #[tokio::test]
    async fn a_connection_never_goes_on_after_an_error() {
        for wrong in 0..4 {
            for at_once in [false, true] {
                let (mut server, mut client) = Forger::connect().await;
                let mut first = client.record(TEXT, b"hello");
                let mut second = match wrong {
                    // Text inside a message, alone and with a broken record.
                    0 => [client.record(HANDSHAKE, HALF), client.record(TEXT, b"no")].concat(),
                    1 => [client.record(HANDSHAKE, HALF), vec![23, 3, 3, 0, 40]].concat(),
                    2 => vec![23, 3, 3, 0, 40],
                    // A message that does not belong here.
                    _ => client.record(HANDSHAKE, &[1, 0, 0, 0]),
                };
                second.resize(second.len() + 40, 0);
                if at_once {
                    first.append(&mut second);
                }
                client.socket.write_all(&first).await.unwrap();
                if !at_once {
                    assert_eq!(read(&mut server).await.unwrap(), b"hello");
                    client.socket.write_all(&second).await.unwrap();
                }
                let error = read(&mut server).await.unwrap_err();
                assert_eq!(error.kind(), ErrorKind::InvalidData, "{wrong} {error}");
                // Text that would be right.
                let more = client.record(TEXT, b"more");
                client.socket.write_all(&more).await.unwrap();
                let error = read(&mut server).await.unwrap_err();
                assert_eq!(error.kind(), ErrorKind::InvalidData, "{wrong} {error}");
                assert!(server.write_all(b"answer").await.is_err());
                server.shutdown().await.unwrap();
            }
        }
    }

    /// What a read returns without waiting.
    async fn read_now(server: &mut Records<DuplexStream>) -> Option<io::Result<Vec<u8>>> {
        let mut read = Box::pin(read(server));
        poll_fn(|cx| match read.as_mut().poll(cx) {
            Poll::Ready(text) => Poll::Ready(Some(text)),
            Poll::Pending => Poll::Ready(None),
        })
        .await
    }

    /// Whatever arrives, in whichever parts, only text of the client comes out,
    /// in order, and nothing at all after the first error.
    #[tokio::test]
    async fn any_records_in_any_parts_are_safe() {
        for seed in 1..=300_u64 {
            let mut state = seed;
            // SplitMix64.
            let mut below = |limit: u64| {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut value = state;
                value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                usize::try_from((value ^ (value >> 31)) % limit).unwrap()
            };
            let (mut server, mut client) = Forger::connect().await;
            let (mut sent, mut received) = (Vec::new(), Vec::new());
            let mut broken = false;
            for step in 0..12_u8 {
                let bytes = match below(12) {
                    0..=5 => {
                        let text = vec![step; below(300)];
                        sent.extend(&text);
                        client.record(TEXT, &text)
                    }
                    6 => client.record(HANDSHAKE, HALF),
                    7 => client.record(HANDSHAKE, &[24]),
                    8 => client.record(TEXT, b""),
                    // A warning, a goodbye, and a type that does not exist.
                    9 => client.record(21, &[1, 90]),
                    10 => client.record(21, &[1, 0]),
                    _ => client.record(99, &vec![step; below(40)]),
                };
                for part in bytes.chunks(1 + below(400)) {
                    client.socket.write_all(part).await.unwrap();
                    if below(2) == 0 {
                        let wrote = server.write_all(&vec![7; 1 + below(200)]).await;
                        assert_eq!(wrote.is_err(), broken, "seed {seed}");
                    }
                    match read_now(&mut server).await {
                        Some(Ok(text)) => {
                            assert!(!broken, "seed {seed}");
                            received.extend(text);
                        }
                        Some(Err(_)) => broken = true,
                        None => assert!(!broken, "seed {seed}"),
                    }
                }
            }
            assert!(sent.starts_with(&received), "seed {seed}");
            let _ = server.shutdown().await;
        }
    }
}
