//! An HTTP/2 client that writes every frame itself, so it can break the rules.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;

use crate::secure::{Client, Tls, connect};
use crate::support::{Proxy, Wire};

pub const DATA: u8 = 0;
pub const HEADERS: u8 = 1;
pub const RESET: u8 = 3;
pub const SETTINGS: u8 = 4;
pub const PING: u8 = 6;
pub const GOAWAY: u8 = 7;
pub const WINDOW: u8 = 8;
pub const CONTINUATION: u8 = 9;

/// The last frame of a request or response.
pub const END: u8 = 1;
pub const END_HEADERS: u8 = 4;
const ACKNOWLEDGED: u8 = 1;

pub const PROTOCOL_ERROR: u32 = 1;
pub const REFUSED_STREAM: u32 = 7;
pub const CANCEL: u32 = 8;

/// Before the first setting or update. Pitu's own window is a byte larger.
const FIRST_WINDOW: usize = 65_535;

pub type Fields<'a> = &'a [(&'a str, &'a str)];

#[derive(Debug)]
pub struct Frame {
    pub kind: u8,
    pub flags: u8,
    pub stream: u32,
    pub payload: Vec<u8>,
}

/// What became of a request.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The status so far. The final one replaces an interim one, such as 100.
    pub status: Option<u16>,
    pub body: Vec<u8>,
    /// How many blocks of headers arrived, with those of interim answers and trailers.
    pub heads: usize,
    /// The response was complete.
    pub ended: bool,
    pub reset: Option<u32>,
}

/// One connection.
pub struct Http2 {
    pub wire: Wire<Tls>,
    /// Streams for which something arrived.
    pub answers: HashMap<u32, Answer>,
    /// The server said that it is leaving, with this code.
    pub leaving: Option<u32>,
    /// The last request that the server named then. It takes none after that.
    pub last: Option<u32>,
    /// Leave each `PING` of the server without an answer.
    pub ignores_pings: bool,
    pub settings: HashMap<u16, u32>,
    /// Bytes that the server allows for each stream, and for all with 0.
    pub window: HashMap<u32, usize>,
    spent: HashMap<u32, usize>,
    spent_in_total: usize,
    next: u32,
}

impl Http2 {
    pub fn open(client: &Client, proxy: &Proxy) -> Self {
        Self::with_settings(client, proxy, &[])
    }

    pub fn with_settings(client: &Client, proxy: &Proxy, settings: &[(u16, u32)]) -> Self {
        Self::connect(client, proxy.https.unwrap(), settings)
    }

    pub fn connect(client: &Client, address: SocketAddr, settings: &[(u16, u32)]) -> Self {
        let client = Client {
            protocols: &["h2"],
            ..client.clone()
        };
        let wire = connect(&client.config(), address, "example.com").unwrap();
        Self::on(wire, settings)
    }

    /// Start on a connection that agreed on HTTP/2.
    pub fn on(mut wire: Wire<Tls>, settings: &[(u16, u32)]) -> Self {
        wire.send("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        let mut http2 = Self {
            wire,
            answers: HashMap::new(),
            leaving: None,
            last: None,
            ignores_pings: false,
            settings: HashMap::new(),
            window: HashMap::from([(0, FIRST_WINDOW)]),
            spent: HashMap::new(),
            spent_in_total: 0,
            next: 1,
        };
        let settings = settings
            .iter()
            .flat_map(|(name, value)| [&name.to_be_bytes()[..], &value.to_be_bytes()].concat());
        http2.send(SETTINGS, 0, 0, settings.collect::<Vec<_>>());
        http2
    }

    pub fn send(&mut self, kind: u8, flags: u8, stream: u32, payload: impl AsRef<[u8]>) {
        self.try_send(kind, flags, stream, payload).unwrap();
    }

    pub fn try_send(
        &mut self,
        kind: u8,
        flags: u8,
        stream: u32,
        payload: impl AsRef<[u8]>,
    ) -> io::Result<()> {
        self.wire
            .try_send(frame(kind, flags, stream, payload.as_ref()))
    }

    /// Start a request without its body. Returns its stream.
    pub fn start(&mut self, fields: Fields<'_>) -> u32 {
        self.head(fields, END_HEADERS)
    }

    /// The same for a server that can be gone.
    pub fn try_start(&mut self, fields: Fields<'_>) -> io::Result<u32> {
        self.try_head(fields, END_HEADERS)
    }

    /// Send a request without a body. Returns its stream.
    pub fn get(&mut self, fields: Fields<'_>) -> u32 {
        self.head(fields, END_HEADERS | END)
    }

    /// The first frame of a request without its body, for a caller who sends many at once.
    pub fn start_later(&mut self, fields: Fields<'_>) -> (u32, Vec<u8>) {
        let stream = self.next;
        self.next += 2;
        (stream, frame(HEADERS, END_HEADERS, stream, &block(fields)))
    }

    fn head(&mut self, fields: Fields<'_>, flags: u8) -> u32 {
        self.try_head(fields, flags).unwrap()
    }

    fn try_head(&mut self, fields: Fields<'_>, flags: u8) -> io::Result<u32> {
        let stream = self.next;
        self.next += 2;
        self.try_send(HEADERS, flags, stream, block(fields))?;
        Ok(stream)
    }

    /// Read one frame, and answer those that need it.
    pub fn frame(&mut self) -> io::Result<Frame> {
        let start = self.wire.exactly(9)?;
        let number = |bytes: &[u8]| bytes.iter().fold(0, |sum, &b| sum << 8 | u32::from(b));
        let length = usize::try_from(number(&start[..3])).unwrap();
        let frame = Frame {
            kind: start[3],
            flags: start[4],
            stream: number(&start[5..]),
            payload: self.wire.exactly(length)?,
        };
        let payload = &frame.payload;
        if frame.kind == WINDOW {
            let window = self.window.entry(frame.stream).or_insert(FIRST_WINDOW);
            *window += usize::try_from(number(payload)).unwrap();
            return Ok(frame);
        }
        let answer = self.answers.entry(frame.stream).or_default();
        match frame.kind {
            HEADERS => {
                assert_ne!(frame.flags & END_HEADERS, 0, "a head in several parts");
                answer.heads += 1;
                if answer.status.is_none_or(|status| status < 200) {
                    answer.status = status(payload);
                }
                answer.ended = frame.flags & END != 0;
            }
            DATA => {
                answer.body.extend(payload);
                answer.ended = frame.flags & END != 0;
            }
            RESET => answer.reset = Some(number(payload)),
            GOAWAY => {
                self.last = Some(number(&payload[..4]));
                self.leaving = Some(number(&payload[4..8]));
            }
            SETTINGS if frame.flags & ACKNOWLEDGED == 0 => {
                for setting in payload.chunks(6) {
                    let name = u16::from_be_bytes([setting[0], setting[1]]);
                    self.settings.insert(name, number(&setting[2..]));
                }
                self.try_send(SETTINGS, ACKNOWLEDGED, 0, [])?;
            }
            PING if frame.flags & ACKNOWLEDGED == 0 && !self.ignores_pings => {
                self.try_send(PING, ACKNOWLEDGED, 0, payload)?;
            }
            _ => {}
        }
        Ok(frame)
    }

    /// Read until a response is complete, reset or lost with its connection.
    pub fn answer(&mut self, stream: u32) -> Answer {
        loop {
            let answer = self.answers.entry(stream).or_default();
            if answer.ended || answer.reset.is_some() {
                return answer.clone();
            }
            if self.frame().is_err() {
                return self.answers.remove(&stream).unwrap();
            }
        }
    }

    /// Read until the first head of a response, which can be an interim one.
    pub fn first_status(&mut self, stream: u32) -> Option<u16> {
        while self.answers.entry(stream).or_default().heads == 0 {
            self.frame().unwrap();
        }
        self.answers[&stream].status
    }

    /// The status of a complete response without a body to send.
    pub fn status(&mut self, fields: Fields<'_>) -> Option<u16> {
        let stream = self.get(fields);
        self.answer(stream).status
    }

    /// Read until the settings of the server arrived and were answered. No other
    /// frame may come between the parts of a head.
    pub fn settle(&mut self) {
        while self.settings.is_empty() {
            self.frame().unwrap();
        }
    }

    /// Read until the answer to a `PING` of eight zeros. False if the connection ends
    /// first.
    pub fn is_answered(&mut self) -> bool {
        loop {
            match self.frame() {
                Ok(frame) if frame.kind == PING && frame.flags & ACKNOWLEDGED != 0 => {
                    assert_eq!(frame.payload, [0; 8]);
                    return true;
                }
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }

    /// Whether the connection still works, as a new `PING` shows.
    pub fn is_answered_now(&mut self) -> bool {
        self.leaving.is_none() && self.try_send(PING, 0, 0, [0; 8]).is_ok() && self.is_answered()
    }

    /// Send a body as the windows of the server allow, and stop when it answers.
    pub fn upload(&mut self, stream: u32, mut body: &[u8]) {
        while !body.is_empty() && !self.answers.contains_key(&stream) {
            let (part, rest) = body.split_at(body.len().min(1 << 14));
            let is_over = match self.try_part(stream, part) {
                Ok(true) => {
                    body = rest;
                    false
                }
                Ok(false) => self.frame().is_err(),
                Err(_) => true,
            };
            if is_over {
                return;
            }
        }
    }

    /// Send a part of a body if the windows of the server allow it now. Returns whether they
    /// did.
    pub fn try_part(&mut self, stream: u32, part: &[u8]) -> io::Result<bool> {
        if !self.has_room(stream, part.len()) {
            return Ok(false);
        }
        *self.spent.entry(stream).or_default() += part.len();
        self.spent_in_total += part.len();
        self.try_send(DATA, 0, stream, part).map(|()| true)
    }

    /// Send the last part of a body, with the end of the stream on it, as soon as the windows
    /// allow it or the server answers.
    pub fn last_part(&mut self, stream: u32, part: &[u8]) {
        while !self.has_room(stream, part.len()) && !self.answers.contains_key(&stream) {
            self.frame().unwrap();
        }
        self.send(DATA, END, stream, part);
    }

    fn has_room(&self, stream: u32, bytes: usize) -> bool {
        let spent = self.spent.get(&stream).copied().unwrap_or_default();
        let window = self.window.get(&stream).unwrap_or(&FIRST_WINDOW);
        self.window[&0] >= self.spent_in_total + bytes && *window >= spent + bytes
    }

    /// Let the server send more bytes for one stream, or for all with 0.
    pub fn allow(&mut self, stream: u32, bytes: u32) {
        self.send(WINDOW, 0, stream, bytes.to_be_bytes());
    }

    /// Read until the server closes. Fails if it takes longer than usual.
    pub fn read_to_end(&mut self) {
        while self.frame().is_ok() {}
        self.wire.assert_closed();
    }
}

pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let start = [length[1], length[2], length[3], kind, flags];
    [&start, &stream.to_be_bytes()[..], payload].concat()
}

/// The fields of a request for the first site.
pub fn fields<'a>(method: &'a str, path: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        (":method", method),
        (":scheme", "https"),
        (":authority", "example.com"),
        (":path", path),
    ]
}

/// Encode fields as plain text that neither side remembers. See RFC 7541,
/// section 6.2.2.
pub fn block(fields: Fields<'_>) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in fields {
        block.push(0);
        for text in [name, value] {
            length(&mut block, text.len());
            block.extend(text.bytes());
        }
    }
    block
}

fn length(block: &mut Vec<u8>, length: usize) {
    if length < 127 {
        block.push(u8::try_from(length).unwrap());
        return;
    }
    block.push(127);
    let mut rest = length - 127;
    while rest > 127 {
        block.push(u8::try_from(rest % 128).unwrap() | 128);
        rest /= 128;
    }
    block.push(u8::try_from(rest).unwrap());
}

/// The status of a response, which is always the first field.
fn status(block: &[u8]) -> Option<u16> {
    // The size of the memory for fields may come before it, in several bytes.
    let mut start = 0;
    while block.get(start)? & 0xe0 == 0x20 {
        if block[start] == 0x3f {
            start += 1 + block[start + 1..].iter().position(|b| b & 0x80 == 0)?;
        }
        start += 1;
    }
    let known = [200, 204, 206, 304, 400, 404, 500];
    match block[start] {
        index @ 0x88..=0x8e => Some(known[usize::from(index - 0x88)]),
        0x48 | 0x08 | 0x18 => Some(digits(&block[start + 1..])),
        other => panic!("open a new connection to read this status: {other:#x}"),
    }
}

/// Three digits, as text or in the code of RFC 7541, appendix B.
fn digits(value: &[u8]) -> u16 {
    if value[0] & 0x80 == 0 {
        return std::str::from_utf8(&value[1..4]).unwrap().parse().unwrap();
    }
    let bytes = &value[1..=usize::from(value[0] & 0x7f)];
    let mut bits = bytes
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| u16::from(byte >> bit & 1)));
    let mut read = |count| bits.by_ref().take(count).fold(0, |sum, bit| sum << 1 | bit);
    (0..3).fold(0, |number, _| {
        // 0, 1 and 2 have five bits, and the others six.
        let digit = match read(5) {
            digit @ 0..=2 => digit,
            high => (high << 1 | read(1)) - 0b01_1001 + 3,
        };
        number * 10 + digit
    })
}

#[test]
fn a_status_can_be_read_in_every_form() {
    assert_eq!(status(&[0x88]), Some(200));
    assert_eq!(status(&[0x3f, 0xe1, 0x1f, 0x8c]).unwrap(), 400);
    assert_eq!(status(b"\x48\x03307"), Some(307));
    // From RFC 7541, appendix C.6.
    assert_eq!(status(&[0x48, 0x82, 0x64, 0x02]), Some(302));
    assert_eq!(status(&[0x48, 0x83, 0x64, 0x0e, 0xff]), Some(307));
}
