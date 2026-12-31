//! Visitors that do nothing wrong, with the limits that stop the attacks.

use std::cell::Cell;
use std::rc::Rc;

use pitu_http::http2::frame::{Code, HEAD_BYTES, PREFACE, Setting, flag, kind, write};
use pitu_http::http2::{Connection, Limits};

use crate::hostile::Random;
use crate::server::{Got, SECOND, Server, Tap, data, part, raw, usual, whole};

fn goes_on(server: &Server) {
    assert!(server.ended.is_none() && !server.is_shut());
}

#[test]
fn a_page_with_many_small_files() {
    let mut server = Server::new(usual);
    server.open_window(0, 1 << 20);
    let mut stream = 1;
    for _ in 0..200 {
        let mut bytes = Vec::new();
        for _ in 0..90 {
            bytes.extend(server.head(stream, "GET", "/size/1200", &[], true));
            stream += 2;
        }
        server.send(&bytes);
        let got = server.got();
        let sizes = got.iter().map(|got| match got {
            Got::Data(_, text, _) => text.len(),
            _ => 0,
        });
        let sent: usize = sizes.sum();
        // As browsers do, a window for each answer and one for the connection.
        for number in 0..90 {
            server.open_window(stream - 2 * number - 2, 1_200);
        }
        server.open_window(0, u32::try_from(sent).unwrap());
        server.got();
        assert_eq!(server.connection.open(), 0);
    }
    goes_on(&server);
}

#[test]
fn a_visitor_that_leaves_pages_early() {
    let mut server = Server::new(usual);
    let mut stream = 1;
    // On each page 40 answers arrive and 30 are given up.
    for _ in 0..100 {
        for _ in 0..40 {
            server.get(stream, "/size/100");
            server.open_window(0, 100);
            stream += 2;
        }
        for number in 0..30 {
            server.get(stream + 2 * number, "/never");
        }
        for _ in 0..30 {
            server.send(&raw(kind::RST_STREAM, 0, stream, &[0, 0, 0, 8]));
            stream += 2;
        }
    }
    goes_on(&server);
}

#[test]
fn a_slow_phone() {
    let mut server = Server::new(usual);
    server.set_room(20_000);
    server.get(1, "/size/500000");
    let mut size = 0;
    for _ in 0..250 {
        // 2 KB a second.
        server.wait(SECOND);
        server.set_room(2_100);
        if server.has_bytes() && server.connection.open() == 1 {
            server.open_window(1, 2_000);
            server.open_window(0, 2_000);
        }
        size += 1;
    }
    assert_eq!(size, 250);
    goes_on(&server);
    server.set_room(usize::MAX);
    server.open_window(1, 1 << 20);
    server.open_window(0, 1 << 20);
    assert_eq!(server.body(1), (500_000, true));
}

/// 100 pictures side by side, on a line with 4 KB a second. The browser takes all that
/// comes, and each picture gets only 40 bytes a second.
#[test]
fn a_page_with_pictures_on_a_very_slow_line() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 20)]));
    server.open_window(0, 1 << 30);
    server.set_room(0);
    for number in 0..100 {
        let more = [("priority", "u=5, i")];
        server.request(2 * number + 1, "GET", "/size/60000", &more);
    }
    let mut seconds = 0;
    while server.connection.open() > 0 {
        assert!(seconds < 2_000, "{} are open", server.connection.open());
        server.set_room(4_000);
        server.wait(SECOND);
        seconds += 1;
    }
    server.set_room(usize::MAX);
    let got = server.got();
    let whole = got
        .iter()
        .filter(|got| matches!(got, Got::Data(_, _, true)));
    assert_eq!(whole.count(), 100);
    // Much longer than one that nobody takes would have.
    assert!(seconds > 1_400, "{seconds}");
    goes_on(&server);
}

/// Pitu ends each of them after a while, and the page asks again. The application is the
/// reason, so none of them counts against the visitor.
#[test]
fn event_streams_without_news() {
    for size in [0, 10] {
        let server = Server::silent(Limits::default(), move |_| {
            let tap = Tap::default();
            if size > 0 {
                tap.give(vec![b'x'; size]);
            }
            async move { tap.answer() }
        });
        let mut server = server.change(|old| old.limited(|_| SECOND * 10));
        server.send(PREFACE);
        server.frame(|output| write::settings(output, &[]));
        server.got();
        let mut stream = 1;
        for _ in 0..500 {
            for _ in 0..2 {
                server.get(stream, "/");
                stream += 2;
            }
            server.wait(SECOND * 11);
            server.open_window(0, 20);
            let got = server.got();
            let ended = got.iter().filter(|got| matches!(got, Got::Reset(_, 8)));
            assert_eq!(ended.count(), 2, "before {stream}: {got:?}");
            goes_on(&server);
        }
        // What the visitor drops itself counts as before, and all of its credit is there.
        for _ in 0..200 {
            goes_on(&server);
            server.get(stream, "/");
            server.send(&raw(kind::RST_STREAM, 0, stream, &[0, 0, 0, 8]));
            stream += 2;
        }
        assert!(server.is_shut());
    }
}

/// Two days with an event each 20 seconds.
#[test]
fn a_long_event_stream() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    server.get(1, "/");
    for number in 0..8_640 {
        server.wait(SECOND * 20);
        tap.give(vec![b'x'; 100]);
        server.run();
        assert_eq!(server.body(1), (100, false));
        if number % 100 == 99 {
            server.open_window(1, 10_000);
            server.open_window(0, 10_000);
        }
    }
    goes_on(&server);
}

#[test]
fn a_large_upload() {
    let mut server = Server::new(async |request| {
        let mut upload = request.into_body();
        let mut size = 0;
        while let Some(next) = part(&mut upload).await {
            size += next.unwrap().len();
        }
        whole(size.to_string())
    });
    server.request(1, "POST", "/", &[]);
    let (mut stream, mut all) = (65_536_u32, 1_048_576_u32);
    let mut sent = 0;
    while sent < 50 << 20 {
        let size = stream.min(all).min(16_384);
        assert!(size > 0, "no window after {sent}");
        server.data(1, &vec![0; size as usize], false);
        (stream, all, sent) = (stream - size, all - size, sent + size);
        for got in server.got() {
            match got {
                Got::Window(1, by) => stream += by,
                Got::Window(0, by) => all += by,
                got => panic!("{got:?}"),
            }
        }
        assert!(stream <= 65_536 && all <= 1_048_576);
    }
    server.data(1, &[], true);
    let answer = Got::Data(1, sent.to_string().into(), true);
    assert_eq!(server.got().pop(), Some(answer));
}

/// How a visitor sends an upload: as much as the windows allow, in frames with padding.
/// Returns how many bytes of the windows it used.
fn upload(size: usize, has_length: bool, padding: u8, text: usize) -> usize {
    let mut server = Server::new(async |request| {
        let (mut upload, mut arrived) = (request.into_body(), 0);
        while let Some(next) = part(&mut upload).await {
            arrived += next.unwrap().len();
        }
        whole(arrived.to_string())
    });
    server.set_record(16 * 1024);
    let length = size.to_string();
    let length = [("content-length", length.as_str())];
    server.request(1, "POST", "/", if has_length { &length } else { &[] });
    server.got();
    let (mut stream, mut all) = (65_536_usize, 1_048_576_usize);
    let (mut left, mut used) = (size, 0);
    let around = if padding == 0 {
        0
    } else {
        usize::from(padding) + 1
    };
    while left > 0 {
        // All that may leave now arrives at once.
        let mut bytes = Vec::new();
        while left > 0 && stream.min(all) > around {
            let now = left.min(text).min(stream.min(all) - around);
            if padding == 0 {
                bytes.extend(data(1, &vec![7; now], false));
            } else {
                let mut payload = vec![padding];
                payload.resize(1 + now, 7);
                payload.resize(now + around, 0);
                bytes.extend(raw(kind::DATA, flag::PADDED, 1, &payload));
            }
            (left, stream, all) = (left - now, stream - now - around, all - now - around);
            used += now + around;
        }
        assert!(
            !bytes.is_empty(),
            "{size} {padding}: closed with {left} left"
        );
        server.send(&bytes);
        for got in server.got() {
            match got {
                Got::Window(1, by) => stream += by as usize,
                Got::Window(0, by) => all += by as usize,
                got => panic!("{got:?}"),
            }
        }
        assert!(stream <= 65_536 && all <= 1_048_576);
    }
    // The end can have padding too, and needs a window for it.
    assert!(stream.min(all) >= around, "{size} {padding}: no end");
    server.data(1, &[], true);
    let answer = Got::Data(1, size.to_string().into(), true);
    assert_eq!(server.got().pop(), Some(answer));
    used
}

/// A visitor who used up its window gets the next one, also when a part of it went into
/// padding.
#[test]
fn no_upload_stops_at_a_closed_window() {
    let sizes = [
        1, 65_280, 65_281, 65_535, 65_536, 65_537, 70_000, 100_000, 131_073, 300_000,
    ];
    for size in sizes {
        for (padding, text) in [
            (0, 16_384),
            (0, 5_000),
            (1, 16_000),
            (255, 16_000),
            (255, 300),
        ] {
            for has_length in [false, true] {
                upload(size, has_length, padding, text);
            }
        }
    }
}

/// The window of the connection has 1 MiB, and all of that and more goes through it.
#[test]
fn no_upload_stops_at_the_closed_window_of_the_connection() {
    for (padding, text) in [(0, 16_384), (255, 16_000), (255, 300)] {
        for has_length in [false, true] {
            let used = upload(3 << 20, has_length, padding, text);
            assert!(used > 2 << 20, "{used}");
        }
    }
}

/// A turn ends its reads after 256 KiB, or after 16 of them. The last one can bring two TLS
/// records, so a turn reads less than 288 KiB, and none is cut. Then the requests go on.
#[test]
fn no_turn_reads_more_than_it_may() {
    for record in [
        15 * 1024,
        16 * 1024,
        16_383,
        30_000,
        40_000,
        60_000,
        100_000,
    ] {
        let mut server = Server::new(usual);
        for number in 0..8 {
            server.request(2 * number + 1, "POST", "/", &[]);
        }
        server.got();
        server.set_record(record);
        for number in 0..8 {
            server.queue(&data(2 * number + 1, &[7; 10_000], false).repeat(6));
        }
        let mut unread = server.unread();
        while unread > 0 {
            assert!(server.turn(), "{record}: nobody comes back for {unread}");
            let read = unread - server.unread();
            assert!(
                read >= unread.min(256 * 1024).min(16 * record),
                "{record}: {read}"
            );
            assert!(read < (256 + 32) * 1024, "{record}: {read}");
            assert!(read <= 16 * record, "{record}: {read}");
            let is_whole = read % record == 0 || read == unread;
            assert!(is_whole || record > 32 * 1024, "{record}: {read}");
            unread = server.unread();
        }
        server.run();
        let got = server.got();
        for number in 0..8 {
            let is_open = |got: &Got| matches!(got, Got::Window(one, _) if *one == 2 * number + 1);
            assert!(got.iter().any(is_open), "{record} {number}: {got:?}");
        }
    }
}

/// What arrived together is read before anything leaves, so that the frames for all of it
/// leave together too.
#[test]
fn the_windows_of_many_uploads_leave_together() {
    let mut server = Server::new(usual);
    server.set_record(16 * 1024);
    for number in 0..8 {
        server.request(2 * number + 1, "POST", "/", &[]);
    }
    server.got();
    server.writes();
    for number in 0..8 {
        server.queue(&data(2 * number + 1, &[7; 16_384], false).repeat(2));
    }
    server.run();
    let writes = server.writes();
    let got = server.got();
    for number in 0..8 {
        let is_open = |got: &Got| matches!(got, Got::Window(one, _) if *one == 2 * number + 1);
        assert!(got.iter().any(is_open), "{number}: {got:?}");
    }
    // 256 KiB are about one turn of a connection.
    assert!(writes <= 2, "{writes}");
}

/// Whether the visitor heard that this stream may send more.
fn is_opened(got: &[Got], stream: u32) -> bool {
    got.iter()
        .any(|got| matches!(got, Got::Window(one, _) if *one == stream))
}

/// Several uploads fill their windows at once, which is more than one turn reads.
fn burst(server: &mut Server, uploads: u32) {
    server.set_record(16 * 1024);
    for number in 0..uploads {
        server.request(2 * number + 1, "POST", "/", &[]);
    }
    server.got();
    for number in 0..uploads {
        server.queue(&data(2 * number + 1, &[7; 16_384], false).repeat(4));
    }
}

/// If the uploads at the start of a burst went on a turn earlier, those at its end would fall
/// further behind each time (issue 213).
#[test]
fn a_burst_over_several_turns_gets_its_windows_together() {
    let mut server = Server::new(usual);
    burst(&mut server, 8);
    let mut turns = 0;
    let got = loop {
        assert!(server.turn(), "nobody comes back for {}", server.unread());
        turns += 1;
        let got = server.got();
        if !got.is_empty() {
            break got;
        }
    };
    assert!(turns > 1, "a turn reads all of it");
    assert_eq!(server.unread(), 0);
    for number in 0..8 {
        assert!(is_opened(&got, 2 * number + 1), "{number}: {got:?}");
    }
}

#[test]
fn unknown_frames_cannot_hold_windows_for_another_turn() {
    let mut server = Server::new(usual);
    burst(&mut server, 1);
    server.queue(&raw(0x42, 0, 0, &[0; 16_384]).repeat(32));
    assert!(server.turn());
    assert_eq!(server.got(), []);
    assert!(server.turn());
    assert!(server.unread() > 0);
    assert!(is_opened(&server.got(), 1));
}

#[test]
fn held_windows_do_not_delay_the_last_goaway() {
    let mut server = Server::new(usual);
    burst(&mut server, 1);
    // The frame heads leave a few bytes of the upload for the second turn.
    server.set_record(4 * 1024);
    assert!(server.turn());
    assert_eq!(server.got(), []);
    let mut end = Vec::new();
    write::reset(&mut end, 1, Code::Cancel);
    write::goaway(&mut end, 0, Code::NoError);
    server.queue(&end);
    server.queue(&raw(0x42, 0, 0, &[0; 16_384]).repeat(4));
    assert!(server.turn());
    assert!(server.got().contains(&Got::Goaway(1, 0)));
}

/// What the visitor waits for never stays because of a burst.
#[test]
fn a_burst_holds_up_no_other_frame() {
    let mut server = Server::new(usual);
    server.set_record(16 * 1024);
    let mut bytes = Vec::new();
    write::ping(&mut bytes, *b"whatever");
    for number in 0..8 {
        bytes.extend(server.head(2 * number + 1, "POST", "/", &[], false));
        bytes.extend(data(2 * number + 1, &[7; 16_384], false).repeat(4));
    }
    server.queue(&bytes);
    server.turn();
    assert!(server.unread() > 0);
    let got = server.got();
    assert!(got.contains(&Got::PingAck(*b"whatever")), "{got:?}");
}

/// More can follow without an end. A visitor who used up the window of the connection does not
/// wait for that.
#[test]
fn a_visitor_without_a_window_gets_one_before_everything_is_read() {
    let mut server = Server::new(usual);
    burst(&mut server, 16);
    // Frames of a kind that nobody knows need no window.
    server.queue(&raw(0x42, 0, 0, &[0; 16_384]).repeat(64));
    let got = loop {
        assert!(server.turn(), "nobody comes back for {}", server.unread());
        let got = server.got();
        if !got.is_empty() {
            break got;
        }
    };
    assert!(server.unread() > 1024 * 1024, "{}", server.unread());
    assert!(is_opened(&got, 0) && is_opened(&got, 1), "{got:?}");
}

/// More can always be there already. So a turn also writes when its reads found no end, and
/// a visitor never waits for a frame that is ready.
#[test]
fn every_turn_writes_what_is_ready() {
    let mut server = Server::new(usual);
    server.request(1, "POST", "/", &[]);
    server.got();
    // A few bytes for each read, which are far fewer than a turn may take.
    server.set_record(10);
    let mut bytes = Vec::new();
    write::ping(&mut bytes, *b"whatever");
    bytes.extend(data(1, &[7; 16_384], false));
    server.queue(&bytes);
    server.turn();
    assert_eq!(server.got(), [Got::PingAck(*b"whatever")]);
}

/// The same frames that end an upload which nobody reads.
#[test]
fn uploads_in_frames_of_one_byte() {
    let mut server = Server::new(usual);
    server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 20)]));
    for number in 0..16 {
        server.request(2 * number + 1, "POST", "/", &[]);
    }
    for _ in 0..8 {
        for number in 0..16 {
            server.queue(&data(2 * number + 1, b"x", false).repeat(8_192));
        }
        server.run();
    }
    for number in 0..16 {
        server.data(2 * number + 1, b"", true);
    }
    server.open_window(0, 16 * 65_536);
    let got = server.got();
    let ends = got
        .iter()
        .filter(|got| matches!(got, Got::Data(_, _, true)));
    assert_eq!(ends.count(), 16);
    goes_on(&server);
}

/// What the application took no longer counts against the visitor when the next bytes are
/// read, although each turn is full.
#[test]
fn full_turns_of_small_frames_give_their_credit_back() {
    let mut server = Server::new(usual);
    for stream in [1, 3, 5] {
        server.request(stream, "POST", "/", &[]);
    }
    server.got();
    server.set_record(16_000);
    for (stream, frames) in [(1, 25_600), (3, 25_600), (5, 20_000)] {
        server.queue(&data(stream, b"x", false).repeat(frames));
    }
    server.run();
    assert_eq!(server.unread(), 0);
    goes_on(&server);
}

/// Requests that were answered in a full turn make room before the next bytes are read.
#[test]
fn a_full_turn_makes_room_for_new_requests() {
    let mut server = Server::new(usual);
    for number in 0..4 {
        server.request(2 * number + 1, "POST", "/", &[]);
    }
    server.got();
    server.set_record(16 * 1024);
    for number in 4..100 {
        let head = server.head(2 * number + 1, "GET", "/size/0", &[], true);
        server.queue(&head);
    }
    for number in 0..4 {
        server.queue(&data(2 * number + 1, &[7; 16_000], false).repeat(4));
    }
    assert!(server.turn());
    server.get(201, "/size/0");
    let got = server.got();
    let is_refused = |got: &Got| matches!(got, Got::Reset(..));
    assert!(!got.iter().any(is_refused), "{got:?}");
    let is_answered = |got: &Got| {
        matches!(
            got,
            Got::Data(201, _, true)
                | Got::Head {
                    stream: 201,
                    is_end: true,
                    ..
                }
        )
    };
    assert!(got.iter().any(is_answered), "{got:?}");
    assert_eq!(server.unread(), 0);
}

/// How much more the first stream may send.
fn opened(got: &[Got]) -> u32 {
    let by = |got: &Got| match got {
        Got::Window(1, by) => *by,
        _ => 0,
    };
    got.iter().map(by).sum()
}

/// Messages of 20 bytes on one stream for six hours, some with an empty frame behind
/// them, and bursts that the application takes late.
#[test]
fn many_small_messages() {
    let count = Rc::new(Cell::new(0));
    let taken = Rc::clone(&count);
    let mut server = Server::new(move |request| {
        let count = Rc::clone(&taken);
        async move {
            let mut upload = request.into_body();
            while let Some(next) = part(&mut upload).await {
                count.set(count.get() + next.unwrap().len());
            }
            whole("")
        }
    });
    server.request(1, "POST", "/", &[]);
    let (mut sent, mut random) = (0, Random(20));
    let mut window = 65_535;
    for number in 0..21_600 {
        server.wait(SECOND);
        let messages = if number % 600 == 0 {
            3_000
        } else {
            30 + random.below(50)
        };
        let mut bytes = Vec::new();
        for _ in 0..messages {
            if window < 20 {
                server.send(&std::mem::take(&mut bytes));
                window += opened(&server.got());
            }
            window -= 20;
            bytes.extend(data(1, &[7; 20], false));
            if random.below(2) == 0 {
                bytes.extend(data(1, b"", false));
            }
        }
        server.send(&bytes);
        window += opened(&server.got());
        sent += 20 * messages;
    }
    goes_on(&server);
    assert_eq!(count.get(), sent);
}

/// An upload in many rounds of the same frames, each cut at these places. An empty frame
/// can follow. Little is left of the credit for frames, so none of them may cost much.
fn padded_upload(text: usize, cuts: &[usize], has_empty: bool) {
    let mut server = Server::new(usual);
    server.request(1, "POST", "/", &[]);
    server.send(&raw(kind::PING, 0, 0, &[0; 8]).repeat(990));
    server.got();
    let mut payload = vec![7; 1 + text];
    payload[0] = 2;
    payload.extend([0; 2]);
    let frame = raw(kind::DATA, flag::PADDED, 1, &payload);
    for _ in 0..1_000 {
        let mut start = 0;
        for &cut in cuts.iter().chain([&frame.len()]) {
            server.send(&frame[start..cut]);
            start = cut;
        }
        if has_empty {
            server.data(1, b"", false);
        }
        goes_on(&server);
    }
    server.open_window(1, 1 << 20);
    server.open_window(0, 1 << 20);
    server.data(1, b"", true);
    assert_eq!(server.body(1), (1_000 * text, true));
}

#[test]
fn an_empty_frame_behind_padding_that_arrives_alone() {
    padded_upload(1_000, &[HEAD_BYTES + 1 + 1_000], true);
    padded_upload(20, &[HEAD_BYTES + 1 + 20], true);
}

#[test]
fn frames_that_are_cut_around_their_text() {
    padded_upload(1_000, &[HEAD_BYTES + 1, HEAD_BYTES + 1 + 1_000], false);
    padded_upload(20, &[HEAD_BYTES + 1, HEAD_BYTES + 1 + 20], false);
}

/// What a connection keeps while nobody asks for anything.
#[test]
fn a_quiet_connection_is_small() {
    let mut server = Server::new(usual);
    assert_eq!(server.connection.memory(), 0);
    for number in 0..300 {
        let id = number.to_string();
        server.request(2 * number + 1, "GET", "/size/20000", &[("x-request", &id)]);
        server.open_window(0, 20_000);
    }
    server.request(601, "POST", "/", &[]);
    server.data(601, &[0; 10_000], true);
    server.got();
    // The two header tables, which are full, and nothing else.
    let quiet = server.connection.memory();
    assert!(quiet <= 2 * (4_096 + 1_024) + 1_024, "{quiet}");
    for number in 0..100 {
        server.get(2 * number + 701, "/never");
    }
    let streams = server.connection.memory() - quiet;
    assert!(streams <= 100 * 512, "{streams}");
    let itself = size_of_val(&server.connection);
    assert!(itself <= 1_024, "{itself}");
}

#[test]
fn little_waits_for_a_visitor_who_is_behind() {
    // One record, and what an open request needs.
    const LITTLE: usize = 18_000;
    for has_layer in [false, true] {
        let mut server = Server::new(usual);
        server.open_window(0, 1 << 30);
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(1 << 30)]));
        server.got();
        if has_layer {
            server.add_layer(&[]);
        }
        let waits = |server: &Server| server.connection.memory() + server.in_layer();
        let quiet = waits(&server);
        // From the start, and also after the visitor kept up for a while.
        for (id, fast) in [(1, 0), (3, 400_000)] {
            server.set_room(fast);
            server.get(id, "/size/1000000");
            let mut largest = 0;
            for turn in 0..40 {
                // The first wait after a fast time can still hold a whole batch.
                if fast == 0 || turn > 1 {
                    largest = largest.max(waits(&server) - quiet);
                }
                server.set_room(40_000);
            }
            assert!(largest > 1_000, "{has_layer} {fast}: nothing waits");
            assert!(largest <= LITTLE, "{has_layer} {fast}: {largest}");
            assert_eq!(server.body(id), (1_000_000, true), "{has_layer} {fast}");
        }
    }
}

#[test]
fn a_visitor_who_takes_nothing_holds_one_batch() {
    const RECORD: usize = 16 * 1024;
    const PART: &[u8] = &[0; RECORD - HEAD_BYTES];
    for parts in [2, 64, 1_024] {
        let tap = Tap::with_length(parts * PART.len() as u64);
        let taken = tap.clone();
        let mut server = Server::new(move |_| std::future::ready(taken.answer()));
        server.get(1, "/");
        server.got();
        // The request and its head are already accounted for. Each part fills one record.
        let before = server.connection.memory();
        server.set_room(0);
        for _ in 0..parts {
            tap.give(PART);
        }
        tap.finish();
        for _ in 0..8 {
            server.set_room(0);
            assert_eq!(server.connection.memory() - before, RECORD);
            assert_eq!(tap.asked(), 1);
            assert!(!server.has_bytes());
        }
        server.set_room(RECORD);
        assert_eq!(server.body(1), (PART.len(), false));
        assert_eq!(tap.asked(), 2);
    }
}

#[test]
fn an_empty_end_does_not_count_as_a_turn() {
    let tap = Tap::default();
    let answer = tap.clone();
    let mut server = Server::new(move |request| {
        std::future::ready(if request.uri().path() == "/empty" {
            answer.answer()
        } else {
            whole("")
        })
    });
    // Six heads. The seventh turn goes by priority, the eighth to the oldest.
    for id in [1, 3, 5, 7, 9] {
        server.get(id, "/");
    }
    server.get(11, "/empty");
    server.got();
    tap.finish();
    server.run();
    assert_eq!(server.got(), [Got::Data(11, vec![], true)]);
    let slow = server.head(13, "GET", "/", &[("priority", "u=7")], true);
    let fast = server.head(15, "GET", "/", &[("priority", "u=0")], true);
    server.send(&[slow, fast].concat());
    assert!(matches!(
        server.got()[..],
        [Got::Head { stream: 15, .. }, Got::Head { stream: 13, .. }]
    ));
}

#[test]
fn waiting_answers_take_nothing_more_from_the_application() {
    // Only an answer without a length has to be asked whether it is over.
    waiting_answers(|| Tap::with_length(9), 0);
    waiting_answers(Tap::default, 1);
}

fn waiting_answers(body: impl Fn() -> Tap, asked: usize) {
    let answers: Vec<_> = (0..100).map(|_| body()).collect();
    let mut next = std::iter::once(whole(vec![0; 65_535]))
        .chain(answers.clone().into_iter().map(|tap| tap.answer()));
    let mut server = Server::new(move |_| std::future::ready(next.next().unwrap()));
    // The first answer uses the whole window of the connection.
    server.get(1, "/");
    assert_eq!(server.body(1), (65_535, true));
    for (id, tap) in (3..).step_by(2).zip(&answers) {
        tap.give("first");
        tap.give("next");
        server.get(id, "/");
        assert!(matches!(
            server.got().as_slice(),
            [Got::Head { status: 200, .. }]
        ));
    }
    assert_eq!(server.connection.open(), answers.len());
    for tap in &answers {
        assert_eq!(tap.asked(), asked);
    }
    // Now only the windows of the streams are shut.
    server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(0)]));
    server.open_window(0, 65_535);
    for tap in &answers {
        assert_eq!(tap.asked(), asked);
    }
    server.open_window(3, 1);
    assert_eq!(server.body(3), (1, false));
    assert_eq!(answers[0].asked(), 1);
}

/// Two parts that are ready together and need more than one record.
#[test]
fn a_second_part_does_not_go_over_the_only_record() {
    let tap = Tap::default();
    let taken = tap.clone();
    let mut server = Server::new(move |_| {
        let tap = taken.clone();
        async move { tap.answer() }
    });
    server.get(1, "/");
    server.got();
    let quiet = server.connection.memory();
    server.set_room(0);
    tap.give(vec![0; 13_000]);
    tap.give(vec![0; 16_375]);
    tap.finish();
    server.run();
    let waits = server.connection.memory() - quiet;
    assert!((16_000..=16_384).contains(&waits), "{waits}");
    server.set_room(usize::MAX);
    assert_eq!(server.body(1), (13_000 + 16_375, true));
}

#[test]
fn a_connection_can_move_between_threads() {
    fn is_send<T: Send>() {}
    type Body = http_body_util::Full<bytes::Bytes>;
    type Function = fn() -> std::future::Ready<http::Response<Body>>;
    is_send::<Connection<tokio::net::TcpStream, Function, std::future::Ready<()>, Body>>();
}

#[test]
fn a_visitor_that_changes_its_mind_about_windows() {
    let mut server = Server::new(usual);
    server.get(1, "/size/1000000");
    let mut size = server.body(1).0;
    let mut random = Random(4);
    let mut first = 65_535;
    while size < 1_000_000 {
        let next = 1_000 + u32::try_from(random.below(100_000)).unwrap();
        server.frame(|output| write::settings(output, &[Setting::InitialWindowSize(next)]));
        first = next.max(first);
        server.open_window(1, 50_000);
        server.open_window(0, 50_000);
        size += server.body(1).0;
        server.wait(SECOND);
    }
    assert_eq!(size, 1_000_000);
    goes_on(&server);
}
