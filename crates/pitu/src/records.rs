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

use crate::watch::ClientSocket;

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
    /// All bytes that the socket took until now.
    left: u64,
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
            left: 0,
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

    /// Ready when the client closed too. If bytes were left in the socket, the system
    /// would take back the last answer. They stay encrypted, because rustls cannot
    /// answer an error after its goodbye.
    fn poll_ignored(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        SHARED.with_borrow_mut(|shared| {
            // Not without a pause, or a fast client would hold up its core.
            for _ in 0..16 {
                let mut room = ReadBuf::new(&mut shared.incoming);
                ready!(Pin::new(&mut self.socket).poll_read(cx, &mut room))?;
                if room.filled().is_empty() {
                    self.ended = true;
                    return Poll::Ready(Ok(()));
                }
            }
            cx.waker().wake_by_ref();
            Poll::Pending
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
            self.count(taken);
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
        self.count(taken);
        self.unsent.extend_from_slice(&records[taken..]);
        Ok(())
    }

    fn count(&mut self, taken: usize) {
        self.left += u64::try_from(taken).unwrap_or(0);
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

impl<S: AsyncRead + AsyncWrite + Unpin> ClientSocket for Records<S> {
    fn left(&self) -> Option<u64> {
        Some(self.left)
    }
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
            // Nothing counts after a goodbye of either side.
            if this.ended || reader.remaining() == 0 {
                return Poll::Ready(Ok(()));
            }
            if this.closing {
                return this.poll_ignored(cx);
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
