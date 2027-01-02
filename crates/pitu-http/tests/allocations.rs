//! Allocations for one more request on a warm visitor connection. Count only
//! the server polls. The application checks each part in place and replies
//! with static bytes. Growing a buffer counts as another allocation.

mod common;
#[path = "common/warm.rs"]
mod warm;

use allocation_counter::{AllocationInfo, measure};
use pitu_http::{request, visitor};
use tokio::io::{AsyncWriteExt, duplex};

use common::{
    Case, LARGE, answer_http1, check_http1, finish, http1_input, http2_poller, start, take,
};
use warm::WARM;

fn http1(case: &Case) -> AllocationInfo {
    let (mut io, server) = duplex(2 * LARGE);
    let mut connection = visitor::Connection::new(server, request::Limits::default());
    let input = http1_input(case);
    let mut exchange = || {
        finish(io.write_all(input.as_bytes())).unwrap();
        let info = measure(|| {
            answer_http1(&mut connection, |request| {
                Case::check_shared(&request);
                case.serve(request)
            });
        });
        check_http1(&mut io, case.answer);
        info
    };
    for _ in 0..WARM {
        exchange();
    }
    exchange()
}

fn http2(case: &Case) -> AllocationInfo {
    let (mut io, server) = duplex(2 * LARGE);
    let mut poll = http2_poller(server, |request| {
        Case::check_shared(&request);
        case.serve(request)
    });
    let window = (WARM + 1) * u32::try_from(LARGE).unwrap();
    finish(io.write_all(&start(window))).unwrap();
    poll();
    let _ = take(&mut io);
    let mut exchange = |id| {
        let mut info = AllocationInfo::default();
        case.send_http2(id, |part| {
            finish(io.write_all(part)).unwrap();
            info += measure(|| {
                poll();
            });
        });
        case.check_answer(&take(&mut io), id);
        info
    };
    for n in 0..WARM {
        exchange(2 * n + 1);
    }
    exchange(2 * WARM + 1)
}

#[tokio::test(flavor = "current_thread")]
async fn one_warm_request() {
    // Both ends are polled by hand, including a write for every header byte.
    tokio::task::unconstrained(async {
        println!("{:<24} {:>11} {:>10}", "case", "allocations", "bytes");
        for (name, case, one, two) in [
            ("small answer", Case::small_answer(), (5, 3454), (23, 6408)),
            ("large answer", Case::large_answer(), (5, 2430), (23, 6408)),
            (
                "large upload",
                Case::large_upload(),
                (10, 167_639),
                (40, 107_073),
            ),
        ] {
            check(&format!("HTTP/1.1 {name}"), http1(&case), one);
            check(&format!("HTTP/2 {name}"), http2(&case), two);
        }
    })
    .await;
}

fn check(case: &str, info: AllocationInfo, (allocations, bytes): (u64, u64)) {
    let (count, total) = (info.count_total, info.bytes_total);
    println!("{case:<24} {count:>11} {total:>10}");
    assert!(
        count <= allocations && total <= bytes,
        "{case}: {count} allocations (limit {allocations}), {total} bytes (limit {bytes})"
    );
}

// The visitor cases above end at the handler. Measure the other side separately,
// from a prepared request to an empty answer on a kept application connection.
#[tokio::test(flavor = "current_thread")]
async fn warm_application_get() {
    use bytes::Bytes;
    use http::Request;
    use http_body_util::Empty;
    use pitu_http::{Connection, Settings};
    use std::task::{Context, Waker};

    let (server, mut app) = duplex(4096);
    let mut connection = Connection::new(server);
    for n in 0..=WARM {
        let request = Request::get("/orders")
            .header("host", "example.com")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let mut pending = None;
        let mut info = measure(|| {
            let mut exchange = Box::new(connection.send(request, Settings::default()).unwrap());
            if n != 0 {
                exchange.keep_head();
            }
            assert!(
                exchange
                    .poll_head(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            pending = Some(exchange);
        });
        let mut exchange = pending.unwrap();
        let head = take(&mut app);
        assert_eq!(head, b"GET /orders HTTP/1.1\r\nhost: example.com\r\n\r\n");
        finish(app.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")).unwrap();
        info += measure(|| {
            assert_eq!(finish(exchange.head()).unwrap().status(), 200);
        });
        connection = exchange.into_connection().unwrap();
        if n == WARM {
            check("application GET", info, (6, 733));
        }
    }
}
