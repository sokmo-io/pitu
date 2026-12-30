//! Sequences of usual steps that other servers got wrong in their combination.

use std::cell::RefCell;
use std::io::ErrorKind;
use std::rc::Rc;

use pitu_http::http2::frame::{self, HEAD_BYTES, MOST_PAYLOAD, Setting, flag, kind, write};
use pitu_http::http2::{Error, Rule};

use crate::server::{Got, Server, raw, usual, whole};

const NO_ERROR: u32 = 0;
const FRAME_SIZE_ERROR: u32 = 6;
const CANCEL: u32 = 8;

/// The bytes of all bodies, and whether the last frame of one was there.
fn text(got: Vec<Got>) -> (Vec<u8>, bool) {
    let (mut all, mut has_end) = (Vec::new(), false);
    for got in got {
        if let Got::Data(_, text, is_end) = got {
            all.extend(text);
            has_end |= is_end;
        }
    }
    (all, has_end)
}

/// `SETTINGS_MAX_FRAME_SIZE` is about the frames that its sender takes, and Pitu announced
/// no size of its own. See RFC 9113, section 4.2.
#[test]
fn the_frame_size_of_the_visitor_is_not_the_one_of_the_server() {
    let most = MOST_PAYLOAD as usize;
    let start = || {
        let mut server = Server::new(usual);
        server.frame(|output| write::settings(output, &[Setting::MaxFrameSize(65_535)]));
        assert_eq!(server.got(), [Got::SettingsAck]);
        server.request(1, "POST", "/", &[]);
        server
    };
    let mut server = start();
    server.data(1, &vec![b'x'; most], true);
    assert_eq!(server.body(1), (most, true));

    let mut server = start();
    server.data(1, &vec![b'x'; most + 1], true);
    assert_eq!(server.got(), [Got::Goaway(1, FRAME_SIZE_ERROR)]);
    let end = server.end();
    let rule = Rule::Frame(frame::Rule::TooLarge);
    assert!(
        matches!(end, Err(Error::Refused(broken)) if broken == rule),
        "{end:?}"
    );
}

/// The table belongs to the connection. A block counts also when its stream is over before
/// anybody could look at the request.
#[test]
fn a_block_in_two_parts_stays_in_the_table_after_a_reset() {
    let field = [("x-kept", "from the first")];
    let length = Server::new(usual).head(1, "GET", "/", &field, true).len() - HEAD_BYTES;
    for cut in 0..=length {
        let seen = Rc::new(RefCell::new(None));
        let last = Rc::clone(&seen);
        let mut server = Server::new(move |request| {
            *last.borrow_mut() = request.headers().get("x-kept").cloned();
            usual(request)
        });
        let first = server.head(1, "GET", "/", &field, true);
        let (start, rest) = first[HEAD_BYTES..].split_at(cut);
        let bytes = [
            raw(kind::HEADERS, flag::END_STREAM, 1, start),
            raw(kind::CONTINUATION, flag::END_HEADERS, 1, rest),
            raw(kind::RST_STREAM, 0, 1, &CANCEL.to_be_bytes()),
        ];
        server.send(&bytes.concat());
        assert_eq!(server.got(), [], "{cut}");
        assert_eq!(server.connection.open(), 0, "{cut}");

        seen.take();
        let next = server.head(3, "GET", "/", &field, true);
        // The newest entry of the table, which is the first one after the 61 fixed ones.
        assert_eq!(next.last(), Some(&(0x80 + 62)));
        server.send(&next);
        let got = server.got();
        assert!(
            matches!(
                got[..],
                [Got::Head {
                    stream: 3,
                    status: 200,
                    ..
                }]
            ),
            "{cut}: {got:?}"
        );
        assert_eq!(seen.take().unwrap(), field[0].1, "{cut}");
    }
}

/// Nothing but the visitor holds up the answer, so no deadline may be needed for the end.
#[test]
fn a_goodbye_while_the_window_is_closed_loses_nothing() {
    const SIZE: usize = 200_000;
    const WINDOW: usize = 65_535;
    const STEP: u32 = 10_000;
    let body: Vec<u8> = (0_u8..251).cycle().take(SIZE).collect();
    for is_together in [false, true] {
        let answer = body.clone();
        let mut server = Server::new(move |_| {
            let answer = answer.clone();
            async move { whole(answer) }
        });
        server.get(1, "/");
        let (mut arrived, has_end) = text(server.got());
        assert_eq!((arrived.len(), has_end), (WINDOW, false));

        server.connection.goodbye().say();
        server.run();
        let got = server.got();
        let [Got::Goaway(_, NO_ERROR), Got::Ping(ping)] = got[..] else {
            panic!("{got:?}");
        };
        let mut bytes = Vec::new();
        write::ping_ack(&mut bytes, ping);
        if !is_together {
            server.send(&std::mem::take(&mut bytes));
            assert_eq!(server.got(), [Got::Goaway(1, NO_ERROR)]);
        }
        while arrived.len() < SIZE {
            assert!(!server.is_shut(), "after {} bytes", arrived.len());
            // One window alone lets nothing through.
            write::window_update(&mut bytes, 1, STEP);
            server.send(&std::mem::take(&mut bytes));
            assert_eq!(text(server.got()), (Vec::new(), false));
            server.open_window(0, STEP);
            let (more, has_end) = text(server.got());
            let expected = (SIZE - arrived.len()).min(STEP as usize);
            assert_eq!(more.len(), expected, "after {} bytes", arrived.len());
            arrived.extend(more);
            assert_eq!(has_end, arrived.len() == SIZE);
        }
        assert!(arrived == body, "other bytes than those of the answer");
        // No time went by.
        assert!(server.is_shut());
        assert!(server.end().is_ok());
    }
}

/// A write of 0 bytes says that the socket takes no more, and nobody wakes the task later.
/// To ask again could go on forever.
#[test]
fn a_socket_that_takes_nothing_more_ends_the_connection() {
    let expects = [("expect", "100-continue"), ("content-length", "2")];
    // Inside of `100 Continue`, of the head of an answer and of its body.
    for (method, path, more, room) in [
        ("POST", "/", &expects[..], 5),
        ("GET", "/size/5000", &[], 5),
        ("GET", "/size/5000", &[], 1_000),
    ] {
        for has_waited in [false, true] {
            let case = format!("{method} {path}, {room} bytes, {has_waited}");
            let mut server = Server::new(usual);
            server.writes();
            server.set_room(room);
            if !has_waited {
                server.stop_taking();
            }
            server.request(1, method, path, more);
            if has_waited {
                assert!(server.ended.is_none(), "{case}");
                server.stop_taking();
            }
            let end = server.ended.take();
            assert!(
                matches!(&end, Some(Err(Error::Io(error))) if error.kind() == ErrorKind::WriteZero),
                "{case}: {end:?}"
            );
            assert_eq!(server.bytes().len(), room, "{case}");
            // The part, the wait if there was one, and the 0 bytes.
            assert_eq!(server.writes(), 2 + usize::from(has_waited), "{case}");
        }
    }
}

#[test]
fn a_reset_never_completes_an_upload() {
    use http_body::Body;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    let kept = Rc::new(RefCell::new(None));
    let taken = Rc::clone(&kept);
    let mut server = Server::new(move |request| {
        let taken = Rc::clone(&taken);
        async move {
            let mut upload = request.into_body();
            assert_eq!(
                crate::server::part(&mut upload).await.unwrap().unwrap(),
                "x"
            );
            taken.replace(Some(upload));
            std::future::pending().await
        }
    });
    server.request(1, "POST", "/", &[]);
    server.data(1, b"x", false);
    server.send(&raw(kind::RST_STREAM, 0, 1, &CANCEL.to_be_bytes()));
    let mut upload = kept.take().unwrap();
    let last = Pin::new(&mut upload).poll_frame(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(
        last,
        Poll::Ready(Some(Err(pitu_http::visitor::Error::Left)))
    ));
}

#[test]
fn a_socket_failure_after_goodbye_only_matters_with_an_open_stream() {
    for open in [false, true] {
        let mut server = Server::new(usual);
        if open {
            server.get(1, "/never");
        }
        server.connection.goodbye().say();
        server.run();
        let got = server.got();
        let [Got::Goaway(_, NO_ERROR), Got::Ping(ping)] = got[..] else {
            panic!("{got:?}");
        };
        server.set_room(0);
        server.stop_taking();
        server.frame(|out| write::ping_ack(out, ping));
        let end = server.ended.unwrap();
        if open {
            assert!(matches!(end, Err(Error::Io(error)) if error.kind() == ErrorKind::WriteZero));
        } else {
            end.unwrap();
        }
    }
}
