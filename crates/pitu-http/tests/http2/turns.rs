//! How much one of several answers sends before the next one, to a visitor who keeps up.

use pitu_http::http2::frame::{HEAD_BYTES, Setting, write};

use crate::server::{Answer, Got, Server, Tap, whole};

const RECORD: usize = 16 * 1024;
const BATCH: usize = 4 * RECORD;

fn ready(answers: impl IntoIterator<Item = Answer, IntoIter: 'static>) -> Server {
    let mut answers = answers.into_iter();
    let mut server = Server::new(move |request| {
        std::future::ready(if request.uri().path() == "/warm" {
            whole(vec![0; 4 * BATCH])
        } else {
            answers.next().unwrap()
        })
    });
    server.open_window(0, 1 << 22);
    server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(1 << 22)]));
    server.get(1, "/warm");
    assert_eq!(server.body(1), (4 * BATCH, true));
    server
}

fn request(server: &mut Server, streams: &[u32]) {
    for &stream in streams {
        let head = server.head(stream, "GET", "/", &[], true);
        server.queue(&head);
    }
    server.run();
}

fn order(server: &mut Server) -> Vec<u32> {
    server
        .got()
        .into_iter()
        .map(|frame| match frame {
            Got::Head { stream, .. } | Got::Data(stream, ..) => stream,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn two_ready_answers_send_two_records_in_turn() {
    let mut server = ready([whole(vec![0; 100_000]), whole(vec![0; 100_000])]);
    request(&mut server, &[3, 5]);
    // Each head leaves with the first two frames. The bodies have seven frames each.
    assert_eq!(
        order(&mut server),
        [3, 3, 3, 5, 5, 5, 3, 3, 5, 5, 3, 3, 5, 5, 3, 5]
    );
}

#[test]
fn eight_ready_answers_go_back_to_single_frames_after_a_wait() {
    let streams = [3, 5, 7, 9, 11, 13, 15, 17];
    let mut server = ready((0..16).map(|_| whole(vec![0; 100_000])));
    request(&mut server, &streams);
    let fast = order(&mut server);
    // A blocked write takes away the larger batch.
    server.set_room(0);
    server.frame(|out| write::ping(out, [0; 8]));
    server.set_room(usize::MAX);
    assert_eq!(server.got(), [Got::PingAck([0; 8])]);
    let next = streams.map(|id| id + 16);
    request(&mut server, &next);
    let slow = order(&mut server);
    assert_eq!(slow[..24], next.repeat(3));
    assert_eq!(
        fast[..24],
        streams
            .into_iter()
            .flat_map(|id| [id; 3])
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_small_answer_waits_only_one_turn_of_each_large_one() {
    let mut server = ready((0..7).map(|_| whole(vec![0; 100_000])).chain([whole("x")]));
    request(&mut server, &[3, 5, 7, 9, 11, 13, 15, 17]);
    let frames = server.got();
    assert!(matches!(&frames[22], Got::Data(17, text, true) if text == b"x"));
    for (id, turn) in (3..).step_by(2).zip(frames[..21].chunks_exact(3)) {
        assert!(matches!(turn[0], Got::Head { stream, .. } if stream == id));
        assert!(
            turn[1..]
                .iter()
                .all(|frame| matches!(frame, Got::Data(stream, _, false) if *stream == id))
        );
    }
}

#[test]
fn a_pause_gives_the_rest_of_the_batch_to_another_stream() {
    let tap = Tap::default();
    tap.give("first");
    tap.give("second");
    let mut server = ready([tap.answer(), whole("other")]);
    request(&mut server, &[3, 5]);
    assert_eq!(order(&mut server), [3, 3, 3, 5, 5]);
    tap.give("last");
    tap.finish();
    server.run();
    assert_eq!(order(&mut server), [3, 3]);
}

#[test]
fn an_end_in_the_middle_of_a_turn_leaves_room_for_the_next_answer() {
    let mut server = ready([whole(vec![0; 20_000]), whole("last")]);
    server.writes();
    request(&mut server, &[3, 5]);
    let frames = server.got();
    assert!(matches!(frames[2], Got::Data(3, _, true)));
    assert!(matches!(frames[3], Got::Head { stream: 5, .. }));
    assert_eq!(frames[4], Got::Data(5, b"last".to_vec(), true));
    assert_eq!(server.writes(), 1);
}

#[test]
fn a_shut_stream_window_ends_the_turn() {
    let mut server = ready([whole(vec![0; 40_000]), whole("last")]);
    server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(20_000)]));
    server.got();
    request(&mut server, &[3, 5]);
    assert_eq!(order(&mut server), [3, 3, 3, 5, 5]);
    server.open_window(3, 20_000);
    assert_eq!(server.body(3), (20_000, true));
}

#[test]
fn incremental_answers_take_turns_after_the_whole_answer() {
    let mut server = ready([
        whole(vec![0; 70_000]),
        whole(vec![0; 70_000]),
        whole(vec![0; 70_000]),
    ]);
    let mut bytes = Vec::new();
    for (id, priority) in [(3, "u=1, i"), (5, "u=1, i"), (7, "u=1")] {
        bytes.extend(server.head(id, "GET", "/", &[("priority", priority)], true));
    }
    server.send(&bytes);
    let got = order(&mut server);
    // The last part of 7 waits behind 3, because that was the eighth turn.
    assert_eq!(got[..12], [7, 7, 7, 7, 7, 3, 3, 3, 7, 5, 5, 5]);
}

#[test]
fn several_frames_count_as_one_turn() {
    let large = || whole(vec![0; 300_000]);
    let mut server = ready([large(), large(), whole("x")]);
    let mut bytes = Vec::new();
    for (id, priority) in [(3, "u=1, i"), (5, "u=1, i"), (7, "u=7")] {
        bytes.extend(server.head(id, "GET", "/", &[("priority", priority)], true));
    }
    server.send(&bytes);
    let got = order(&mut server);
    // Every eighth turn goes to the answer that waited longest: first its head, then its body.
    let mut last = got.iter().enumerate().filter(|(_, id)| **id == 7);
    let (head, _) = last.next().unwrap();
    let (body, _) = last.next().unwrap();
    let mut between = got[head + 1..body].to_vec();
    assert!(between.len() > 10);
    between.dedup();
    assert_eq!(between, [5, 3, 5, 3, 5, 3, 5]);
}

#[test]
fn a_turn_that_begins_inside_of_a_record_is_not_longer() {
    for head in [0, 1, 300, 12_000, 12_400, 16_000] {
        let taps = [Tap::default(), Tap::default()];
        let mut server = ready([taps[0].answer(), taps[1].answer()]);
        request(&mut server, &[3, 5]);
        server.got();
        // Something else is at the front of the batch.
        for _ in 0..head / 17 {
            server.queue(&ping());
        }
        for tap in &taps {
            tap.give(vec![0; 100_000]);
        }
        server.run();
        let data = server.got().into_iter().filter_map(|frame| match frame {
            Got::Data(stream, bytes, _) => Some((stream, bytes.len())),
            _ => None,
        });
        let first: usize = data
            .take_while(|(id, _)| *id == 3)
            .map(|(_, length)| length)
            .sum();
        assert!(first <= 2 * RECORD, "{head}: {first}");
        assert!(first >= RECORD - 4_096, "{head}: {first}");
    }
}

fn ping() -> Vec<u8> {
    let mut out = Vec::new();
    write::ping(&mut out, [0; 8]);
    out
}

#[test]
fn heads_do_not_use_up_the_fair_turn_of_a_body_without_a_window() {
    const PART: u32 = 4_096;
    const WARM: u32 = 1 << 18;
    // Any place of the fair turn in the rounds.
    for before in 0..8 {
        let mut server = Server::new(|request| {
            let size: usize = request.uri().path()[1..].parse().unwrap();
            std::future::ready(whole(vec![0; size]))
        });
        let mut ids = (1..).step_by(2);
        server.open_window(0, WARM - 65_535);
        server.frame(|out| write::settings(out, &[Setting::InitialWindowSize(WARM)]));
        // This uses the whole window of the connection.
        server.get(ids.next().unwrap(), &format!("/{WARM}"));
        for _ in 0..before {
            server.request(ids.next().unwrap(), "GET", "/0", &[("priority", "u=0, i")]);
        }
        let low = ids.next().unwrap();
        server.request(low, "GET", "/4096", &[("priority", "u=7")]);
        server.request(
            ids.next().unwrap(),
            "GET",
            "/4096",
            &[("priority", "u=0, i")],
        );
        assert_eq!(server.body(low).0, 0);
        for _ in 0..20 {
            let mut bytes = Vec::new();
            write::window_update(&mut bytes, 0, 7 * PART);
            for id in ids.by_ref().take(7) {
                bytes.extend(server.head(id, "GET", "/4096", &[("priority", "u=0, i")], true));
            }
            server.send(&bytes);
        }
        assert_eq!(server.body(low), (4_096, true), "{before}");
    }
}

#[test]
fn urgent_heads_stay_first_while_a_body_waits_for_the_window() {
    let mut server = Server::new(|request| {
        let size: usize = request.uri().path()[1..].parse().unwrap();
        std::future::ready(whole(vec![0; size]))
    });
    server.request(1, "GET", "/70000", &[("priority", "u=7")]);
    server.got();
    // Its own window is open, and that of the connection is shut.
    server.open_window(1, 70_000);
    // Each round has more than two fair turns, and none of them can go to the body.
    for round in 0..2 {
        let mut bytes = Vec::new();
        let first = 3 + round * 40;
        for id in (first..first + 40).step_by(2) {
            let value = if id < first + 20 { "u=6" } else { "u=0" };
            bytes.extend(server.head(id, "GET", "/0", &[("priority", value)], true));
        }
        server.send(&bytes);
        let order = order(&mut server);
        let late = order[..10].iter().filter(|id| **id < first + 20).count();
        assert!(late <= 2, "{order:?}");
    }
    server.open_window(0, 70_000);
    assert_eq!(server.body(1), (70_000 - 65_535, true));
}

#[test]
fn a_body_is_asked_only_for_what_its_turn_can_send() {
    thread_local! {
        static ROOMS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let taps: [Tap; 3] = std::array::from_fn(|_| Tap::default());
    let server = ready(taps.iter().map(Tap::answer).collect::<Vec<_>>());
    let mut server =
        server.change(|old| old.telling(|_, room| ROOMS.with_borrow_mut(|all| all.push(room))));
    request(&mut server, &[3, 5, 7]);
    server.got();
    ROOMS.take();
    taps[0].give(vec![0; 12_991]);
    taps[1].give(vec![0; 16_375]);
    taps[2].give(vec![0; 16_375]);
    server.run();
    let rooms = ROOMS.take();
    // The turn of the second begins at 13,000 and ends with the second record, after two frames.
    let most = 2 * RECORD - 13_000 - 2 * HEAD_BYTES;
    assert_eq!(rooms[1], most, "{rooms:?}");
}

#[test]
fn an_answer_without_a_body_waits_at_most_eight_turns() {
    for is_open in [true, false] {
        let mut server = Server::new(|request| {
            let size: usize = request.uri().path()[1..].parse().unwrap();
            std::future::ready(whole(vec![0; size]))
        });
        if !is_open {
            server.get(1, "/65535");
        }
        let mut bytes = server.head(3, "GET", "/0", &[("priority", "u=7")], true);
        for id in (5..45).step_by(2) {
            bytes.extend(server.head(id, "GET", "/0", &[("priority", "u=0")], true));
        }
        server.send(&bytes);
        let order = order(&mut server);
        let place = order.iter().filter(|id| **id != 1).position(|id| *id == 3);
        assert!(place < Some(8), "{is_open} {order:?}");
    }
}

#[test]
fn a_body_that_breaks_in_the_middle_of_its_turn_ends_only_its_stream() {
    let tap = Tap::default();
    tap.give("first");
    tap.fail();
    let mut server = ready([whole(vec![0; 100_000]), tap.answer()]);
    request(&mut server, &[3, 5]);
    assert_eq!(server.body(3), (100_000, true));
}

#[test]
fn a_turn_ends_with_its_second_record_however_small_the_last_part_is() {
    let taps = [Tap::default(), Tap::default()];
    let mut server = ready([taps[0].answer(), taps[1].answer()]);
    request(&mut server, &[3, 5]);
    server.got();
    // After the second part, 2,750 bytes are free.
    for part in [20_000, 10_000, 20_000] {
        taps[0].give(vec![0; part]);
    }
    taps[1].give("other");
    server.run();
    let frames = server.got();
    let first = frames.iter().map_while(|frame| match frame {
        Got::Data(3, bytes, _) => Some(HEAD_BYTES + bytes.len()),
        _ => None,
    });
    assert_eq!(first.sum::<usize>(), 2 * RECORD);
}

#[test]
fn a_small_answer_does_not_get_the_last_bytes_of_every_batch() {
    let taps: [Tap; 3] = std::array::from_fn(|_| Tap::default());
    let mut server = ready(taps.iter().map(Tap::answer).collect::<Vec<_>>());
    request(&mut server, &[3, 5, 7]);
    server.got();
    // The first two leave ten bytes of each batch: room for the head of a frame and one byte.
    taps[0].give(vec![0; 2 * 1_048_576]);
    for _ in 0..32 {
        taps[1].give(vec![0; 2 * RECORD - 2 * HEAD_BYTES - 10]);
        taps[1].give("");
    }
    taps[2].give(vec![7; 32]);
    server.run();
    let parts = server.got().into_iter().filter_map(|frame| match frame {
        Got::Data(7, bytes, _) => Some(bytes.len()),
        _ => None,
    });
    assert_eq!(parts.collect::<Vec<_>>(), [32]);
}
