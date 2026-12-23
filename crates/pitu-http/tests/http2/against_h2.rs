//! Real connections between these parts and the h2 crate, in both directions, and
//! the same hostile bytes for both.

use bytes::Bytes;
use h2::{RecvStream, client, server};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode};
use pitu_http::http2::frame::{Code, Error, Frame, MOST_PAYLOAD, PREFACE, Reader, Setting};
use pitu_http::http2::frame::{flag, kind, read_preface, write};
use pitu_http::http2::hpack::{Decoder, Encoder, Indexing};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::net::{TcpListener, TcpStream};

use crate::hostile::Random;
use crate::invariants::{Header, Seen, read_block, read_frames, write_any};

type Text = (Vec<u8>, Vec<u8>);

/// What one side got from the other: the headers in a fixed order and the body.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    headers: Vec<Text>,
    body: Vec<u8>,
}

impl Message {
    fn new(pseudo: &[(&str, &str)], headers: &HeaderMap, body: Vec<u8>) -> Self {
        let pseudo = pseudo.iter();
        let pseudo = pseudo.map(|(name, value)| (name.as_bytes().into(), value.as_bytes().into()));
        let headers = headers.iter();
        let headers = headers.map(|(name, value)| (name.as_str().into(), value.as_bytes().into()));
        let mut headers: Vec<Text> = pseudo.chain(headers).collect();
        headers.sort();
        Self { headers, body }
    }
}

fn sorted(headers: Vec<Header>) -> Vec<Text> {
    let pair = |header: Header| (header.name, header.value);
    let mut headers: Vec<Text> = headers.into_iter().map(pair).collect();
    headers.sort();
    headers
}

fn random_headers(random: &mut Random) -> HeaderMap {
    const NAMES: &[&str] = &[
        "accept",
        "cookie",
        "date",
        "x-one",
        "x-two",
        "vary",
        "set-cookie",
    ];
    const VALUES: &[&str] = &[
        "",
        "a",
        "text/html",
        "a longer value; with=parts",
        "\u{e9}\t~",
    ];
    let mut headers = HeaderMap::new();
    for _ in 0..random.below(12) {
        let name = HeaderName::from_static(NAMES[random.below(NAMES.len())]);
        let value = VALUES[random.below(VALUES.len())];
        let value = match random.below(20) {
            0 => value.repeat(1 + random.below(300)),
            1 => random.below(1 << 30).to_string(),
            _ => value.to_owned(),
        };
        let mut value = HeaderValue::from_bytes(value.as_bytes()).unwrap();
        value.set_sensitive(random.below(5) == 0);
        headers.append(name, value);
    }
    headers
}

fn random_body(random: &mut Random) -> Vec<u8> {
    let size = [0, 1, 300, 1500][random.below(4)];
    vec![b'x'; size]
}

/// One side of a connection that is made of the parts of this crate.
struct Ours {
    socket: TcpStream,
    reader: Reader,
    decoder: Decoder,
    encoder: Encoder,
    waiting: Vec<u8>,
    /// The header block that has not ended.
    block: Vec<u8>,
    headers: Vec<Header>,
    body: Vec<u8>,
}

impl Ours {
    async fn start(socket: TcpStream, is_client: bool) -> Self {
        let mut ours = Self {
            socket,
            reader: Reader::new(1 << 20),
            decoder: Decoder::default(),
            encoder: Encoder::default(),
            waiting: Vec::new(),
            block: Vec::new(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let mut output = Vec::new();
        if is_client {
            output.extend_from_slice(PREFACE);
        }
        write::settings(&mut output, &[Setting::MaxConcurrentStreams(100)]);
        ours.socket.write_all(&output).await.unwrap();
        if !is_client {
            while !read_preface(&mut &ours.waiting[..]).unwrap() {
                assert!(ours.hear().await);
            }
            ours.waiting.drain(..PREFACE.len());
        }
        ours
    }

    async fn hear(&mut self) -> bool {
        self.socket.read_buf(&mut self.waiting).await.unwrap() > 0
    }

    /// The next whole message and its stream. `None` at the end of the connection.
    async fn message(&mut self) -> Option<(u32, Vec<Header>, Vec<u8>)> {
        loop {
            let mut output = Vec::new();
            let mut input = &self.waiting[..];
            let mut ended = None;
            while let Some(frame) = self.reader.next(&mut input).unwrap() {
                let mut ends_block = false;
                match frame {
                    Frame::Data(data) => {
                        self.body.extend_from_slice(data.text);
                        write::window_update(&mut output, 0, data.counted.max(1));
                        ended = data.ends_stream.then_some(data.stream);
                    }
                    Frame::Headers {
                        stream,
                        block,
                        ends_block: ends,
                        ends_stream,
                    } => {
                        self.block.extend_from_slice(block);
                        ends_block = ends;
                        ended = ends_stream.then_some(stream);
                    }
                    Frame::Continuation {
                        block,
                        ends_block: ends,
                        ..
                    } => {
                        self.block.extend_from_slice(block);
                        ends_block = ends;
                    }
                    Frame::Settings(settings) => {
                        for setting in settings.iter() {
                            if let Setting::HeaderTableSize(size) = setting {
                                self.encoder.set_limit(size);
                            }
                        }
                        write::settings_ack(&mut output);
                    }
                    Frame::Ping(bytes) => write::ping_ack(&mut output, bytes),
                    Frame::Reset { stream, code } => panic!("stream {stream} has code {code}"),
                    Frame::Goaway { code, .. } => assert_eq!(code, 0),
                    _ => {}
                }
                if ends_block {
                    let block = std::mem::take(&mut self.block);
                    self.headers = read_block(&mut self.decoder, &block).unwrap();
                }
                // The end of a stream can stand before the end of its headers.
                if ended.is_some() && self.block.is_empty() {
                    break;
                }
            }
            let left = input.len();
            self.waiting.drain(..self.waiting.len() - left);
            self.socket.write_all(&output).await.unwrap();
            if let Some(stream) = ended.filter(|_| self.block.is_empty()) {
                let headers = std::mem::take(&mut self.headers);
                return Some((stream, headers, std::mem::take(&mut self.body)));
            }
            if !self.hear().await {
                return None;
            }
        }
    }

    async fn send(
        &mut self,
        stream: u32,
        pseudo: &[(&str, &str)],
        headers: &HeaderMap,
        body: &[u8],
        most_payload: u32,
    ) {
        let mut output = Vec::new();
        let encoder = &mut self.encoder;
        write::headers(
            &mut output,
            stream,
            body.is_empty(),
            most_payload,
            |output| {
                let mut block = encoder.block(output);
                for (name, value) in pseudo {
                    block.field(name.as_bytes(), value.as_bytes(), Indexing::Add);
                }
                for (name, value) in headers {
                    let (name, bytes) = (name.as_str().as_bytes(), value.as_bytes());
                    block.field(name, bytes, Indexing::of(name, bytes, value.is_sensitive()));
                }
            },
        );
        let mut chunks = body.chunks(400).peekable();
        while let Some(chunk) = chunks.next() {
            let length = u32::try_from(chunk.len()).unwrap();
            write::data(&mut output, stream, length, chunks.peek().is_none());
            output.extend_from_slice(chunk);
        }
        self.socket.write_all(&output).await.unwrap();
    }
}

async fn read_body(mut body: RecvStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(part) = body.data().await {
        let part = part.unwrap();
        body.flow_control().release_capacity(part.len()).unwrap();
        bytes.extend_from_slice(&part);
    }
    bytes
}

/// h2 asks and these parts answer. A header of 20 KB needs a second frame.
#[tokio::test]
async fn h2_can_talk_to_this_server() {
    let mut random = Random(0xa076_1d64_78bd_642f);
    for _ in 0..40 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut exchanges = Vec::new();
        for number in 0..20 {
            let mut asked = random_headers(&mut random);
            if number == 7 {
                let large = "large".repeat(4000);
                asked.insert("x-large", HeaderValue::from_str(&large).unwrap());
            }
            let answered = (random_headers(&mut random), random_body(&mut random));
            exchanges.push((asked, random_body(&mut random), answered));
        }

        let answers = exchanges.clone();
        let serving = async move {
            let mut ours = Ours::start(listener.accept().await.unwrap().0, false).await;
            let mut messages = Vec::new();
            for (_, _, (headers, body)) in &answers {
                let (stream, headers_in, body_in) = ours.message().await.unwrap();
                // h2 marks a secret for everybody on the way.
                messages.push((headers_in, body_in));
                let most = 16_384;
                ours.send(stream, &[(":status", "200")], headers, body, most)
                    .await;
            }
            assert!(ours.message().await.is_none(), "nothing follows");
            messages
        };
        let asking = async {
            let socket = TcpStream::connect(address).await.unwrap();
            let (sender, connection) = client::handshake(socket).await.unwrap();
            let connection = tokio::spawn(connection);
            for (number, (headers, body, answer)) in exchanges.iter().enumerate() {
                let mut sender = sender.clone().ready().await.unwrap();
                let uri = format!("https://example.com/{number}");
                let mut request = Request::post(uri).body(()).unwrap();
                *request.headers_mut() = headers.clone();
                let (response, mut upload) = sender.send_request(request, false).unwrap();
                upload.send_data(Bytes::from(body.clone()), true).unwrap();
                let (head, body) = response.await.unwrap().into_parts();
                assert_eq!(head.status, StatusCode::OK);
                let got = Message::new(&[], &head.headers, read_body(body).await);
                assert_eq!(got, Message::new(&[], &answer.0, answer.1.clone()));
            }
            drop(sender);
            connection.await.unwrap().unwrap();
        };
        let (messages, ()) = tokio::join!(serving, asking);
        for (number, (got, (headers, body, _))) in messages.into_iter().zip(&exchanges).enumerate()
        {
            let secrets = |header: &&Header| header.is_never_indexed;
            let sensitive = headers
                .values()
                .filter(|value| value.is_sensitive())
                .count();
            assert_eq!(got.0.iter().filter(secrets).count(), sensitive);
            let path = format!("/{number}");
            let pseudo = [
                (":method", "POST"),
                (":scheme", "https"),
                (":authority", "example.com"),
                (":path", &path),
            ];
            let got = Message {
                headers: sorted(got.0),
                body: got.1,
            };
            assert_eq!(got, Message::new(&pseudo, headers, body.clone()));
        }
    }
}

/// These parts ask and h2 answers, with tables of several sizes.
#[tokio::test]
async fn this_client_can_talk_to_h2() {
    let mut random = Random(0xe703_7ed1_a0b4_28db);
    for round in 0..40 {
        let table = [0, 64, 300, 4096, 65_536][round % 5];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut exchanges = Vec::new();
        for _ in 0..20 {
            let answered = (random_headers(&mut random), random_body(&mut random));
            exchanges.push((
                random_headers(&mut random),
                random_body(&mut random),
                answered,
            ));
        }

        let answers = exchanges.clone();
        let serving = tokio::spawn(async move {
            let socket = listener.accept().await.unwrap().0;
            let mut builder = server::Builder::new();
            builder
                .header_table_size(table)
                .max_header_list_size(1 << 20);
            let mut connection = builder.handshake::<_, Bytes>(socket).await.unwrap();
            let mut reading = Vec::new();
            for (_, _, (headers, body)) in answers {
                let (request, mut respond) = connection.accept().await.unwrap().unwrap();
                reading.push(tokio::spawn(async move {
                    let (head, upload) = request.into_parts();
                    let upload = read_body(upload).await;
                    let mut response = Response::new(());
                    *response.headers_mut() = headers;
                    let mut sender = respond.send_response(response, false).unwrap();
                    sender.send_data(Bytes::from(body), true).unwrap();
                    let path = head.uri.path().to_owned();
                    Message::new(&[(":path", &path)], &head.headers, upload)
                }));
            }
            assert!(connection.accept().await.is_none(), "nothing follows");
            let mut messages = Vec::new();
            for reading in reading {
                messages.push(reading.await.unwrap());
            }
            messages
        });
        let mut ours = Ours::start(TcpStream::connect(address).await.unwrap(), true).await;
        // The settings are the first that h2 says, before any request arrives.
        while ours.waiting.len() < 9 {
            assert!(ours.hear().await);
        }
        for (number, (headers, body, answer)) in exchanges.iter().enumerate() {
            let path = format!("/{number}");
            let pseudo = [
                (":method", "POST"),
                (":scheme", "https"),
                (":authority", "example.com"),
                (":path", &path),
            ];
            let stream = u32::try_from(number * 2 + 1).unwrap();
            let most = [200, 1000, MOST_PAYLOAD][random.below(3)];
            ours.send(stream, &pseudo, headers, body, most).await;
            let (answered, headers, body) = ours.message().await.unwrap();
            assert_eq!(answered, stream);
            let got = Message {
                headers: sorted(headers),
                body,
            };
            let status = [(":status", "200")];
            assert_eq!(got, Message::new(&status, &answer.0, answer.1.clone()));
        }
        ours.socket.shutdown().await.unwrap();
        let messages = serving.await.unwrap();
        for (number, (got, (headers, body, _))) in messages.into_iter().zip(&exchanges).enumerate()
        {
            let path = format!("/{number}");
            assert_eq!(
                got,
                Message::new(&[(":path", &path)], headers, body.clone())
            );
        }
    }
}

/// How a connection takes some bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Fine,
    /// `RST_STREAM` with this code.
    Stream(u32),
    /// `GOAWAY` with this code.
    Connection(u32),
}

/// What h2 makes of the bytes after the preface: the headers of each request that it
/// takes, and its verdict. It gets time to take what comes before each part.
async fn ask_h2(parts: &[Vec<u8>]) -> (Vec<Message>, Verdict) {
    let (mut ours, theirs) = duplex(1 << 20);
    let serving = async {
        let mut requests = Vec::new();
        let Ok(mut connection) = server::handshake(theirs).await else {
            return requests;
        };
        while let Some(Ok((request, mut respond))) = connection.accept().await {
            requests.push(Message::new(&[], request.headers(), Vec::new()));
            let _ = respond.send_response(Response::<()>::new(()), true);
        }
        requests
    };
    let asking = async {
        ours.write_all(PREFACE).await.unwrap();
        for part in parts {
            // It may have closed the connection in the middle.
            let _ = ours.write_all(part).await;
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
        }
        let _ = ours.shutdown().await;
        let mut output = Vec::new();
        ours.read_to_end(&mut output).await.unwrap();
        output
    };
    let (requests, output) = tokio::join!(serving, asking);
    let verdict = read_frames([&output[..]], usize::MAX).frames.into_iter();
    let verdict = verdict.fold(Verdict::Fine, |verdict, frame| match frame {
        Seen::Goaway(_, code) if code != 0 => Verdict::Connection(code),
        Seen::Reset(_, code) if verdict == Verdict::Fine => Verdict::Stream(code),
        _ => verdict,
    });
    (requests, verdict)
}

/// Where the two differ in what they refuse, or in the code for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Difference {
    /// h2 has `PROTOCOL_ERROR` for every frame that it cannot read.
    Code,
    /// The standard ends a stream only. h2 ends the connection.
    WholeConnection,
    /// h2 looks at the use of a stream too, which is not the task of a frame reader.
    Stream,
    /// A limit of this crate, which h2 does not have or sets higher.
    OwnLimit,
    /// h2 takes what the standard forbids.
    NotChecked,
}

fn verdict(error: Option<Error>) -> Verdict {
    match error {
        None => Verdict::Fine,
        Some(Error::Stream(_, rule)) => Verdict::Stream(rule.code() as u32),
        Some(Error::Connection(rule)) => Verdict::Connection(rule.code() as u32),
    }
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table")]
async fn both_refuse_the_same_frames() {
    use Difference::{Code as OtherCode, NotChecked, OwnLimit, Stream, WholeConnection};
    let any = |kind, flags, stream, length| {
        let mut output = Vec::new();
        write_any(&mut output, kind, flags, stream, &vec![0; length]);
        output
    };
    let setting = |id: u8, value: u32| {
        let mut output = Vec::new();
        let payload = [&[0, id][..], &value.to_be_bytes()].concat();
        write_any(&mut output, kind::SETTINGS, 0, 0, &payload);
        output
    };
    let open = || any(kind::HEADERS, 0, 1, 0);
    let cases: Vec<(&str, Vec<u8>, Option<Difference>)> = vec![
        ("PING", any(6, 0, 0, 8), None),
        ("SETTINGS", setting(3, 5), None),
        ("GOAWAY", any(7, 0, 0, 20), None),
        ("PRIORITY", any(2, 0, 1, 5), None),
        ("unknown", any(99, 0xff, 7, 50), None),
        ("PRIORITY_UPDATE", any(16, 0, 0, 5), Some(NotChecked)),
        ("a frame over the size", any(99, 0, 0, 16_385), None),
        ("DATA for no stream", any(0, 0, 0, 1), None),
        (
            "DATA without its padding length",
            any(0, 8, 1, 0),
            Some(OtherCode),
        ),
        ("HEADERS for no stream", any(1, 4, 0, 1), None),
        (
            "HEADERS without its priority",
            any(1, 0x24, 1, 4),
            Some(OtherCode),
        ),
        ("PRIORITY for no stream", any(2, 0, 0, 5), None),
        (
            "PRIORITY of 6 bytes",
            any(2, 0, 1, 6),
            Some(WholeConnection),
        ),
        ("RST_STREAM for no stream", any(3, 0, 0, 4), None),
        ("RST_STREAM of 3 bytes", any(3, 0, 1, 3), Some(OtherCode)),
        ("SETTINGS for a stream", any(4, 0, 1, 0), None),
        ("SETTINGS of 5 bytes", any(4, 0, 0, 5), Some(OtherCode)),
        (
            "SETTINGS with an answer inside",
            any(4, 1, 0, 6),
            Some(OtherCode),
        ),
        ("33 settings", any(4, 0, 0, 33 * 6), Some(OwnLimit)),
        ("push 2", setting(2, 2), None),
        ("window of 2^31", setting(4, 1 << 31), Some(OtherCode)),
        ("frames of 16,383", setting(5, 16_383), None),
        ("CONNECT 2", setting(8, 2), None),
        ("no priorities 2", setting(9, 2), Some(NotChecked)),
        ("PUSH_PROMISE", any(5, 4, 1, 4), None),
        ("PING for a stream", any(6, 0, 1, 8), None),
        ("PING of 7 bytes", any(6, 0, 0, 7), Some(OtherCode)),
        ("GOAWAY for a stream", any(7, 0, 1, 8), None),
        ("GOAWAY of 7 bytes", any(7, 0, 0, 7), Some(OtherCode)),
        ("WINDOW_UPDATE of 5 bytes", any(8, 0, 0, 5), Some(OtherCode)),
        ("WINDOW_UPDATE by 0", any(8, 0, 0, 4), None),
        (
            "WINDOW_UPDATE of a stream by 0",
            any(8, 0, 1, 4),
            Some(WholeConnection),
        ),
        (
            "WINDOW_UPDATE of an idle stream",
            any(8, 0, 1, 3 + 1),
            Some(WholeConnection),
        ),
        (
            "RST_STREAM of an idle stream",
            any(3, 0, 1, 4),
            Some(Stream),
        ),
        ("CONTINUATION alone", any(9, 4, 1, 1), None),
        (
            "CONTINUATION of another stream",
            [open(), any(9, 4, 3, 1)].concat(),
            None,
        ),
        ("PING in a block", [open(), any(6, 0, 0, 8)].concat(), None),
        (
            "a block of many frames",
            [open(), any(9, 0, 1, 0).repeat(400)].concat(),
            Some(OwnLimit),
        ),
    ];
    for (name, bytes, difference) in cases {
        let bytes = [any(kind::SETTINGS, 0, 0, 0), bytes].concat();
        let ours = read_frames([&bytes[..]], 16 * 1024);
        let refused = ours.frames.iter().find_map(|frame| match frame {
            Seen::Refused(error) => Some(*error),
            _ => None,
        });
        let ours = verdict(ours.end.or(refused));
        let (_, h2s) = ask_h2(&[bytes]).await;
        let protocol_error = Verdict::Connection(Code::ProtocolError as u32);
        let expected = match (difference, ours) {
            (None, _) => ours == h2s,
            (Some(OtherCode), Verdict::Connection(code)) => {
                code != Code::ProtocolError as u32 && h2s == protocol_error
            }
            (Some(WholeConnection), Verdict::Stream(_)) | (Some(Stream), Verdict::Fine) => {
                h2s == protocol_error
            }
            (Some(OwnLimit | NotChecked), Verdict::Connection(_)) => h2s == Verdict::Fine,
            _ => false,
        };
        assert!(expected, "{name}: {ours:?}, h2 {h2s:?}, {difference:?}");
    }
}

/// Whether h2 can make a request of these headers. What a name and a value may have is
/// a question for the next part, which reads them as a message.
fn is_message(headers: &[Header]) -> bool {
    headers.iter().skip(3).all(|Header { name, value, .. }| {
        HeaderName::from_lowercase(name).is_ok()
            && HeaderValue::from_bytes(value).is_ok()
            && !matches!(&name[..], b"connection" | b"transfer-encoding" | b"upgrade")
            && !matches!(
                &name[..],
                b"keep-alive" | b"proxy-connection" | b"content-length"
            )
            && (name != b"te" || value == b"trailers")
    })
}

/// Header blocks, some of them damaged, that share one connection. As long as one is
/// a request, both find the same headers in it, and both see where it breaks.
#[tokio::test]
async fn both_unpack_the_same_headers() {
    let mut random = Random(0x8ebc_6af0_9c88_c6e3);
    let (mut same, mut refused, mut unclear) = (0, 0, 0);
    for _ in 0..4_000 {
        let mut decoder = Decoder::default();
        let mut frames = vec![Vec::new()];
        write::settings(&mut frames[0], &[]);
        let mut expected = Vec::new();
        let mut is_broken = false;
        for number in 0..4 {
            // `:method: GET`, `:scheme: https` and `:path: /`.
            let mut block = vec![0x82, 0x87, 0x84];
            for _ in 0..random.below(8) {
                random.header(&mut block);
            }
            if random.below(6) == 0 {
                random.damage(&mut block);
            }
            let headers = read_block(&mut decoder, &block);
            let flags = flag::END_HEADERS | flag::END_STREAM;
            let mut frame = Vec::new();
            write_any(&mut frame, kind::HEADERS, flags, number * 2 + 1, &block);
            frames.push(frame);
            match headers {
                Ok(headers) if block.starts_with(&[0x82, 0x87, 0x84]) && is_message(&headers) => {
                    let regular = headers.into_iter().skip(3).collect();
                    expected.push(sorted(regular));
                }
                Ok(_) => {
                    unclear += 1;
                    break;
                }
                Err(_) => {
                    is_broken = true;
                    break;
                }
            }
        }
        let (requests, h2s) = ask_h2(&frames).await;
        let requests: Vec<_> = requests
            .into_iter()
            .map(|message| message.headers)
            .collect();
        assert!(requests.starts_with(&expected), "{frames:x?}");
        same += expected.len();
        if is_broken {
            refused += 1;
            let is_refused = matches!(h2s, Verdict::Connection(_));
            assert!(is_refused, "h2 {h2s:?}: {frames:x?}");
        }
    }
    // The generator has to reach every case often.
    assert!(
        same > 1_000 && refused > 500 && unclear > 500,
        "{same} {refused} {unclear}"
    );
}
