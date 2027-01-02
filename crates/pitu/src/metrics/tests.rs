use super::*;
use Evidence::{BodyEnded, Head, Left, Limit, SourceFailed, Uncertain};

const HEAD: Evidence = Head(StatusCode::OK);
const FACTS: [Evidence; 6] = [HEAD, BodyEnded, SourceFailed, Limit, Left, Uncertain];

#[test]
fn one_row_fits_three_cache_lines() {
    assert_eq!(size_of::<SiteMetrics>(), 384);
    assert_eq!(align_of::<SiteMetrics>(), 128);
}

#[test]
fn every_code_fits_the_fixed_slots() {
    let separate = [
        101, 200, 201, 204, 206, 301, 302, 304, 308, 400, 403, 404, 429, 500, 502, 503, 504,
    ];
    let row = SiteMetrics::default();
    for code in 100..=999 {
        let status = StatusCode::from_u16(code).unwrap();
        let class = match code {
            100..=199 => 17,
            200..=299 => 18,
            300..=399 => 19,
            400..=499 => 20,
            500..=599 => 21,
            _ => 22,
        };
        let expected = separate.iter().position(|&n| n == code).unwrap_or(class);
        assert_eq!(slot(Some(status)), expected, "{code}");
        let mut answer = row.answer();
        answer.note(Head(status));
        answer.note(BodyEnded);
    }
    assert_eq!(slot(None), 22);
    drop(row.answer());
    assert_eq!(row.statuses.len(), 23);
    let counts = row.statuses.each_ref().map(|cell| cell.load(Relaxed));
    assert_eq!(counts[..17], [1; 17]);
    assert_eq!(counts[17..], [99, 96, 96, 96, 96, 401]);
    assert_eq!(row.answers(End::Complete), 900);
    assert_eq!(row.answers(End::Unknown), 1);
    check_totals(&row, 901);
}

fn check_totals(row: &SiteMetrics, requests: u64) {
    let sum = |cells: &[AtomicU64]| {
        cells
            .iter()
            .map(|n| n.load(Relaxed))
            .fold(0, u64::saturating_add)
    };
    assert_eq!(sum(&row.statuses), requests);
    assert_eq!(sum(&row.ends), requests);
    assert_eq!(row.requests(), requests);
}

#[test]
fn counts_responses_per_site() {
    let shop = SiteMetrics::default();
    let blog = SiteMetrics::default();
    for (site, status, bytes, millis) in [
        (&shop, StatusCode::OK, 120, 2),
        (&shop, StatusCode::OK, 80, 4),
        (&shop, StatusCode::SERVICE_UNAVAILABLE, 0, 2_000),
        (&blog, StatusCode::NOT_FOUND, 10, 0),
    ] {
        let mut answer = site.answer();
        answer.note(Head(status));
        answer.measure(10, bytes, Duration::from_millis(millis));
        answer.note(BodyEnded);
    }
    check_totals(&shop, 3);
    assert_eq!(shop.received_bytes(), 30);
    assert_eq!(shop.response_body_bytes(), 200);
    assert_eq!(shop.duration_us(), 2_006_000);
    assert_eq!(shop.responses(Some(StatusCode::OK)), 2);
    assert_eq!(shop.responses(Some(StatusCode::SERVICE_UNAVAILABLE)), 1);
    check_totals(&blog, 1);
}

#[test]
fn request_times_keep_the_old_steps_and_cover_the_default_timeouts() {
    let old = [
        100, 250, 500, 1_000, 2_000, 5_000, 10_000, 25_000, 50_000, 100_000, 500_000, 1_000_000,
    ];
    let (kept, longer) = BOUNDS_US.split_at(old.len());
    assert_eq!(kept, old);
    assert_eq!(longer, [5_000_000, 10_000_000, 60_000_000, 300_000_000]);
}

#[test]
fn boundaries_are_inclusive_without_rounding() {
    let row = SiteMetrics::default();
    drop(row.answer());
    for bound in BOUNDS_US {
        let limit = Duration::from_micros(bound);
        for duration in [limit, limit + Duration::from_nanos(1)] {
            row.answer().measure(0, 0, duration);
        }
    }
    assert_eq!(row.buckets()[..BOUNDS_US.len()], [2; BOUNDS_US.len()]);
    assert_eq!(row.buckets().last(), Some(&1));
}

#[test]
fn byte_totals_saturate() {
    let row = SiteMetrics::default();
    row.answer().measure(u64::MAX, u64::MAX, Duration::MAX);
    assert_eq!(row.duration_us(), u64::MAX);
    row.answer().measure(1, 1, Duration::from_secs(1));
    assert_eq!(row.received_bytes(), u64::MAX);
    assert_eq!(row.response_body_bytes(), u64::MAX);
    assert_eq!(row.duration_us(), u64::MAX);
}

#[test]
fn counts_and_their_sums_saturate() {
    let row = SiteMetrics::default();
    for cell in [
        &row.statuses[slot(None)],
        &row.ends[End::Unknown as usize],
        &row.buckets[0],
    ] {
        cell.store(u64::MAX - 1, Relaxed);
    }
    drop(row.answer());
    drop(row.answer());
    check_totals(&row, u64::MAX);
    let mut answer = row.answer();
    answer.note(HEAD);
    answer.note(BodyEnded);
    answer.measure(0, 0, Duration::from_secs(2));
    drop(answer);
    check_totals(&row, u64::MAX);
    assert_eq!(row.responses(Some(StatusCode::OK)), 1);
    assert_eq!(row.answers(End::Complete), 1);
}

#[test]
fn adding_workers_saturates_and_keeps_buckets_disjoint() {
    let first = SiteMetrics::default();
    let second = SiteMetrics::default();
    first.answer().measure(u64::MAX, 1, Duration::MAX);
    second
        .answer()
        .measure(1, u64::MAX, Duration::from_micros(100));
    for cell in [
        &first.statuses[slot(None)],
        &first.ends[End::Unknown as usize],
        first.buckets.last().unwrap(),
    ] {
        cell.store(u64::MAX, Relaxed);
    }
    second.answer().measure(0, 0, Duration::from_secs(3));
    second.answer().measure(0, 0, Duration::from_secs(301));
    let total: SiteMetrics = [&first, &second].into_iter().sum();
    check_totals(&total, u64::MAX);
    assert_eq!(total.received_bytes(), u64::MAX);
    assert_eq!(total.response_body_bytes(), u64::MAX);
    assert_eq!(total.duration_us(), u64::MAX);
    assert_eq!(total.buckets()[0], 1);
    assert_eq!(total.buckets()[1..12], [0; 11]);
    assert_eq!(&total.buckets()[12..], &[1, 0, 0, 0, u64::MAX]);
    check_totals(&second, 3);
}

fn check_order(events: &[Evidence], expected: End) {
    for explicit in [false, true] {
        let row = SiteMetrics::default();
        let mut answer = row.answer();
        for &event in events {
            answer.note(event);
        }
        if explicit {
            assert_eq!(answer.finish(), expected, "{events:?}");
            check_totals(&row, 1);
            for event in FACTS {
                answer.note(event);
                answer.measure(1, 1, Duration::MAX);
                assert_eq!(answer.finish(), expected, "{events:?}");
            }
        }
        drop(answer);
        assert_eq!(row.answers(expected), 1, "{events:?}");
        let head = events.iter().find_map(|event| match event {
            Head(code) => Some(*code),
            _ => None,
        });
        assert_eq!(row.responses(head), 1, "{events:?}");
        assert_eq!(row.duration_us(), 0);
        assert_eq!(row.received_bytes(), 0);
        assert_eq!(row.response_body_bytes(), 0);
        check_totals(&row, 1);
    }
}

#[test]
fn drops_before_and_after_handoff() {
    check_order(&[], End::Unknown);
    check_order(&[Limit], End::Limit);
    check_order(&[HEAD], End::Left);
    check_order(&[Head(StatusCode::from_u16(999).unwrap())], End::Left);
    check_order(&[HEAD, Uncertain], End::Unknown);
    check_order(
        &[HEAD, Head(StatusCode::BAD_GATEWAY), SourceFailed],
        End::Application,
    );
    for status in [101, 204, 304, 408, 502, 504] {
        check_order(
            &[Head(StatusCode::from_u16(status).unwrap()), BodyEnded],
            End::Complete,
        );
    }
}

#[test]
fn every_pair_including_repeated_evidence() {
    for (first, alone) in [
        (BodyEnded, End::Complete),
        (SourceFailed, End::Application),
        (Limit, End::Limit),
        (Left, End::Left),
        (Uncertain, End::Unknown),
    ] {
        for &second in &FACTS[1..] {
            let expected = if [first, second].contains(&BodyEnded) {
                End::Complete
            } else if first == second {
                alone
            } else {
                End::Unknown
            };
            check_order(&[HEAD, first, second], expected);
        }
    }
}

#[test]
fn every_order_of_every_subset() {
    fn visit(events: &mut Vec<Evidence>) {
        let end = if events.contains(&BodyEnded) {
            End::Complete
        } else {
            let causes: Vec<_> = events.iter().copied().filter(|&e| e != HEAD).collect();
            match causes.as_slice() {
                [SourceFailed] => End::Application,
                [Limit] => End::Limit,
                [Left] => End::Left,
                [] if events.contains(&HEAD) => End::Left,
                _ => End::Unknown,
            }
        };
        check_order(events, end);
        for next in FACTS {
            if !events.contains(&next) {
                events.push(next);
                visit(events);
                events.pop();
            }
        }
    }
    visit(&mut Vec::new());
}

#[test]
fn random_sequences_count_once() {
    let mut seed = 19_u64;
    let mut roll = |limit| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed >> 33).unwrap() % limit
    };
    let row = SiteMetrics::default();
    for count in 1..=10_000 {
        let mut answer = row.answer();
        for _ in 0..roll(50) {
            match roll(8) {
                0 => {
                    answer.finish();
                }
                1 => {
                    let code = u16::try_from(100 + roll(900)).unwrap();
                    answer.note(Head(StatusCode::from_u16(code).unwrap()));
                }
                _ => answer.note(FACTS[roll(FACTS.len())]),
            }
        }
        drop(answer);
        check_totals(&row, count);
    }
}
