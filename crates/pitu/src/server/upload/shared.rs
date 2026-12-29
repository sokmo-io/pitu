//! HTTP/2 bodies read by applications on one connection.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame};
use tokio::time::Instant;

use super::tests::{Trickle, forward, upload};
use super::{Cut, Upload, Watch};
use crate::config::Server;
use crate::limits::{Hold, Pace};
use crate::watch::Uploads;

const SECOND: Duration = Duration::from_secs(1);

fn request<B>(connection: &Arc<Uploads>, body: B) -> Upload<B> {
    let mut request = upload(body, u64::MAX);
    let watch = Watch::of_request(&Server::default(), Arc::clone(connection));
    request.open = Some(watch.upload_began());
    request.watch = Arc::new(watch);
    request
}

fn silent(connection: &Arc<Uploads>) -> Upload<Trickle> {
    request(connection, Trickle::new(1, SECOND * 120, 1))
}

#[tokio::test(start_paused = true)]
async fn ninety_uploads_can_arrive_in_order() {
    let connection = Arc::new(Uploads::default());
    let start = Instant::now();
    let mut results = Vec::new();
    for turn in 1..=90 {
        let body = Trickle::new(15_000, Duration::from_millis(300) * turn, 1);
        results.push(tokio::spawn(forward(request(&connection, body))));
    }
    for (index, result) in results.into_iter().enumerate() {
        assert_eq!(
            result.await.unwrap(),
            (15_000, None),
            "upload {}",
            index + 1
        );
    }
    assert_eq!(start.elapsed().as_secs(), 27);
}

#[tokio::test(start_paused = true)]
async fn only_the_full_rate_buys_time_for_the_other_uploads() {
    for (bytes, end) in [(0, 20), (1, 20), (500, 20), (44_999, 20), (45_000, 45)] {
        let connection = Arc::new(Uploads::default());
        let start = Instant::now();
        let mut waiting = Vec::new();
        for _ in 0..89 {
            let body = silent(&connection);
            waiting.push(tokio::spawn(async move {
                let result = forward(body).await;
                (result, start.elapsed().as_secs())
            }));
        }
        let first = if bytes == 0 {
            silent(&connection)
        } else {
            request(&connection, Trickle::new(bytes, SECOND, 25))
        };
        let sender = tokio::spawn(forward(first));
        for result in waiting {
            assert_eq!(
                result.await.unwrap(),
                ((0, Some(Cut::TooSlow)), end),
                "{bytes}"
            );
        }
        if bytes == 0 {
            assert_eq!(sender.await.unwrap(), (0, Some(Cut::TooSlow)));
            assert_eq!(start.elapsed().as_secs(), 20);
        } else {
            sender.abort();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn new_uploads_cannot_give_an_old_one_more_time() {
    let connection = Arc::new(Uploads::default());
    let start = Instant::now();
    let changes = async {
        for _ in 0..25 {
            let mut short = request(&connection, Trickle::new(1, SECOND, 1));
            assert!(short.frame().await.unwrap().is_ok());
        }
    };
    let waiting = async {
        let result = forward(silent(&connection)).await;
        assert_eq!(result, (0, Some(Cut::TooSlow)));
        assert_eq!(start.elapsed().as_secs(), 20);
    };
    tokio::join!(waiting, changes);
}

#[tokio::test(start_paused = true)]
async fn a_fast_start_never_buys_more_than_twenty_seconds() {
    let connection = Arc::new(Uploads::default());
    let start = Instant::now();
    let burst = request(&connection, Trickle::new(1 << 20, SECOND * 5, 1));
    let (waiting, sent) = tokio::join!(forward(silent(&connection)), forward(burst));
    assert_eq!(sent, (1 << 20, None));
    assert_eq!(waiting, (0, Some(Cut::TooSlow)));
    assert_eq!(start.elapsed().as_secs(), 25);
}

#[tokio::test(start_paused = true)]
async fn small_parts_between_large_ones_do_not_cost_a_turn_twice() {
    let connection = Arc::new(Uploads::default());
    let small = Trickle {
        next: Box::pin(tokio::time::sleep(SECOND / 2)),
        ..Trickle::new(1, SECOND, 60)
    };
    let large = Trickle::new(1_000, SECOND, 60);
    let (small, large) = tokio::join!(
        forward(request(&connection, small)),
        forward(request(&connection, large)),
    );
    assert_eq!(small, (60, None));
    assert_eq!(large, (60_000, None));
}

#[tokio::test(start_paused = true)]
async fn a_departure_changes_only_the_cost_of_future_waits() {
    // Three reads for ten seconds, then two for nine.
    for (bytes, end) in [(23_999, 20), (24_000, 39)] {
        let connection = Arc::new(Uploads::default());
        let start = Instant::now();
        let leaving = async {
            let result = tokio::time::timeout(SECOND * 10, forward(silent(&connection))).await;
            assert!(result.is_err());
        };
        let sender = request(&connection, Trickle::new(bytes, SECOND * 19, 1));
        let ((), waiting, sent) =
            tokio::join!(leaving, forward(silent(&connection)), forward(sender));
        assert_eq!(sent, (bytes, None));
        assert_eq!(waiting, (0, Some(Cut::TooSlow)));
        assert_eq!(start.elapsed().as_secs(), end, "{bytes}");
    }
}

#[tokio::test(start_paused = true)]
async fn only_reads_that_the_application_wants_count() {
    let connection = Arc::new(Uploads::default());
    let blocked = silent(&connection);
    blocked.transfer.starved(&blocked.watch, &blocked.pace);
    blocked.transfer.held();
    blocked.transfer.progress().collects = true;
    blocked.transfer.starved(&blocked.watch, &blocked.pace);
    let start = Instant::now();
    let sender = request(&connection, Trickle::new(1_000, SECOND, 30));
    let application = async {
        tokio::time::sleep(SECOND * 10).await;
        blocked.transfer.took();
        tokio::time::sleep(SECOND * 30).await;
        drop(blocked);
    };
    let waiting = async {
        assert_eq!(forward(silent(&connection)).await, (0, Some(Cut::TooSlow)));
        start.elapsed().as_secs()
    };
    let ((), end, _) = tokio::join!(application, waiting, forward(sender));
    assert_eq!(end, 30);
}

#[tokio::test(start_paused = true)]
async fn a_full_window_costs_no_time_on_either_clock() {
    let connection = Arc::new(Uploads::default());
    let start = Instant::now();
    let window = async {
        tokio::time::sleep(SECOND * 5).await;
        connection.set_held(true);
        tokio::time::sleep(SECOND * 30).await;
        connection.set_held(false);
    };
    let sender = request(&connection, Trickle::new(10_000, SECOND * 40, 1));
    let ((), waiting, sent) = tokio::join!(window, forward(silent(&connection)), forward(sender));
    assert_eq!(sent, (10_000, None));
    assert_eq!(waiting, (0, Some(Cut::TooSlow)));
    assert_eq!(start.elapsed().as_secs(), 60);
}

#[tokio::test(start_paused = true)]
async fn collecting_does_not_extend_the_deadline_when_a_group_starts() {
    let connection = Arc::new(Uploads::default());
    let blocked = silent(&connection);
    blocked.transfer.progress().collects = true;
    let start = Instant::now();
    let changes = async {
        for _ in 0..3 {
            tokio::time::sleep(SECOND * 8).await;
            let short = request(&connection, Trickle::new(1, SECOND * 3, 1));
            assert_eq!(forward(short).await, (1, None));
        }
    };
    let waiting = async {
        assert_eq!(forward(blocked).await, (0, Some(Cut::TooSlow)));
        assert_eq!(start.elapsed().as_secs(), 20);
    };
    tokio::join!(waiting, changes);
}

#[tokio::test(start_paused = true)]
async fn collecting_does_not_recover_time_paid_by_another_upload() {
    let connection = Arc::new(Uploads::default());
    let mut blocked = request(&connection, Trickle::new(500, SECOND * 10, 2));
    blocked.transfer.progress().collects = true;
    let sender = request(&connection, Trickle::new(5_000, SECOND * 5, 1));
    let waiting = silent(&connection);
    waiting.transfer.starved(&waiting.watch, &waiting.pace);
    let (frame, _) = tokio::join!(blocked.frame(), forward(sender));
    assert!(frame.unwrap().is_ok());
    assert_eq!(blocked.pace.credit(), SECOND * 11);
}

#[tokio::test(start_paused = true)]
async fn a_later_payment_cannot_refund_time_spent_collecting() {
    let connection = Arc::new(Uploads::default());
    let mut body = request(&connection, Trickle::new(500, SECOND * 5, 3));
    let sender = request(&connection, Trickle::new(20_000, SECOND * 11, 1));
    let collecting = async {
        assert!(body.frame().await.unwrap().is_ok());
        body.transfer.progress().collects = true;
        assert!(body.frame().await.unwrap().is_ok());
        body.transfer.took();
        body.transfer.starved(&body.watch, &body.pace);
    };
    let ((), _) = tokio::join!(collecting, forward(sender));
    let end = body.transfer.starved(&body.watch, &body.pace);
    assert_eq!(end - Instant::now(), SECOND * 12);
}

#[tokio::test(start_paused = true)]
async fn a_gap_between_reads_does_not_forgive_nineteen_seconds_of_debt() {
    let connection = Arc::new(Uploads::default());
    for (bytes, extra) in [(45_000, 0), (899_909, 0), (899_910, 1)] {
        let mut uploads = Vec::new();
        for _ in 0..90 {
            let body = request(&connection, Trickle::new(1, SECOND * 19, 2));
            body.transfer.starved(&body.watch, &body.pace);
            uploads.push(body);
        }
        tokio::time::advance(SECOND * 19).await;
        // All ninety applications take one byte before any asks again.
        for body in &mut uploads {
            assert!(body.frame().await.unwrap().is_ok());
        }
        assert_eq!(connection.waiting(), 0);
        for body in &uploads {
            body.transfer.starved(&body.watch, &body.pace);
        }
        assert_eq!(connection.waiting(), 90);
        let now = Instant::now();
        tokio::time::advance(SECOND).await;
        // 90 reads for 20 seconds cost 900,000 bytes. They already sent 90.
        let mut left = bytes;
        for sender in &mut uploads[..89] {
            if left == 0 {
                break;
            }
            sender.body.size = left.min(16_384);
            left -= sender.body.size;
            sender.body.next.as_mut().reset(Instant::now());
            assert!(sender.frame().await.unwrap().is_ok());
        }
        assert_eq!(left, 0);
        let waiting = &uploads[89];
        let end = waiting.transfer.starved(&waiting.watch, &waiting.pace);
        let own = now + SECOND + Duration::from_millis(2);
        assert!(end >= own);
        assert_eq!(end, own + SECOND * extra, "{bytes} bytes");
    }
}

fn pending<B: Body<Data = Bytes> + Unpin>(connection: &Uploads, body: &mut Upload<B>) {
    let mut cx = Context::from_waker(Waker::noop());
    assert!(Pin::new(body).poll_frame(&mut cx).is_pending());
    assert_eq!(connection.waiting(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_413_releases_the_read() {
    let connection = Arc::new(Uploads::default());
    let mut body = request(&connection, Trickle::new(2, SECOND, 1));
    body.left = 1;
    pending(&connection, &mut body);
    assert!(body.frame().await.unwrap().is_err());
    assert_eq!(body.transfer.cut(), Some(Cut::TooLarge));
    assert_eq!(connection.waiting(), 0);
}

struct Reset(Pin<Box<tokio::time::Sleep>>);

impl Body for Reset {
    type Data = Bytes;
    type Error = h2::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, h2::Error>>> {
        ready!(self.0.as_mut().poll(cx));
        Poll::Ready(Some(Err(h2::Reason::CANCEL.into())))
    }
}

#[tokio::test(start_paused = true)]
async fn a_reset_stream_releases_the_read() {
    let connection = Arc::new(Uploads::default());
    let mut body = request(&connection, Reset(Box::pin(tokio::time::sleep(SECOND))));
    pending(&connection, &mut body);
    assert!(body.frame().await.unwrap().is_err());
    assert_eq!(body.transfer.cut(), Some(Cut::Unreadable));
    assert_eq!(connection.waiting(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_application_that_goes_away_releases_the_read() {
    let connection = Arc::new(Uploads::default());
    let mut body = silent(&connection);
    let transfer = Arc::clone(&body.transfer);
    pending(&connection, &mut body);
    drop(body);
    assert_eq!(connection.waiting(), 0);
    assert_eq!(transfer.cut(), None);
}

#[tokio::test(start_paused = true)]
async fn random_reads_end_at_the_old_time_alone_and_never_earlier_together() {
    let mut seed = 165_u64;
    let mut roll = |limit: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed >> 33).unwrap() % limit
    };
    for count in [1, 2, 90] {
        let connection = Arc::new(Uploads::default());
        let mut window = Hold::default();
        let mut uploads: Vec<_> = (0..count)
            .map(|_| (silent(&connection), Pace::default(), None))
            .collect();
        let mut extended = false;
        for step in 0..10_000 {
            let millis = u64::try_from(roll(2_000) / count).unwrap();
            tokio::time::advance(Duration::from_millis(millis)).await;
            let now = Instant::now();
            if roll(10) == 0 {
                let held = roll(3) == 0;
                connection.set_held(held);
                window.set(now, held);
            }
            let (body, old, pending) = &mut uploads[roll(count)];
            let (read, since, collects) = pending.get_or_insert_with(|| {
                let collects = roll(5) == 0;
                (body.watch.read(collects), window.read(now), collects)
            });
            let end = read.pace_ends(&body.pace);
            let previous = window.reaches(now, *since + old.credit());
            if count == 1 {
                assert_eq!(end, previous, "step {step}");
            } else {
                assert!(end >= previous, "{count} uploads, step {step}");
                extended |= end > previous;
            }
            if *collects {
                assert_eq!(end, window.reaches(now, *since + body.pace.credit()));
            }
            match roll(10) {
                0 => *pending = None,
                1 if *collects => {
                    read.wanted();
                    *since = window.read(now);
                    *collects = false;
                }
                2..=5 => {
                    let bytes = [0, 1, 499, 500, 1_000, 16_384, usize::MAX][roll(7)];
                    old.arrived(window.read(now) - *since, bytes);
                    let (read, _, _) = pending.take().unwrap();
                    body.watch.arrived(Some(read), &mut body.pace, bytes);
                    assert!(body.pace.credit() >= old.credit());
                    if count == 1 {
                        assert_eq!(body.pace.credit(), old.credit());
                    }
                }
                _ => {}
            }
        }
        for (_, _, pending) in &mut uploads {
            *pending = None;
        }
        assert_eq!(connection.waiting(), 0);
        assert_eq!(extended, count > 1);
    }
}

#[tokio::test(start_paused = true)]
async fn buffered_bytes_can_pay_a_shortfall_while_nobody_waits() {
    for (bytes, end) in [(499, 20), (500, 21)] {
        let connection = Arc::new(Uploads::default());
        let waiting = silent(&connection);
        let mut buffered = request(&connection, Trickle::new(bytes, SECOND, 1));
        waiting.transfer.starved(&waiting.watch, &waiting.pace);
        tokio::time::advance(SECOND).await;
        waiting.transfer.held();
        assert_eq!(connection.waiting(), 0);
        assert!(buffered.frame().await.unwrap().is_ok());

        let start = Instant::now();
        let sender = request(&connection, Trickle::new(1_000, SECOND, 1));
        let (result, sent) = tokio::join!(forward(waiting), forward(sender));
        assert_eq!(sent, (1_000, None));
        assert_eq!(result, (0, Some(Cut::TooSlow)));
        assert_eq!(start.elapsed().as_secs(), end, "{bytes} bytes");
    }
}
