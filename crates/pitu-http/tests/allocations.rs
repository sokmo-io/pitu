//! Allocations for one more request on a warm visitor connection. Count only
//! the server polls. The application checks each part in place and replies
//! with static bytes. Growing a buffer counts as another allocation.

mod common;

use allocation_counter::{AllocationInfo, measure};
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use pitu_http::visitor::Upload;
use pitu_http::{request, visitor};
use tokio::io::{AsyncWriteExt, duplex};

use common::{
    BODY, Case, LARGE, SMALL, answer_http1, check_http1, finish, http1_input, http2_poller,
    response, start, take,
};

// After 256 KiB of answers HTTP/2 switches to larger batches. Warm those too.
const WARM: u32 = 4;

impl Case {
    async fn serve(&self, request: Request<Upload>) -> Response<Full<Bytes>> {
        self.check_head(&request);
        let mut body = request.into_body();
        let mut left = &BODY[..self.upload];
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            left = left.strip_prefix(&data[..]).unwrap();
        }
        assert_eq!(left, b"");
        response(self.answer)
    }
}

fn http1(case: &Case) -> AllocationInfo {
    let (mut io, server) = duplex(2 * LARGE);
    let mut connection = visitor::Connection::new(server, request::Limits::default());
    let input = http1_input(case);
    let mut exchange = || {
        finish(io.write_all(input.as_bytes())).unwrap();
        let info = measure(|| answer_http1(&mut connection, |request| case.serve(request)));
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
    let mut poll = http2_poller(server, |request| case.serve(request));
    let window = (WARM + 1) * u32::try_from(LARGE).unwrap();
    finish(io.write_all(&start(window))).unwrap();
    poll();
    let _ = take(&mut io);
    let mut exchange = |id| {
        let mut info = AllocationInfo::default();
        let mut send = |part: &[u8]| {
            finish(io.write_all(part)).unwrap();
            info += measure(|| {
                poll();
            });
        };
        // The same split header frame as in memory.rs.
        for byte in case.headers(id).chunks(1) {
            send(byte);
        }
        for data in case.data(id) {
            send(&data);
        }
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
        for (name, upload, answer, one, two) in [
            ("small answer", 0, SMALL, (5, 3454), (23, 6408)),
            ("large answer", 0, LARGE, (5, 2430), (23, 6408)),
            ("large upload", LARGE, SMALL, (10, 167_639), (40, 107_073)),
        ] {
            let case = Case::new(upload, answer);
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
