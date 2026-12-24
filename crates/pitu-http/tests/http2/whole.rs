//! What must hold for a whole connection, whatever its visitor does.
//!
//! The input is a list of steps: frames that are right and wrong, time that passes, a
//! socket that takes a little, and an application with parts to give. The fuzz target
//! `streams` and a seeded test share this. It panics when an invariant is broken.

use std::collections::{BTreeMap, VecDeque};

use pitu_http::http2::Limits;
use pitu_http::http2::frame::{PREFACE, Setting, write};

use crate::server::{Got, SECOND, Server, Tap, data, raw, usual};

/// What the connection itself keeps, by the sum in RFC 0005.
const MOST_MEMORY: usize = 1_900 * 1024;
const MOST_WINDOW: i64 = (1 << 31) - 1;

/// What the visitor knows about one stream.
#[derive(Debug, Default)]
struct Stream {
    /// What the server may still send, besides the first window of every stream.
    window: i64,
    /// What the visitor may still send.
    upload: i64,
    has_head: bool,
    is_over: bool,
    size: usize,
    /// The size of its answer, when that is certain.
    expected: Option<usize>,
}

struct Visitor {
    server: Server,
    streams: BTreeMap<u32, Stream>,
    window: i64,
    upload: i64,
    /// The first window of a stream that the server confirmed last.
    first_window: i64,
    /// What each `SETTINGS` without an answer says about it.
    unconfirmed: VecDeque<Option<i64>>,
    next: u32,
    /// Both sides have the same header table, so a path arrives as it was sent.
    has_same_table: bool,
}

struct Steps<'a>(&'a [u8]);

impl Steps<'_> {
    fn next(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn byte(&mut self) -> usize {
        self.next().unwrap_or(0).into()
    }

    fn number(&mut self) -> u32 {
        // Small numbers, and some that are very large.
        let (scale, number) = (self.byte(), self.byte());
        u32::try_from(number).unwrap() << (scale % 24)
    }
}

pub fn check(input: &[u8]) {
    let mut steps = Steps(input);
    let tap = Tap::default();
    let taken = tap.clone();
    let server = Server::silent(Limits::default(), move |request| {
        let tap = taken.clone();
        async move {
            match request.uri().path() {
                "/tap" => tap.answer(),
                "/hold" => {
                    let _upload = request.into_body();
                    std::future::pending().await
                }
                _ => usual(request).await,
            }
        }
    });
    let mut visitor = Visitor {
        server,
        streams: BTreeMap::new(),
        window: 65_535,
        upload: 65_535,
        first_window: 65_535,
        unconfirmed: VecDeque::new(),
        next: 1,
        has_same_table: true,
    };
    let start = steps.byte();
    if start & 8 != 0 {
        visitor.server.add_layer(&[]);
    }
    if start % 8 != 0 {
        visitor.server.queue(PREFACE);
        visitor.settings(None);
    }
    while let Some(step) = steps.next() {
        if visitor.server.ended.is_some() {
            return;
        }
        visitor.step(step, &mut steps, &tap);
        // Steps that arrive together.
        if step & 0x80 == 0 {
            visitor.look();
        }
    }
    visitor.look();
    // Whatever happened, the end is near once the visitor is gone.
    visitor.server.set_room(usize::MAX);
    visitor.look();
    visitor.server.close();
    visitor.server.wait(SECOND * 6);
    assert!(
        visitor.server.ended.is_some(),
        "a connection without an end"
    );
}

impl Visitor {
    fn queue(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        let mut bytes = Vec::new();
        write(&mut bytes);
        self.server.queue(&bytes);
    }

    fn settings(&mut self, first_window: Option<u32>) {
        let settings: Vec<_> = first_window
            .map(Setting::InitialWindowSize)
            .into_iter()
            .collect();
        self.queue(|output| write::settings(output, &settings));
        self.unconfirmed.push_back(first_window.map(i64::from));
    }

    /// The largest first window that the server may use now. A larger one can count
    /// before its answer arrives, and a smaller one counts from its answer on.
    fn most_first_window(&self) -> i64 {
        let unconfirmed = self.unconfirmed.iter().copied().flatten();
        unconfirmed.fold(self.first_window, i64::max)
    }

    fn stream(&self, choice: usize) -> u32 {
        // One that exists, or one that does not.
        let count = usize::try_from(self.next / 2).unwrap() + 1;
        u32::try_from(2 * (choice % count) + 1).unwrap()
    }

    /// `HEADERS` on a new stream open it, and that ends all below it.
    fn use_stream(&mut self, id: u32) {
        if id >= self.next {
            self.next = (id + 1) | 1;
            self.streams.insert(
                id,
                Stream {
                    upload: 65_536,
                    ..Stream::default()
                },
            );
        }
    }

    #[expect(clippy::too_many_lines, reason = "one list of steps")]
    fn step(&mut self, step: u8, steps: &mut Steps<'_>, tap: &Tap) {
        match step & 0x7f {
            0..20 => {
                let stream = self.next;
                self.next += 2;
                let size = steps.byte() * 700;
                let paths = ["/tap", "/hold", "/never", "/"];
                let path = match paths.get(usize::from(step & 0x7f)) {
                    Some(path) => (*path).to_owned(),
                    None => format!("/size/{size}"),
                };
                let is_answer = path.starts_with("/size/");
                let method = if step % 2 == 0 && is_answer {
                    "GET"
                } else {
                    "POST"
                };
                let more = [("priority", "u=1, i"), ("cookie", "a=b")];
                let more = &more[..steps.byte() % 3];
                let bytes = self
                    .server
                    .head(stream, method, &path, more, method == "GET");
                self.server.queue(&bytes);
                self.streams.insert(
                    stream,
                    Stream {
                        upload: 65_536,
                        expected: (is_answer && self.has_same_table).then_some(size),
                        ..Stream::default()
                    },
                );
            }
            20..45 => {
                let id = self.stream(steps.byte());
                let size = (steps.byte() * 64).min(16_384);
                let frame = data(id, &vec![0; size], step % 4 == 0);
                let count = 1 + steps.byte() % 8;
                self.server.queue(&frame.repeat(count));
            }
            45..60 => {
                let id = if step % 3 == 0 {
                    0
                } else {
                    self.stream(steps.byte())
                };
                let by = steps.number() & 0x7fff_ffff;
                self.server.queue(&raw(8, 0, id, &by.to_be_bytes()));
                if id == 0 {
                    self.window += i64::from(by);
                } else if let Some(stream) = self.streams.get_mut(&id) {
                    stream.window += i64::from(by);
                }
            }
            60..66 => {
                let size = steps.number().min(1 << 30);
                self.settings(Some(size));
            }
            66..72 => {
                let id = self.stream(steps.byte());
                self.server.queue(&raw(3, 0, id, &[0, 0, 0, 8]));
            }
            72..80 => {
                // Any frame at all.
                let (kind, flags) = (steps.byte() % 12, steps.next().unwrap_or(0));
                let id = steps.number() % (self.next + 4);
                let length = steps.byte() % 16;
                let payload: Vec<u8> = (0..length).map(|_| steps.next().unwrap_or(0)).collect();
                if kind == 4 || kind == 8 {
                    // These would change what this side knows.
                    return;
                }
                // Its bytes can be a header that only the server puts into its table.
                self.has_same_table &= !matches!(kind, 1 | 9);
                if kind == 1 {
                    self.use_stream(id);
                }
                let frame = raw(u8::try_from(kind).unwrap(), flags, id, &payload);
                self.server.queue(&frame);
            }
            80..84 => {
                let id = self.stream(steps.byte());
                self.use_stream(id);
                let bytes = self.server.fields(id, &[("x-trailer", "1")], step % 2 == 0);
                self.server.queue(&bytes);
            }
            84..90 => self
                .server
                .queue(&raw(6, 0, 0, &[0; 8]).repeat(1 + steps.byte())),
            90..100 => {
                let time = SECOND * steps.number().min(100) / 8;
                self.look();
                self.server.wait(time);
            }
            100..108 => {
                let room = if step % 4 == 0 {
                    usize::MAX
                } else {
                    steps.byte() * 100
                };
                self.server.set_room(room);
            }
            108..118 => tap.give(vec![1; steps.byte() * 200]),
            118 => tap.finish(),
            119 => tap.fail(),
            120 => self.server.connection.goodbye().say(),
            _ => {}
        }
    }

    /// Let the server work, and check everything that it says.
    fn look(&mut self) {
        self.server.run();
        let memory = self.server.connection.memory();
        assert!(memory <= MOST_MEMORY, "{memory} bytes");
        assert!(self.server.connection.open() <= 100);
        if self.server.ended.is_none() && self.server.connection.open() == 0 {
            // Tables, a frame that is not complete, and what the socket does not take.
            assert!(memory <= 320 * 1024, "{memory} bytes without a request");
        }
        for got in self.server.got_whole() {
            self.check(got);
        }
    }

    fn check(&mut self, got: Got) {
        match got {
            Got::Head {
                stream,
                status,
                is_end,
                ..
            } => {
                let known = self.streams.entry(stream).or_default();
                assert!(!known.is_over && !known.has_head, "two heads on {stream}");
                assert!(status != 502, "the application was right");
                if status != 100 {
                    known.has_head = true;
                    known.is_over = is_end;
                    assert!(!is_end || known.expected.unwrap_or(0) == 0);
                }
            }
            Got::Data(id, text, is_end) => {
                let size = i64::try_from(text.len()).unwrap();
                assert!(size > 0 || is_end, "a frame that says nothing");
                self.window -= size;
                assert!(self.window >= 0, "more than the window of the connection");
                let first_window = self.most_first_window();
                let stream = self.streams.get_mut(&id).unwrap();
                assert!(stream.has_head && !stream.is_over);
                stream.window -= size;
                // The end of an answer needs no window, also below zero.
                let has_window = size == 0 || first_window + stream.window >= 0;
                assert!(has_window, "more than the window of {id}");
                stream.size += text.len();
                stream.is_over = is_end;
                if let Some(expected) = stream.expected.filter(|_| is_end) {
                    assert_eq!(stream.size, expected, "{id}");
                }
            }
            Got::Reset(id, _) => {
                self.streams.entry(id).or_default().is_over = true;
            }
            Got::Window(id, by) => {
                assert!(by > 0);
                // Not above the most, whatever the visitor sent until now.
                let window = match id {
                    0 => &mut self.upload,
                    id => &mut self.streams.get_mut(&id).unwrap().upload,
                };
                *window += i64::from(by);
                assert!(*window <= MOST_WINDOW);
            }
            Got::Goaway(last, _) => {
                assert!(last < self.next.max(2) || last == (1 << 31) - 1);
            }
            Got::SettingsAck => {
                let confirmed = self.unconfirmed.pop_front();
                let confirmed = confirmed.expect("an answer to settings that nobody sent");
                self.first_window = confirmed.unwrap_or(self.first_window);
            }
            Got::Settings(_) | Got::Ping(_) | Got::PingAck(_) => {}
        }
    }
}
