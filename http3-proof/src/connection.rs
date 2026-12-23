//! One connection of a visitor, with HTTP/3 from `pitu-http`.
//!
//! The answers are fixed texts, because this is a proof. In Pitu, the same place gives
//! a request to the part that answers HTTP/1.1 and HTTP/2.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::StatusCode;
use pitu_http::fields::Limits;
use pitu_http::http3::control::{self, Settings};
use pitu_http::http3::qpack::{self, DecoderStream, EncoderStream, Section};
use pitu_http::http3::request::{Part, Reader};
use pitu_http::http3::stream::{Kind, Opened, Start, write_control};
use pitu_http::http3::{Code, Error, frame, varint};
use quinn::{Connection, ReadError, RecvStream, SendStream, VarInt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::handshake::Choice;
use crate::server::until_stopped;

/// The most bytes of the headers of a request, packed and unpacked.
const HEAD_BYTES: usize = 32 * 1024;
const LIMITS: Limits = Limits {
    bytes: HEAD_BYTES,
    // Each part of a cookie is one.
    fields: 300,
};
/// The bytes of a stream that are read at once.
const PART_BYTES: usize = 64 * 1024;
/// The largest DATA frame of an answer.
const ANSWER_PART: usize = 16 * 1024;

/// Answer requests until the visitor leaves, breaks a rule, or Pitu stops.
pub(crate) async fn serve(
    connection: Connection,
    choice: Arc<Choice>,
    mut stopped: watch::Receiver<bool>,
) {
    let result = answer_all(&connection, &choice, &mut stopped).await;
    let code = result.err().unwrap_or(Code::NoError);
    connection.close(number(code), &[]);
}

async fn answer_all(
    connection: &Connection,
    choice: &Arc<Choice>,
    stopped: &mut watch::Receiver<bool>,
) -> Result<(), Code> {
    let Ok(mut control) = connection.open_uni().await else {
        return Ok(());
    };
    let mut start = Vec::new();
    write_control(&mut start);
    let settings = Settings {
        max_field_section_size: Some(HEAD_BYTES as u64),
    };
    settings.write(&mut start);
    if control.write_all(&start).await.is_err() {
        return Ok(());
    }

    let mut requests = JoinSet::new();
    let mut one_way = JoinSet::new();
    let (opened, mut kinds) = mpsc::channel(1);
    let mut known = Opened::default();
    // The first request that Pitu did not take.
    let mut next = 0;
    let mut goes_on = true;
    while goes_on || !requests.is_empty() {
        tokio::select! {
            stream = connection.accept_bi() => {
                let Ok((mut send, mut receive)) = stream else { return Ok(()) };
                if goes_on {
                    next = u64::from(VarInt::from(receive.id())) + 4;
                    let peer = connection.remote_address();
                    requests.spawn(request(send, receive, peer, Arc::clone(choice)));
                } else {
                    let _ = receive.stop(number(Code::RequestRejected));
                    let _ = send.reset(number(Code::RequestRejected));
                }
            }
            stream = connection.accept_uni() => {
                let Ok(stream) = stream else { return Ok(()) };
                one_way.spawn(listen(stream, opened.clone()));
            }
            Some(kind) = kinds.recv() => known.add(kind)?,
            Some(ended) = requests.join_next() => ended.unwrap_or(Err(Code::InternalError))?,
            Some(ended) = one_way.join_next() => ended.unwrap_or(Err(Code::InternalError))?,
            () = until_stopped(stopped), if goes_on => {
                goes_on = false;
                let mut goaway = Vec::new();
                frame::write_goaway(next, &mut goaway);
                let _ = control.write_all(&goaway).await;
            }
        }
    }
    Ok(())
}

/// Read a one-way stream of the visitor until something is wrong with it.
async fn listen(mut stream: RecvStream, opened: mpsc::Sender<Kind>) -> Result<(), Code> {
    let mut start = Start::default();
    let mut kind = None;
    let mut control = control::Reader::default();
    let mut decoder = DecoderStream::default();
    loop {
        let mut part = match stream.read_chunk(PART_BYTES, true).await {
            Ok(Some(chunk)) => chunk.bytes,
            Ok(None) | Err(ReadError::Reset(_)) => {
                let may_end = matches!(kind, None | Some(Kind::Unknown));
                return may_end.then_some(()).ok_or(Code::ClosedCriticalStream);
            }
            Err(_) => return Ok(()),
        };
        if kind.is_none() {
            kind = start.read(&mut part)?;
            if let Some(kind) = kind {
                let _ = opened.send(kind).await;
            }
        }
        match kind {
            None => {}
            // The limit of the visitor for headers is larger than any answer here.
            Some(Kind::Control) => while control.read(&mut part)?.is_some() {},
            Some(Kind::Encoder) => EncoderStream.read(&part)?,
            Some(Kind::Decoder) => decoder.read(&part)?,
            Some(Kind::Unknown) => {
                let _ = stream.stop(number(Code::StreamCreationError));
                return Ok(());
            }
        }
    }
}

/// What the proof needs to know of a request.
#[derive(Debug, Default)]
struct Asked {
    method: Vec<u8>,
    path: Vec<u8>,
    authority: Vec<u8>,
    body: usize,
}

async fn request(
    mut send: SendStream,
    mut receive: RecvStream,
    peer: SocketAddr,
    choice: Arc<Choice>,
) -> Result<(), Code> {
    let (status, text) = match read(&mut receive).await {
        Ok(Some(asked)) => answer(&asked, peer, &choice),
        // The visitor does not want the answer any more.
        Ok(None) => {
            let _ = send.reset(number(Code::RequestCancelled));
            return Ok(());
        }
        Err(Error::HeadersTooLarge) => {
            let _ = receive.stop(number(Code::NoError));
            (StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE, Bytes::new())
        }
        Err(Error::Connection(code)) => return Err(code),
        Err(_) => {
            let _ = send.reset(number(Code::RequestIncomplete));
            return Ok(());
        }
    };
    let mut head = Vec::new();
    let mut section = Section::new(&mut head);
    section.status(status);
    section.field(b"content-type", b"text/plain;charset=utf-8", false);
    section.field(b"content-length", text.len().to_string().as_bytes(), false);
    let mut start = Vec::new();
    frame::write_headers(&head, &mut start);
    let mut rest = text;
    loop {
        let part = rest.split_to(rest.len().min(ANSWER_PART));
        if !part.is_empty() {
            frame::write_data(part.len(), &mut start);
        }
        let mut parts = [Bytes::from(std::mem::take(&mut start)), part];
        if send.write_all_chunks(&mut parts).await.is_err() {
            return Ok(());
        }
        if rest.is_empty() {
            break;
        }
    }
    let _ = send.finish();
    // The end of the connection would cut off what the visitor does not have yet.
    let _ = send.stopped().await;
    Ok(())
}

/// Read a whole request. `None` means that the visitor gave up.
async fn read(stream: &mut RecvStream) -> Result<Option<Asked>, Error> {
    let mut reader = Reader::new(HEAD_BYTES);
    let mut asked = Asked::default();
    loop {
        let mut input = match stream.read_chunk(PART_BYTES, true).await {
            Ok(Some(chunk)) => chunk.bytes,
            Ok(None) => break,
            Err(_) => return Ok(None),
        };
        while let Some(part) = reader.next(&mut input)? {
            match part {
                Part::Head(packed) => {
                    let mut unpacked = Vec::new();
                    qpack::read(&packed, &LIMITS, &mut unpacked, |field| {
                        let place = match field.name {
                            b":method" => &mut asked.method,
                            b":path" => &mut asked.path,
                            b":authority" => &mut asked.authority,
                            _ => return,
                        };
                        *place = field.value.to_vec();
                    })?;
                }
                Part::Data(data) => asked.body += data.len(),
                Part::Trailers(packed) => {
                    qpack::read(&packed, &LIMITS, &mut Vec::new(), |_| {})?;
                }
            }
        }
    }
    reader.finish()?;
    Ok(Some(asked))
}

fn answer(asked: &Asked, peer: SocketAddr, choice: &Choice) -> (StatusCode, Bytes) {
    let [method, path, authority] = [&asked.method, &asked.path, &asked.authority]
        .map(|text| String::from_utf8_lossy(text).into_owned());
    let host = authority
        .rsplit_once(':')
        .map_or(&*authority, |(host, _)| host);
    if !choice.allows(&host.to_ascii_lowercase()) {
        return (StatusCode::MISDIRECTED_REQUEST, Bytes::new());
    }
    // For measurements: as many bytes as the path says.
    if let Some(length) = path.strip_prefix("/bytes/") {
        let length = length.parse().unwrap_or(0).min(64 * 1024 * 1024);
        return (StatusCode::OK, vec![b'x'; length].into());
    }
    let mut text = String::new();
    let _ = writeln!(text, "{method} {host}{path}");
    let _ = writeln!(text, "body {} from {peer}", asked.body);
    let core = std::thread::current();
    let _ = writeln!(text, "served by {}", core.name().unwrap_or("nobody"));
    (StatusCode::OK, text.into())
}

fn number(code: Code) -> VarInt {
    // Every code is far below the largest number.
    VarInt::from_u64(code.value().min(varint::MOST)).unwrap_or(VarInt::MAX)
}
