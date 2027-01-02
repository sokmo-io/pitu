use std::future::Ready;
use std::hint::black_box;

use http::Method;
use http_body_util::Full;

use super::*;
use crate::http2::Limits;
use crate::http2::priority::Priority;
use crate::http2::streams::USUAL_WINDOW;

type Body = Full<Bytes>;
type Application = fn(Request<Upload>) -> Ready<Response<Body>>;
type TestConnection = Connection<tokio::io::Empty, Application, Ready<Response<Body>>, Body>;

fn connection(count: u32) -> TestConnection {
    let app: Application = |_| unreachable!();
    let mut connection =
        Connection::new(tokio::io::empty(), Limits::default(), Instant::now(), app);
    for i in 0..count {
        let response = Response::new(Full::from(Bytes::from_static(b"part")));
        let mut body = Head::new(response, &Method::GET, None)
            .unwrap()
            .body
            .unwrap();
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(body.poll(&mut cx, 4, None, None).is_ready());
        let work = Work {
            answer: Answer::Body(body),
            upload: None,
            word: Word::Done,
            is_awake: true,
            head_bytes: 0,
            is_refusal: false,
        };
        connection.streams.open(2 * i + 1, None, false, work);
    }
    connection
}

#[test]
#[ignore = "Measures the choice of a stream in a release build"]
fn time_next_stream() {
    for priorities in [false, true] {
        for (count, ready) in [(1, 1), (8, 8), (32, 32), (100, 100), (100, 1)] {
            let mut connection = connection(count);
            connection.has_priorities = priorities;
            connection.turns = u64::from(count);
            for (i, stream) in connection.streams.iter_mut().enumerate() {
                if i < (count - ready) as usize {
                    stream.sending.take(USUAL_WINDOW);
                }
                if priorities {
                    stream.priority = Priority {
                        urgency: u8::try_from((i * 5 + 3) % 8).unwrap(),
                        is_incremental: i % 3 != 0,
                    };
                }
            }
            let calls = 4_000_000 / count;
            let mut times = [0.0; 11];
            for time in &mut times {
                let start = std::time::Instant::now();
                for _ in 0..calls {
                    let current = black_box(&mut connection);
                    let (index, goes_on) = current.next_stream().unwrap();
                    black_box((index, goes_on));
                    current.turns += 1;
                    current.streams[index].served = current.turns;
                }
                *time = start.elapsed().as_secs_f64() * 1e9 / f64::from(calls);
            }
            times.sort_unstable_by(f64::total_cmp);
            println!("{priorities} {ready}/{count} {:.2}", times[5]);
        }
    }
}

#[cfg(debug_assertions)]
thread_local! {
    pub(super) static CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
#[cfg(debug_assertions)]
fn checks_readiness_once_per_stream() {
    let mut connection = connection(100);
    for stream in connection.streams.iter_mut().take(99) {
        stream.sending.take(USUAL_WINDOW);
    }
    CHECKS.set(0);
    let (index, goes_on) = connection.next_stream().unwrap();
    assert_eq!((index, goes_on), (99, true));
    assert_eq!(CHECKS.get(), 100);
}

// The old choice used stream numbers, then looked up the winner and checked for a second answer.
fn previous(connection: &TestConnection) -> Option<(usize, bool)> {
    let streams = &connection.streams;
    let has_window = streams.sending.room() > 0;
    let ready = || streams.iter().filter(|one| can_send(one, has_window));
    let fair = !connection.has_priorities || (connection.turns + 1) % 8 == 0;
    let first = ready().min_by_key(|one| {
        let Priority {
            urgency,
            is_incremental,
        } = one.priority;
        let turn = if is_incremental { one.served } else { 0 };
        if fair {
            (0, false, one.served, one.id)
        } else {
            (urgency, is_incremental, turn, one.id)
        }
    })?;
    let index = streams.find(first.id)?;
    let is_first = connection.has_priorities && !streams[index].priority.is_incremental;
    Some((index, is_first || ready().nth(1).is_none()))
}

#[test]
fn same_stream_and_room_as_before() {
    let mut seed = 101_u64;
    let mut below = |limit: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        u32::try_from(seed >> 32).unwrap() % limit
    };
    for case in 0..10_000 {
        let mut connection = connection(below(101));
        // The place of a stream in the list is then no longer that of its slot.
        for _ in 0..below(4).min(u32::try_from(connection.streams.len()).unwrap()) {
            let index = below(u32::try_from(connection.streams.len()).unwrap());
            connection.streams.close(index as usize);
        }
        let sent = below(64);
        connection.has_priorities = below(2) == 1;
        if below(4) == 0 {
            connection.streams.sending.take(USUAL_WINDOW);
        }
        let has_window = connection.streams.sending.room() > 0;
        connection.turns = u64::from(sent);
        if !has_window {
            connection.shut_turns = u8::try_from(sent).unwrap();
        }
        for stream in connection.streams.iter_mut() {
            stream.served = u64::from(below(sent + 1));
            if connection.has_priorities {
                stream.priority = Priority {
                    urgency: u8::try_from(below(8)).unwrap(),
                    is_incremental: below(2) == 1,
                };
            }
            if below(2) == 0 {
                stream.sending.take(USUAL_WINDOW + below(2));
            }
            match below(10) {
                0 => stream.work.answer = Answer::Done,
                1 => {
                    stream.work.answer = Answer::Waiting(
                        Box::pin(std::future::ready(Response::new(Full::default()))),
                        Method::POST,
                    );
                    if below(2) == 0 {
                        stream.work.word = Word::Due;
                    }
                }
                2 => {
                    stream.work.answer =
                        Answer::Head(Box::new(Head::refuse(StatusCode::BAD_GATEWAY, None)));
                }
                3 => {
                    if let Answer::Body(body) = &mut stream.work.answer {
                        body.part = Bytes::new();
                    }
                }
                4 => {
                    let response = Response::new(Full::from(Bytes::from_static(b"part")));
                    let head = Head::new(response, &Method::GET, None).unwrap();
                    let mut body = head.body.unwrap();
                    // Then it may be asked with a shut window too.
                    body.has_begun = below(2) == 1;
                    stream.work.answer = Answer::Body(body);
                    stream.work.is_awake = below(2) == 1;
                }
                _ => {}
            }
        }
        let choice = connection.next_stream();
        assert_eq!(choice, previous(&connection), "case {case}");
    }
}
