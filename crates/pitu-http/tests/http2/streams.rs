//! What a connection does with its streams.

use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::{Body, Frame, SizeHint};
use pitu_http::Refusal;
use pitu_http::http2::frame::{self, PREFACE, Setting, flag, kind, write};
use pitu_http::http2::{Error, Limit, Limits, Rule};
use pitu_http::visitor::Upload;

use crate::hostile::Random;
use crate::server::{
    AnyBody, AnyError, Got, SECOND, Server, Tap, collect, data, part, raw, usual, whole,
};

const NO_ERROR: u32 = 0;
const PROTOCOL_ERROR: u32 = 1;
const INTERNAL_ERROR: u32 = 2;
const FLOW_CONTROL_ERROR: u32 = 3;
const STREAM_CLOSED: u32 = 5;
const FRAME_SIZE_ERROR: u32 = 6;
const REFUSED_STREAM: u32 = 7;
const CANCEL: u32 = 8;
const COMPRESSION_ERROR: u32 = 9;

fn head(stream: u32, status: u16, length: Option<&str>, is_end: bool) -> Got {
    let length = length.map(|length| ("content-length".to_owned(), length.to_owned()));
    Got::Head {
        stream,
        status,
        headers: length.into_iter().collect(),
        is_end,
    }
}

#[test]
fn a_request_and_its_answer() {
    let mut server = Server::new(usual);
    server.get(1, "/size/5");
    let answer = [
        head(1, 200, Some("5"), false),
        Got::Data(1, b"xxxxx".into(), true),
    ];
    assert_eq!(server.got(), answer);
    server.get(3, "/size/0");
    assert_eq!(server.got(), [head(3, 200, Some("0"), true)]);
    server.request(5, "POST", "/", &[("content-length", "4")]);
    assert_eq!(server.got(), []);
    server.data(5, b"ab", false);
    server.data(5, b"cd", true);
    let answer = [
        head(5, 200, Some("4"), false),
        Got::Data(5, b"abcd".into(), true),
    ];
    assert_eq!(server.got(), answer);
    assert_eq!(server.connection.open(), 0);
    assert!(server.end().is_ok());
}

#[test]
fn it_does_not_matter_how_the_bytes_are_cut() {
    let mut bytes = PREFACE.to_vec();
    let mut writer = Server::new(usual);
    write::settings(&mut bytes, &[Setting::HeaderTableSize(100)]);
    bytes.extend(writer.head(1, "POST", "/", &[("cookie", "a=b"), ("x", "y")], false));
    bytes.extend(data(1, &[7; 300], false));
    bytes.extend(raw(kind::DATA, flag::PADDED, 1, &[3, 1, 2, 0, 0, 0]));
    bytes.extend(writer.fields(1, &[("x-trailer", "1")], true));
    bytes.extend(writer.head(3, "GET", "/size/20000", &[], true));
    let mut all = Vec::new();
    for size in [1, 2, 7, 10, 100, 1_000] {
        let mut server = Server::silent(Limits::default(), usual);
        for part in bytes.chunks(size) {
            server.send(part);
        }
        let mut got = server.got();
        // When the windows open depends on the time, and so do the turns of the streams.
        got.retain(|got| !matches!(got, Got::Window(..)));
        got.sort_by_key(|got| match got {
            Got::Head { stream, .. } | Got::Data(stream, ..) => *stream,
            _ => 0,
        });
        got.dedup_by(|next, last| match (last, next) {
            (Got::Data(stream, text, is_end), Got::Data(same, more, is_last)) if stream == same => {
                text.append(more);
                *is_end = *is_last;
                true
            }
            _ => false,
        });
        assert_eq!(got.len(), 6, "{size}: {got:?}");
        all.push(got);
        assert!(server.end().is_ok());
    }
    for pair in all.windows(2) {
        assert_eq!(pair[0], pair[1]);
    }
}

#[test]
fn a_visitor_that_does_not_speak_http2() {
    let mut server = Server::silent(Limits::default(), usual);
    assert!(server.has_bytes());
    server.send(b"GET / HTTP/1.1\r\nhost: example.com\r\n\r\n");
    assert!(matches!(
        server.got()[..],
        [.., Got::Goaway(0, PROTOCOL_ERROR)]
    ));
    let rule = Rule::Frame(frame::Rule::Preface);
    assert!(matches!(server.end(), Err(Error::Refused(found)) if found == rule));
}

/// The state of a stream, what the visitor does with it, and what it gets.
#[expect(clippy::too_many_lines, reason = "one list of cases")]
#[test]
fn frames_that_break_a_rule() {
    // Stream 1 is over, 3 has a request that goes on, and 5 waits for its answer.
    let start = || {
        let mut server = Server::new(usual);
        server.get(1, "/size/0");
        server.request(3, "POST", "/", &[("content-length", "3")]);
        server.get(5, "/never");
        server.got();
        server
    };
    let ends = |frames: &dyn Fn(&mut Server) -> Vec<u8>| {
        let mut server = start();
        let bytes = frames(&mut server);
        server.send(&bytes);
        let mut got = server.got();
        got.retain(|got| matches!(got, Got::Reset(..) | Got::Goaway(..)));
        // The connection still works if it did not end.
        if !matches!(got[..], [.., Got::Goaway(..)]) {
            server.get(101, "/size/0");
            assert_eq!(server.got(), [head(101, 200, Some("0"), true)]);
        }
        got
    };
    let reset = |stream, code| vec![Got::Reset(stream, code)];
    let goaway = |code| vec![Got::Goaway(5, code)];

    assert_eq!(ends(&|_| data(3, b"abcd", false)), reset(3, PROTOCOL_ERROR));
    assert_eq!(ends(&|_| data(3, b"ab", true)), reset(3, PROTOCOL_ERROR));
    assert_eq!(ends(&|_| data(5, b"a", true)), reset(5, STREAM_CLOSED));
    assert_eq!(ends(&|_| data(1, b"a", true)), []);
    assert_eq!(ends(&|_| data(7, b"a", true)), goaway(PROTOCOL_ERROR));
    assert_eq!(ends(&|_| data(2, b"a", true)), goaway(PROTOCOL_ERROR));

    let trailers = [("x-trailer", "1")];
    assert_eq!(
        ends(&|server| server.fields(3, &trailers, false)),
        reset(3, PROTOCOL_ERROR)
    );
    // The length was 3.
    assert_eq!(
        ends(&|server| server.fields(3, &trailers, true)),
        reset(3, PROTOCOL_ERROR)
    );
    assert_eq!(
        ends(&|server| server.fields(5, &trailers, true)),
        reset(5, STREAM_CLOSED)
    );
    assert_eq!(ends(&|server| server.fields(1, &trailers, true)), []);
    assert_eq!(ends(&|server| server.head(1, "GET", "/", &[], true)), []);
    assert_eq!(
        ends(&|server| server.head(8, "GET", "/", &[], true)),
        goaway(PROTOCOL_ERROR)
    );
    assert_eq!(
        ends(&|server| server.fields(7, &trailers, true)),
        reset(7, PROTOCOL_ERROR)
    );
    let upgrade = [("connection", "upgrade")];
    let broken = |server: &mut Server| server.head(7, "GET", "/", &upgrade, true);
    assert_eq!(ends(&broken), reset(7, PROTOCOL_ERROR));
    // It says a length and has no body.
    let length = [("content-length", "3")];
    assert_eq!(
        ends(&|server| server.head(7, "GET", "/", &length, true)),
        reset(7, PROTOCOL_ERROR)
    );

    let window = |stream, by: u32| raw(kind::WINDOW_UPDATE, 0, stream, &by.to_be_bytes());
    let most = (1 << 31) - 1;
    assert_eq!(ends(&|_| window(5, most)), reset(5, FLOW_CONTROL_ERROR));
    assert_eq!(ends(&|_| window(0, most)), goaway(FLOW_CONTROL_ERROR));
    assert_eq!(ends(&|_| window(1, most)), []);
    assert_eq!(ends(&|_| window(7, 1)), goaway(PROTOCOL_ERROR));
    assert_eq!(ends(&|_| window(5, 0)), reset(5, PROTOCOL_ERROR));
    assert_eq!(ends(&|_| window(1, 0)), []);
    assert_eq!(ends(&|_| window(0, 0)), goaway(PROTOCOL_ERROR));

    let reset_by_visitor = |stream| raw(kind::RST_STREAM, 0, stream, &[0; 4]);
    assert_eq!(ends(&|_| reset_by_visitor(5)), []);
    assert_eq!(ends(&|_| reset_by_visitor(1)), []);
    assert_eq!(ends(&|_| reset_by_visitor(7)), goaway(PROTOCOL_ERROR));

    assert_eq!(
        ends(&|_| raw(kind::PRIORITY, 0, 5, &[0; 4])),
        reset(5, FRAME_SIZE_ERROR)
    );
    assert_eq!(ends(&|_| raw(kind::PRIORITY, 0, 99, &[0; 4])), []);
    assert_eq!(ends(&|_| raw(kind::PRIORITY, 0, 99, &[0; 5])), []);
    assert_eq!(
        ends(&|_| raw(kind::PING, 0, 0, &[0; 7])),
        goaway(FRAME_SIZE_ERROR)
    );
    assert_eq!(
        ends(&|_| raw(kind::SETTINGS, 0, 0, &[0; 5])),
        goaway(FRAME_SIZE_ERROR)
    );
    assert_eq!(ends(&|_| raw(0x5, 4, 2, &[0; 4])), goaway(PROTOCOL_ERROR));
    // An index that no table has.
    let block = raw(
        kind::HEADERS,
        flag::END_HEADERS | flag::END_STREAM,
        7,
        &[0xff, 0x7f],
    );
    assert_eq!(
        ends(&|_| block.clone()),
        [Got::Goaway(7, COMPRESSION_ERROR)]
    );
    // A header block of one stream goes on in another one.
    let block = [
        raw(kind::HEADERS, 0, 7, &[]),
        raw(kind::CONTINUATION, 4, 9, &[]),
    ]
    .concat();
    assert_eq!(ends(&|_| block.clone()), goaway(PROTOCOL_ERROR));
}

/// A stream that broke a rule has headers that the next ones need.
#[test]
fn refused_headers_stay_in_the_table() {
    let mut server = Server::new(usual);
    let upgrade = [("connection", "upgrade"), ("x-one", "1")];
    server.request(1, "GET", "/size/1", &upgrade);
    let late = server.fields(1, &[("x-two", "2")], true);
    server.send(&late);
    assert_eq!(server.got(), [Got::Reset(1, PROTOCOL_ERROR)]);
    server.request(3, "GET", "/size/0", &[("x-two", "2"), ("x-one", "1")]);
    assert_eq!(server.got(), [head(3, 200, Some("0"), true)]);
}

#[test]
fn a_head_over_a_limit_gets_an_answer() {
    let limits = Limits {
        head_bytes: 1_000,
        ..Limits::default()
    };
    let mut server = Server::silent(limits, usual);
    server.send(PREFACE);
    server.frame(|output| write::settings(output, &[]));
    server.got();
    let long = "x".repeat(900);
    let path = format!("/{long}");
    server.request(1, "GET", &path, &[]);
    assert_eq!(server.got(), [head(1, 431, Some("0"), true)]);
    let many: Vec<_> = (0..301).map(|_| ("a", "")).collect();
    let mut server = Server::new(usual);
    server.request(1, "GET", "/", &many);
    assert_eq!(server.got(), [head(1, 431, Some("0"), true)]);
    // The body that follows is not wanted.
    server.request(3, "POST", "/", &many);
    assert_eq!(
        server.got(),
        [head(3, 431, Some("0"), true), Got::Reset(3, NO_ERROR)]
    );
    server.data(3, b"late", true);
    server.get(5, "/size/0");
    assert_eq!(server.got(), [head(5, 200, Some("0"), true)]);
}

/// The words of the caller are a body like any other, so they wait for a window, and not
/// without end.
#[test]
fn a_refusal_in_the_words_of_the_caller_waits_for_room() {
    let mut server = Server::new(usual);
    server.words = Some(b"words");
    let many: Vec<_> = (0..101).map(|_| ("a", "")).collect();
    server.request(1, "GET", "/", &many);
    let whole = [
        head(1, 431, Some("5"), false),
        Got::Data(1, b"words".to_vec(), true),
    ];
    assert_eq!(server.got(), whole);
    // Its body did not arrive, and nobody wants it.
    server.request(3, "HEAD", "/", &many);
    let empty = [head(3, 431, Some("5"), true), Got::Reset(3, NO_ERROR)];
    assert_eq!(server.got(), empty);
    // It is too large before its method arrives, so it could be a HEAD.
    let long = "x".repeat(70_000);
    let late = server.fields(5, &[(":path", &long), (":method", "HEAD")], true);
    server.send(&late);
    assert_eq!(server.got(), [head(5, 431, Some("0"), true)]);

    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(0)]));
    server.got();
    server.request(7, "GET", "/", &many);
    server.request(9, "GET", "/", &many);
    let heads = [7, 9].map(|id| head(id, 431, Some("5"), false));
    assert_eq!(server.got(), heads);
    server.open_window(7, 5);
    assert_eq!(server.got(), [Got::Data(7, b"words".to_vec(), true)]);
    // Only the one that nobody reads ends.
    server.wait(70 * SECOND);
    assert_eq!(server.got(), [Got::Reset(9, CANCEL)]);
}

#[test]
fn an_application_that_answers_wrongly() {
    let mut server = Server::new(async |request| {
        let tap = Tap::with_length(3);
        match request.uri().path() {
            "/long" => tap.give("abcd"),
            "/short" => {
                tap.give("ab");
                tap.finish();
            }
            "/broken" => {
                tap.give("ab");
                tap.fail();
            }
            _ => {
                let mut answer = whole("");
                *answer.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                return answer;
            }
        }
        tap.answer()
    });
    let start = |stream| head(stream, 200, Some("3"), false);
    server.get(1, "/long");
    assert_eq!(server.got(), [start(1), Got::Reset(1, INTERNAL_ERROR)]);
    server.get(3, "/short");
    let part = |stream| Got::Data(stream, b"ab".into(), false);
    assert_eq!(
        server.got(),
        [start(3), part(3), Got::Reset(3, INTERNAL_ERROR)]
    );
    server.get(5, "/broken");
    assert_eq!(
        server.got(),
        [start(5), part(5), Got::Reset(5, INTERNAL_ERROR)]
    );
    server.get(7, "/switch");
    assert_eq!(server.got(), [head(7, 502, Some("0"), true)]);
    // None of that is the fault of the visitor.
    for number in 4..400 {
        server.get(2 * number + 1, "/short");
    }
    assert!(server.ended.is_none());
}

#[test]
fn an_answer_without_a_length() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    server.get(1, "/");
    assert_eq!(server.got(), [head(1, 200, None, false)]);
    for text in ["one", "two"] {
        tap.give(text);
        server.run();
        assert_eq!(server.got(), [Got::Data(1, text.into(), false)]);
    }
    // Empty parts say nothing.
    tap.give("");
    tap.give("");
    server.run();
    assert_eq!(server.got(), []);
    tap.finish();
    server.run();
    assert_eq!(server.got(), [Got::Data(1, vec![], true)]);
}

#[test]
fn headers_that_http2_does_not_have() {
    let mut server = Server::new(async |_| {
        let mut answer = whole("");
        for name in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "upgrade",
            "te",
        ] {
            answer
                .headers_mut()
                .insert(name, HeaderValue::from_static("a"));
        }
        answer
            .headers_mut()
            .insert("x-other", HeaderValue::from_static("b"));
        answer
    });
    server.get(1, "/");
    let Got::Head { headers, .. } = &server.got()[0] else {
        panic!("no head");
    };
    let names: Vec<_> = headers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["x-other", "content-length"]);
}

#[test]
fn a_head_that_needs_more_than_one_frame() {
    let mut server = Server::new(async |_| {
        let mut answer = whole("ok");
        let value = HeaderValue::from_str(&"\u{7e}".repeat(20_000)).unwrap();
        answer.headers_mut().insert("x-long", value);
        answer
    });
    server.get(1, "/");
    assert!(matches!(
        server.got()[..],
        [Got::Head { .. }, Got::Data(1, _, true)]
    ));
}

#[test]
fn a_slow_visitor_holds_up_only_its_own_stream() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1_000)]));
    server.open_window(0, 1 << 20);
    server.got();
    server.get(1, "/size/100000");
    server.get(3, "/size/900");
    let got = server.got();
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(got[1], Got::Data(1, vec![b'x'; 1_000], false));
    assert_eq!(got[3], Got::Data(3, vec![b'x'; 900], true));
    // It goes on when its window opens, and also by the settings.
    server.open_window(1, 500);
    assert_eq!(server.body(1), (500, false));
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1_100)]));
    assert_eq!(server.body(1), (100, false));
    // Below zero.
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(100)]));
    server.open_window(1, 900);
    assert_eq!(server.body(1), (0, false));
    server.open_window(1, 200);
    assert_eq!(server.body(1), (100, false));
    server.open_window(1, 1 << 20);
    assert_eq!(server.body(1), (98_300, true));
}

#[test]
fn the_window_of_the_connection_holds_up_all_streams() {
    let mut server = Server::new(usual);
    let both = [
        server.head(1, "GET", "/size/60000", &[], true),
        server.head(3, "GET", "/size/60000", &[], true),
    ];
    server.send(&both.concat());
    let got = server.got();
    let sizes = got.iter().map(|got| match got {
        Got::Data(_, text, _) => text.len(),
        _ => 0,
    });
    assert_eq!(sizes.sum::<usize>(), 65_535);
    // Heads and empty answers need no window.
    server.get(5, "/size/0");
    assert_eq!(server.got(), [head(5, 200, Some("0"), true)]);
    server.open_window(0, 100_000);
    let got = server.got();
    let brief: Vec<_> = got
        .iter()
        .map(|got| match got {
            Got::Data(stream, text, is_end) => (*stream, text.len(), *is_end),
            got => panic!("{got:?}"),
        })
        .collect();
    assert_eq!(
        brief.iter().filter(|(_, _, is_end)| *is_end).count(),
        2,
        "{brief:?}"
    );
}

/// An answer without a length ends exactly where the window does.
#[test]
fn the_end_needs_no_window() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    tap.give(vec![0; 65_535]);
    server.get(1, "/");
    assert_eq!(server.body(1), (65_535, false));
    // An application that has nothing more to say is no fault of the visitor.
    server.wait(SECOND * 600);
    assert_eq!(server.got(), []);
    tap.finish();
    server.run();
    assert_eq!(server.got(), [Got::Data(1, vec![], true)]);
}

#[test]
fn no_part_is_asked_for_before_it_can_leave() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    for _ in 0..20 {
        tap.give(vec![0; 65_535]);
    }
    server.get(1, "/");
    // One that left and one that waits.
    assert_eq!(tap.asked(), 2);
    server.open_window(1, 1);
    server.open_window(0, 1);
    assert_eq!(tap.asked(), 2);
}

/// Answers that give exactly what they are told keep nothing here, whatever the windows
/// and the other answers are.
#[test]
fn an_answer_hears_how_much_can_leave() {
    thread_local! {
        static TOLD: Cell<usize> = const { Cell::new(0) };
    }
    /// An answer without an end that keeps to what it was told, and a count of what it
    /// gave.
    struct Endless(Rc<Cell<usize>>);
    impl Body for Endless {
        type Data = Bytes;
        type Error = AnyError;
        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, AnyError>>> {
            let told = TOLD.take();
            self.0.set(self.0.get() + told);
            Poll::Ready(Some(Ok(Frame::data(vec![0; told].into()))))
        }
    }
    let given = Rc::new(Cell::new(0));
    let taken = Rc::clone(&given);
    let limits = Limits::default();
    let server = Server::silent(limits, move |_| {
        let body: AnyBody = Box::pin(Endless(Rc::clone(&taken)));
        async { Response::new(body) }
    });
    let mut server = server.change(|old| old.telling(|_, room| TOLD.set(room)));
    server.send(PREFACE);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 20)]));
    for stream in [1, 3, 5] {
        server.get(stream, "/");
    }
    let mut sent = 0;
    let mut random = Random(7);
    for _ in 0..200 {
        let by = 1 + u32::try_from(random.below(200_000)).unwrap();
        server.open_window(0, by);
        server.open_window([1, 3, 5][random.below(3)], by);
        for got in server.got() {
            if let Got::Data(_, text, _) = got {
                sent += text.len();
            }
        }
        // Each may keep the least that it is asked for.
        let waiting = given.get() - sent;
        assert!(waiting <= 3 * 1_024, "{waiting}");
    }
    assert!(sent > 10_000_000, "{sent}");
}

thread_local! {
    /// The answers that are not dropped, and those that heard that nobody asks for more.
    static OPEN: Cell<usize> = const { Cell::new(0) };
    static READ: Cell<usize> = const { Cell::new(0) };
    /// Uploads that somebody still reads after the answer.
    static UPLOADS: RefCell<Vec<Upload>> = const { RefCell::new(Vec::new()) };
}

/// An answer that is counted for as long as it exists.
struct Counted(AnyBody);

impl Counted {
    fn answer(answer: Response<AnyBody>) -> Response<AnyBody> {
        OPEN.set(OPEN.get() + 1);
        answer.map(|body| Box::pin(Self(body)) as AnyBody)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        OPEN.set(OPEN.get() - 1);
    }
}

impl Body for Counted {
    type Data = Bytes;
    type Error = AnyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, AnyError>>> {
        self.0.as_mut().poll_frame(cx)
    }

    fn size_hint(&self) -> SizeHint {
        self.0.size_hint()
    }
}

/// A connection that keeps its answers. The visitor allows `window` bytes of each.
fn keeping(window: u32) -> Server {
    OPEN.set(0);
    READ.set(0);
    let server = Server::silent(Limits::default(), |request: Request<Upload>| async move {
        let answer = match request.uri().path() {
            "/panic" => panic!("the application of a test"),
            "/early" => {
                UPLOADS.with_borrow_mut(|uploads| uploads.push(request.into_body()));
                whole("")
            }
            // The engine gives a 502 in place of this one.
            "/switch" => {
                let mut answer = whole("");
                *answer.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                answer
            }
            "/short" => {
                let tap = Tap::with_length(10);
                tap.give("12345");
                tap.finish();
                tap.answer()
            }
            _ => usual(request).await,
        };
        Counted::answer(answer)
    });
    let mut server = server.change(|old| old.keeping(|_, _| READ.set(READ.get() + 1)));
    server.send(PREFACE);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(window)]));
    server.got();
    server
}

#[test]
fn a_kept_answer_stays_until_the_visitor_allowed_all_of_it() {
    let mut server = keeping(1);
    for stream in [1, 3, 5] {
        server.get(stream, "/size/5");
    }
    // Whoever made them is free at once.
    assert_eq!((OPEN.get(), READ.get()), (3, 3));
    server.open_window(1, 3);
    assert_eq!(OPEN.get(), 3);
    server.open_window(1, 1);
    assert_eq!(OPEN.get(), 2);
    // The visitor gives one up, and leaves before the end of the other.
    server.send(&raw(kind::RST_STREAM, 0, 3, &CANCEL.to_be_bytes()));
    assert_eq!(OPEN.get(), 1);
    assert!(server.end().is_err());
    drop(server);
    assert_eq!((OPEN.get(), READ.get()), (0, 3));
}

#[test]
fn a_kept_answer_stays_until_the_socket_took_its_last_byte() {
    for has_layer in [false, true] {
        for path in ["/size/0", "/size/5", "/size/16000", "/switch"] {
            let what = format!("{path} {has_layer}");
            let mut server = keeping(1 << 20);
            if has_layer {
                server.add_layer(b"");
            }
            server.set_room(0);
            server.get(1, path);
            assert_eq!((OPEN.get(), READ.get()), (1, 1), "{what}");
            // The request is over for the engine, so nothing changes for this answer.
            assert_eq!(server.connection.open(), 0, "{what}");
            server.send(&raw(kind::RST_STREAM, 0, 1, &CANCEL.to_be_bytes()));
            server.set_room(8);
            assert_eq!(OPEN.get(), 1, "{what}");
            server.set_room(1 << 20);
            assert_eq!((OPEN.get(), READ.get()), (0, 1), "{what}");
            // One that leaves at once is not here any more when the next request comes.
            for stream in [3, 5, 7] {
                server.get(stream, path);
                assert_eq!(OPEN.get(), 0, "{what}");
            }
        }
    }
}

#[test]
fn a_kept_answer_goes_with_an_end_that_is_not_its_own() {
    // The application gives less than it said.
    let mut server = keeping(1 << 20);
    server.get(1, "/short");
    let got = server.got();
    assert_eq!(got.last(), Some(&Got::Reset(1, INTERNAL_ERROR)), "{got:?}");
    assert_eq!((OPEN.get(), READ.get()), (0, 1));

    // The visitor breaks a rule while one answer is in the output and one waits.
    let mut server = keeping(1);
    server.get(1, "/size/5");
    server.set_room(0);
    server.get(3, "/size/0");
    assert_eq!(OPEN.get(), 2);
    server.send(&raw(kind::DATA, 0, 0, b""));
    assert_eq!(OPEN.get(), 1);
    server.set_room(1 << 20);
    assert_eq!(OPEN.get(), 0);

    // The same, and the socket takes the answer but not the goodbye after it.
    let mut server = keeping(1 << 20);
    server.add_layer(b"");
    server.set_room(0);
    server.get(1, "/size/5");
    server.send(&raw(kind::DATA, 0, 0, b""));
    assert_eq!(OPEN.get(), 1);
    server.set_room(server.in_layer());
    assert_eq!(OPEN.get(), 0);
    assert!(!server.is_shut());
    assert!(server.in_layer() > 0, "the goodbye waits");

    // The visitor resets a stream whose answer is in the output and whose upload goes on.
    // The end of another answer waits there too, and that one is not reset.
    let mut server = keeping(1 << 20);
    server.set_room(0);
    let heads = [1, 3].map(|stream| server.head(stream, "POST", "/early", &[], false));
    server.send(&heads.concat());
    assert_eq!((OPEN.get(), server.connection.open()), (2, 2));
    server.send(&raw(kind::RST_STREAM, 0, 1, &CANCEL.to_be_bytes()));
    assert_eq!((OPEN.get(), server.connection.open()), (1, 1));
    server.set_room(1 << 20);
    assert_eq!((OPEN.get(), server.connection.open()), (0, 1));

    // Something panics in the task of the connection.
    let mut server = keeping(1);
    server.get(1, "/size/5");
    server.set_room(0);
    server.get(3, "/size/0");
    assert_eq!(OPEN.get(), 2);
    let task = std::panic::AssertUnwindSafe(move || server.get(5, "/panic"));
    assert!(std::panic::catch_unwind(task).is_err());
    assert_eq!(OPEN.get(), 0);
}

#[test]
fn uploads_get_more_window_when_the_application_took_them() {
    let steps = Rc::new(Cell::new(0));
    let taken = Rc::clone(&steps);
    let mut server = Server::new(move |request| {
        let steps = Rc::clone(&taken);
        async move {
            let mut upload = request.into_body();
            if request_waits(&steps).await {
                collect(&mut upload).await.unwrap();
            }
            whole("")
        }
    });
    server.request(1, "POST", "/", &[]);
    server.data(1, &[0; 16_384], false);
    server.data(1, &[0; 16_384], false);
    server.data(1, &[0; 16_384], false);
    assert_eq!(server.got(), []);
    // The application starts to read.
    steps.set(1);
    STEPS.take().unwrap().wake();
    server.run();
    assert_eq!(server.got(), [Got::Window(1, 3 * 16_384)]);
    server.data(1, &[], true);
    assert_eq!(server.got(), [head(1, 200, Some("0"), true)]);
}

/// 16 uploads that nobody reads leave 16 bytes of the shared window. The next one can go
/// on only by so little at a time that it would take forever.
#[test]
fn the_shared_window_does_not_open_for_a_few_bytes() {
    let mut server = Server::new(|request| async move {
        let is_read = request.method() == "PUT";
        let mut upload = request.into_body();
        if !is_read {
            std::future::pending::<()>().await;
        }
        collect(&mut upload).await.unwrap();
        whole("")
    });
    let mut room = 1 << 20;
    for stream in (1..32).step_by(2) {
        server.request(stream, "POST", "/", &[]);
        for size in [16_384, 16_384, 16_384, 16_383] {
            server.data(stream, &vec![b'a'; size], false);
            room -= size;
        }
    }
    assert_eq!((room, server.connection.is_full()), (16, false));
    server.request(33, "PUT", "/", &[]);
    server.got();
    server.data(33, &vec![b'a'; room], false);
    assert_eq!((server.got(), server.connection.is_full()), (vec![], true));
}

/// The application keeps its first part for a while, and the next ones wait.
#[test]
fn the_shared_window_is_full_until_the_visitor_was_told_otherwise() {
    let uploads = Rc::new(RefCell::new(Vec::new()));
    let kept = Rc::clone(&uploads);
    let mut server = Server::new(move |request| {
        kept.borrow_mut().push(request.into_body());
        std::future::pending()
    });
    for stream in (1..32).step_by(2) {
        assert!(!server.connection.is_full());
        server.request(stream, "POST", "/", &[]);
        for _ in 0..4 {
            server.data(stream, &[b'a'; 16_384], false);
        }
    }
    assert!(server.connection.is_full());
    server.got();
    // The application gives up all uploads while the visitor reads nothing.
    server.set_room(0);
    server.send(&raw(kind::PING, 0, 0, &[0; 8]));
    uploads.borrow_mut().clear();
    server.run();
    // The window opens in several frames, and the last one counts.
    let mut told = 0;
    for _ in 0..1_000 {
        if told == 1 << 20 {
            break;
        }
        assert!(server.connection.is_full());
        server.set_room(1);
        for got in server.got_whole() {
            match got {
                Got::Window(0, by) => told += by,
                got => assert!(matches!(got, Got::PingAck(_)), "{got:?}"),
            }
        }
    }
    assert_eq!((told, server.connection.is_full()), (1 << 20, false));
}

#[test]
fn every_part_that_was_taken_opens_the_window() {
    let steps = Rc::new(Cell::new(0));
    let taken = Rc::clone(&steps);
    let mut server = Server::new(move |request| {
        let steps = Rc::clone(&taken);
        async move {
            let mut upload = request.into_body();
            part(&mut upload).await.unwrap().unwrap();
            request_waits(&steps).await;
            collect(&mut upload).await.unwrap();
            whole("")
        }
    });
    server.request(1, "POST", "/", &[]);
    for _ in 0..4 {
        server.data(1, &[0; 16_384], false);
    }
    assert_eq!(server.got(), []);
    steps.set(1);
    STEPS.take().unwrap().wake();
    server.run();
    let opened = server.got().into_iter().map(|got| match got {
        Got::Window(1, by) => by,
        got => panic!("{got:?}"),
    });
    assert_eq!(opened.sum::<u32>(), 65_536);
}

/// Waits until the test counts one step.
async fn request_waits(steps: &Rc<Cell<u32>>) -> bool {
    let steps = Rc::clone(steps);
    std::future::poll_fn(move |cx| {
        if steps.get() > 0 {
            return std::task::Poll::Ready(true);
        }
        STEPS.with_borrow_mut(|waiting| *waiting = Some(cx.waker().clone()));
        std::task::Poll::Pending
    })
    .await
}

thread_local! {
    static STEPS: RefCell<Option<std::task::Waker>> = const { RefCell::new(None) };
}

#[test]
fn more_bytes_than_the_window_of_a_stream() {
    let mut server = Server::new(async |request| {
        let _upload = request.into_body();
        std::future::pending().await
    });
    server.request(1, "POST", "/", &[]);
    for _ in 0..4 {
        server.data(1, &[0; 16_384], false);
    }
    assert_eq!(server.got(), []);
    server.data(1, &[0], false);
    // The window of the connection is open again for the others.
    assert_eq!(server.got(), [Got::Reset(1, FLOW_CONTROL_ERROR)]);
    assert_eq!(server.connection.open(), 0);
}

#[test]
fn an_answer_before_the_end_of_the_upload() {
    let mut server = Server::new(async |_| whole("no"));
    server.request(1, "POST", "/", &[("content-length", "100000")]);
    let answer = [
        head(1, 200, Some("2"), false),
        Got::Data(1, b"no".into(), true),
        Got::Reset(1, NO_ERROR),
    ];
    assert_eq!(server.got(), answer);
    // What was on its way costs nothing but its window, which opens again.
    let mut opened = 0;
    for _ in 0..200 {
        server.data(1, &[0; 16_384], false);
        for got in server.got() {
            let Got::Window(0, by) = got else {
                panic!("{got:?}");
            };
            opened += by;
        }
    }
    assert!(opened >= 200 * 16_384 - (1 << 19), "{opened}");
}

#[test]
fn an_upload_that_somebody_reads_after_the_answer() {
    let uploads = Rc::new(RefCell::new(Vec::new()));
    let taken = Rc::clone(&uploads);
    let mut server = Server::new(move |request| {
        taken.borrow_mut().push(request.into_body());
        async { whole("") }
    });
    server.request(1, "POST", "/", &[]);
    assert_eq!(server.got(), [head(1, 200, Some("0"), true)]);
    server.data(1, b"more", true);
    assert_eq!(server.connection.open(), 1);
    let mut upload = uploads.borrow_mut().pop().unwrap();
    let reading = async { collect(&mut upload).await.unwrap() };
    let mut reading = std::pin::pin!(reading);
    let waker = std::task::Waker::noop();
    for _ in 0..3 {
        let read = reading
            .as_mut()
            .poll(&mut std::task::Context::from_waker(waker));
        server.run();
        if let std::task::Poll::Ready(read) = read {
            assert_eq!(read, b"more");
            assert_eq!(server.connection.open(), 0);
            return;
        }
    }
    panic!("the upload never ends");
}

#[test]
fn the_application_learns_how_an_upload_ended() {
    type Ends = Rc<RefCell<Vec<Option<pitu_http::visitor::Error>>>>;
    let ends = Ends::default();
    let taken = Rc::clone(&ends);
    let mut server = Server::new(move |request| {
        let ends = Rc::clone(&taken);
        async move {
            let result = collect(&mut request.into_body()).await;
            ends.borrow_mut().push(result.err());
            std::future::pending().await
        }
    });
    server.request(1, "POST", "/", &[]);
    let trailers = server.fields(1, &[("x-trailer", "1")], true);
    server.send(&trailers);
    assert!(matches!(ends.borrow()[..], [None]));
    server.request(3, "POST", "/", &[]);
    let trailers = server.fields(3, &[(":path", "/")], true);
    server.send(&trailers);
    assert_eq!(server.got(), [Got::Reset(3, PROTOCOL_ERROR)]);
}

#[test]
fn the_word_to_go_on() {
    let expects = [("expect", "100-continue"), ("content-length", "2")];
    let go_on = |stream| head(stream, 100, None, false);
    let mut server = Server::new(usual);
    server.request(1, "POST", "/", &expects);
    assert_eq!(server.got(), [go_on(1)]);
    server.data(1, b"ab", true);
    let answer = [
        head(1, 200, Some("2"), false),
        Got::Data(1, b"ab".into(), true),
    ];
    assert_eq!(server.got(), answer);

    // The body came at once.
    let mut bytes = server.head(3, "POST", "/", &expects, false);
    bytes.extend(data(3, b"ab", false));
    server.send(&bytes);
    assert_eq!(server.got(), []);
    server.data(3, b"", true);
    assert_eq!(server.got().len(), 2);

    // Nobody wants the body.
    let mut server = Server::new(async |_| whole(""));
    server.request(1, "POST", "/", &expects);
    assert_eq!(
        server.got(),
        [head(1, 200, Some("0"), true), Got::Reset(1, NO_ERROR)]
    );
}

#[test]
fn the_order_of_answers() {
    // The streams of the full frames, and who ends first.
    let order = |priorities: &[&str]| {
        let mut server = Server::new(usual);
        server.open_window(0, 1 << 20);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 20)]));
        server.got();
        let mut bytes = Vec::new();
        for (number, priority) in (0..).zip(priorities) {
            let header = [("priority", *priority)];
            bytes.extend(server.head(2 * number + 1, "GET", "/size/60000", &header, true));
        }
        server.send(&bytes);
        let got = server.got().into_iter();
        got.filter_map(|got| match got {
            Got::Data(stream, _, true) => Some(stream),
            _ => None,
        })
        .collect::<Vec<_>>()
    };
    assert_eq!(order(&["u=5", "u=1", "u=3"]), [3, 5, 1]);
}

#[test]
fn answers_take_turns_until_the_visitor_has_priorities() {
    let first = |value: Option<&[u8]>| {
        let mut server = Server::new(usual);
        server.open_window(0, 1 << 20);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 20)]));
        server.got();
        let mut bytes = Vec::new();
        if let Some(value) = value {
            // It names a request that did not come yet, which is allowed.
            let payload = [&1_u32.to_be_bytes()[..], value].concat();
            bytes.extend(raw(kind::PRIORITY_UPDATE, 0, 0, &payload));
        }
        bytes.extend(server.head(1, "GET", "/size/100000", &[], true));
        bytes.extend(server.head(3, "GET", "/size/100000", &[], true));
        server.send(&bytes);
        let got = server.got().into_iter();
        let streams = got.filter_map(|got| match got {
            Got::Data(stream, ..) => Some(stream),
            _ => None,
        });
        streams.take(4).collect::<Vec<_>>()
    };
    assert_eq!(first(None), [1, 3, 1, 3]);
    assert_eq!(first(Some(b"u=3")), [1, 1, 1, 1]);
}

#[test]
fn a_frame_and_a_record_have_the_same_end() {
    let mut server = Server::new(usual);
    server.get(1, "/size/40000");
    let sizes: Vec<_> = server
        .got()
        .iter()
        .filter_map(|got| match got {
            Got::Data(_, text, _) => Some(text.len()),
            _ => None,
        })
        .collect();
    assert!(sizes[0] < 16_375 && sizes[1] == 16_375, "{sizes:?}");
}

#[test]
fn more_requests_than_allowed() {
    let mut server = Server::new(usual);
    for number in 0..100 {
        server.get(2 * number + 1, "/never");
    }
    assert_eq!((server.got(), server.connection.open()), (vec![], 100));
    server.get(201, "/size/0");
    assert_eq!(server.got(), [Got::Reset(201, REFUSED_STREAM)]);
    server.send(&raw(kind::RST_STREAM, 0, 1, &[0; 4]));
    server.get(203, "/size/0");
    assert_eq!(server.got(), [head(203, 200, Some("0"), true)]);
}

#[test]
fn a_ping_gets_its_answer_also_from_a_busy_connection() {
    let mut server = Server::new(usual);
    server.get(1, "/size/1000000");
    server.got();
    server.frame(|output| write::ping(output, *b"12345678"));
    assert_eq!(server.got(), [Got::PingAck(*b"12345678")]);
}

#[test]
fn a_clean_end() {
    let mut server = Server::new(usual);
    server.request(1, "POST", "/", &[]);
    server.connection.goodbye().say();
    server.run();
    let most = (1 << 31) - 1;
    let got = server.got();
    let [Got::Goaway(last, NO_ERROR), Got::Ping(ping)] = got[..] else {
        panic!("{got:?}");
    };
    assert_eq!(last, most);
    // Requests that were on their way still count.
    server.get(3, "/size/0");
    assert_eq!(server.got(), [head(3, 200, Some("0"), true)]);
    server.frame(|output| write::ping_ack(output, ping));
    assert_eq!(server.got(), [Got::Goaway(3, NO_ERROR)]);
    // Later ones have no effect, and the visitor knows it.
    server.get(5, "/size/0");
    assert_eq!(server.got(), []);
    // The open one goes on to its end.
    server.wait(SECOND * 5);
    assert!(!server.is_shut());
    server.data(1, b"x", true);
    assert_eq!(server.got().len(), 2);
    assert!(server.is_shut() && server.ended.is_none());
    assert!(server.end().is_ok());
}

#[test]
fn a_visitor_in_the_middle_of_an_upload_has_longer_to_close() {
    let mut server = Server::new(usual);
    server.request(1, "POST", "/size/0", &[]);
    let part = raw(kind::DATA, 0, 1, &[7; 100]);
    server.send(&part[..50]);
    server.connection.goodbye().say();
    server.wait(SECOND * 2);
    assert!(server.is_shut() && server.ended.is_none());
    server.wait(SECOND * 2);
    assert!(server.ended.is_none());
    server.wait(SECOND * 3);
    assert!(matches!(server.ended, Some(Ok(()))));
}

#[test]
fn a_visitor_that_does_not_answer_the_goodbye() {
    let mut server = Server::new(usual);
    server.connection.goodbye().say();
    server.wait(SECOND / 2);
    assert_eq!(server.got().len(), 2);
    server.wait(SECOND);
    assert_eq!(server.got(), [Got::Goaway(0, NO_ERROR)]);
    // It does not close the connection either.
    assert!(server.is_shut() && server.ended.is_none());
    server.wait(SECOND);
    assert!(matches!(server.ended, Some(Ok(()))));
}

#[test]
fn a_quiet_connection_ends() {
    let mut server = Server::new(usual);
    server.get(1, "/size/0");
    server.got();
    server.wait(SECOND * 59);
    assert_eq!(server.got(), []);
    server.get(3, "/size/0");
    server.got();
    server.wait(SECOND * 59);
    assert_eq!(server.got(), []);
    server.wait(SECOND * 3);
    let got = server.got();
    assert!(matches!(
        got[..],
        [Got::Goaway(..), Got::Ping(_), Got::Goaway(3, NO_ERROR)]
    ));
    // A visitor that only sends PING does not keep it open.
    let mut server = Server::new(usual);
    for _ in 0..70 {
        server.wait(SECOND);
        server.frame(|output| write::ping(output, [0; 8]));
    }
    assert!(server.is_shut());
}

#[test]
fn an_open_request_keeps_the_connection() {
    let mut server = Server::new(usual);
    server.get(1, "/never");
    server.wait(SECOND * 86_400);
    assert!(server.ended.is_none() && server.connection.deadline().is_none());
}

#[test]
fn the_visitor_leaves() {
    let mut server = Server::new(usual);
    server.get(1, "/size/0");
    assert!(server.end().is_ok());

    let mut server = Server::new(usual);
    server.get(1, "/never");
    assert!(matches!(server.end(), Err(Error::Left)));

    let mut server = Server::new(usual);
    server.send(&[0, 0]);
    assert!(matches!(server.end(), Err(Error::Left)));

    // It says so first, and gets the answer that is open.
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    server.get(1, "/");
    server.frame(|output| write::goaway(output, 0, frame::Code::NoError));
    tap.finish();
    server.run();
    let got = server.got();
    assert!(
        matches!(
            got[..],
            [.., Got::Data(1, _, true), Got::Goaway(1, NO_ERROR)]
        ),
        "{got:?}"
    );
    assert!(server.is_shut());
}

/// Nothing of a request stays when its visitor gives it up.
#[test]
fn a_reset_stops_the_work() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |request| {
        let tap = taken.clone();
        async move {
            if request.uri().path() == "/wait" {
                let mut upload = request.into_body();
                part(&mut upload).await;
            }
            tap.answer()
        }
    });
    server.get(1, "/");
    assert!(tap.is_held());
    server.request(3, "POST", "/wait", &[]);
    for stream in [1, 3] {
        server.send(&raw(kind::RST_STREAM, 0, stream, &CANCEL.to_be_bytes()));
    }
    assert_eq!(server.connection.open(), 0);
    let held = Rc::new(());
    drop(held);
    tap.give("late");
    server.run();
    assert!(matches!(server.got()[..], [Got::Head { .. }]));
}

/// TLS can have a message of its own to send, so its first word about an answer is that
/// there is no room, and later it takes the whole answer and keeps the end of it.
#[test]
fn an_answer_does_not_stay_in_the_layer_below() {
    let mut own = Vec::new();
    write::ping(&mut own, [7; 8]);
    let start = || {
        let mut server = Server::new(usual);
        server.set_room(0);
        server.add_layer(&own);
        server.get(1, "/size/1000");
        server.set_room(own.len() + 100);
        server
    };
    let mut server = start();
    server.set_room(usize::MAX);
    let got = server.got();
    assert_eq!(got[0], Got::Ping([7; 8]));
    assert_eq!(got[2], Got::Data(1, vec![b'x'; 1_000], true));

    // Nobody takes that end, which is as if nobody took the answer.
    let mut server = start();
    server.wait(SECOND * 190);
    assert!(matches!(
        server.ended,
        Some(Err(Error::Limit(Limit::Patience)))
    ));
}

/// The body of an answer is not kept while a slow visitor takes its last part.
#[test]
fn the_application_is_free_after_the_last_part() {
    let tap = Tap::with_length(100_000);
    tap.give(vec![0; 100_000]);
    let taken = RefCell::new(Some(tap.answer()));
    let mut server = Server::new(move |_| {
        let answer = taken.borrow_mut().take().unwrap();
        async { answer }
    });
    server.get(1, "/");
    assert_eq!(server.body(1), (65_535, false));
    assert!(!tap.is_held());
}

/// Each answer says how long nothing of it may move, and who is the reason does not
/// matter.
#[test]
fn an_answer_that_stands_still() {
    let tap = Tap::default();
    let taken = tap.clone();
    let limits = Limits::default();
    let server = Server::silent(limits, move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    let mut server = server.change(|old| old.limited(|_| SECOND * 10));
    server.send(PREFACE);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(100)]));
    // An application that says nothing, a request that goes on, and a window that is
    // empty.
    server.get(1, "/");
    server.got();
    server.wait(SECOND * 8);
    server.request(3, "POST", "/", &[]);
    server.wait(SECOND * 3);
    assert_eq!(server.got().pop(), Some(Got::Reset(1, CANCEL)));
    for _ in 0..5 {
        server.wait(SECOND * 6);
        server.data(3, b"x", false);
    }
    assert_eq!(server.connection.open(), 1);
    tap.give(vec![0; 1_000]);
    server.run();
    for _ in 0..5 {
        server.wait(SECOND * 9);
        server.open_window(3, 1);
    }
    assert_eq!(server.connection.open(), 1);
    server.wait(SECOND * 11);
    assert_eq!(server.connection.open(), 0);
    assert_eq!(server.got().pop(), Some(Got::Reset(3, CANCEL)));
    assert!(server.ended.is_none());
}

/// The limit is one of the answer, and an upload can go on after that.
#[test]
fn an_upload_that_stands_still_after_its_answer() {
    for with_body in [false, true] {
        let limits = Limits {
            upload_grace: None,
            ..Limits::default()
        };
        let kept = Rc::new(RefCell::new(None));
        let reads = Rc::clone(&kept);
        let server = Server::silent(limits, move |request: Request<Upload>| {
            *reads.borrow_mut() = Some(request.into_body());
            async move { whole(if with_body { "abc" } else { "" }) }
        });
        let mut server = server.change(|old| old.limited(|_| SECOND * 10));
        server.send(PREFACE);
        server.frame(|output| write::settings(output, &[]));
        server.request(1, "POST", "/", &[]);
        server.got();
        server.wait(SECOND * 30);
        assert_eq!(server.connection.open(), 1, "{with_body}");
        assert_eq!(server.got(), [], "{with_body}");
        server.data(1, b"x", true);
        // The application is done with it.
        drop(kept.borrow_mut().take());
        server.run();
        assert_eq!(server.connection.open(), 0, "{with_body}");
        assert!(server.ended.is_none());
    }
}

#[test]
fn an_answer_with_a_date() {
    let limits = Limits::default();
    let server = Server::silent(limits, usual);
    let mut server = server
        .change(|old| old.dated(|| HeaderValue::from_static("Thu, 24 Dec 2026 00:00:00 GMT")));
    server.send(PREFACE);
    server.frame(|output| write::settings(output, &[]));
    server.got();
    let many: Vec<_> = (0..301).map(|_| ("a", "")).collect();
    server.request(1, "GET", "/", &many);
    let Got::Head { headers, .. } = &server.got()[0] else {
        panic!("no head");
    };
    assert_eq!(headers[0].0, "date");
}

#[test]
fn a_refusal_names_its_reason() {
    let error = Error::Refused(Rule::Request(Refusal::Length));
    assert!(
        error
            .to_string()
            .starts_with("the connection was refused: ")
    );
    assert_eq!(
        Error::Limit(Limit::Resets).to_string(),
        "the visitor is over a limit: too many requests ended early"
    );
    let _ = Response::new(());
}

/// The application asks for the upload, and answers before the word can leave.
#[test]
fn the_word_to_go_on_is_left_out_when_the_answer_is_there() {
    let answer = Tap::default();
    let told = answer.clone();
    let mut server = Server::new(move |request| {
        let mut told = told.clone();
        async move {
            if request.method() == "GET" {
                return whole("first");
            }
            let mut upload = request.into_body();
            std::future::poll_fn(|cx| {
                assert!(Pin::new(&mut upload).poll_frame(cx).is_pending());
                Pin::new(&mut told).poll_frame(cx).map(drop)
            })
            .await;
            let mut answer = whole("");
            *answer.status_mut() = StatusCode::UNAUTHORIZED;
            answer
        }
    });
    // The first answer waits for room, so nothing else can leave.
    server.set_room(0);
    server.get(1, "/");
    server.request(3, "POST", "/", &[("expect", "100-continue")]);
    answer.finish();
    server.run();
    server.set_room(usize::MAX);
    let got = server.got();
    let heads = got.iter().filter_map(|got| match got {
        Got::Head { stream, status, .. } => Some((*stream, *status)),
        _ => None,
    });
    assert_eq!(heads.collect::<Vec<_>>(), [(1, 200), (3, 401)]);
}
