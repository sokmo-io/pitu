use super::*;
use std::sync::Barrier;
use std::thread;

fn rate(requests: u32, per_seconds: u32, burst: u32) -> Rate {
    Rate {
        requests,
        per_seconds,
        burst,
    }
}

fn ip(i: u8) -> IpAddr {
    [192, 0, 2, i].into()
}

#[test]
fn refill_never_rounds_a_fractional_interval_down() {
    for (limit, elapsed, expected) in [
        (rate(1, 1, 0), 0, Err(1)),
        (rate(1, 3600, 0), 1, Err(3600)),
        (rate(3, 1, 0), 333_333_333, Err(1)),
        (rate(3, 1, 0), 333_333_334, Ok(())),
        (rate(1_000_000, 1, 1_000_000), 999, Err(1)),
        (rate(1_000_000, 1, 1_000_000), 1000, Ok(())),
    ] {
        let full =
            u128::from(limit.requests + limit.burst) * u128::from(limit.per_seconds) * SECOND;
        let result = advance(limit, full, elapsed).map(drop);
        assert_eq!(result, expected, "{limit:?} {elapsed}");
    }
}

#[test]
fn random_arrivals_match_an_exact_balance_and_every_wait_is_sufficient() {
    let mut random = 42_u64;
    for limit in [
        rate(1, 1, 0),
        rate(3, 11, 2),
        rate(37, 4, 10),
        rate(1, 3600, 1),
        rate(999_983, 1, 0),
    ] {
        let price = u128::from(limit.per_seconds) * SECOND;
        let speed = u128::from(limit.requests);
        let capacity = u128::from(limit.requests + limit.burst) * price;
        let (mut balance, mut now, mut finish) = (capacity, 0, 0);
        for _ in 0..10_000 {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let step = u128::from(random >> 32) % (price * 3 / speed / 2);
            now += step;
            balance = capacity.min(balance + step * speed);
            match advance(limit, finish, now) {
                Ok(next) => {
                    assert!(balance >= price);
                    balance -= price;
                    finish = next;
                }
                Err(delay) => {
                    assert!(balance < price);
                    assert_eq!(
                        u128::from(delay),
                        (price - balance).div_ceil(SECOND * speed)
                    );
                    assert!(advance(limit, finish, now + SECOND * u128::from(delay)).is_ok());
                }
            }
        }
    }
}

#[test]
fn overflow_does_not_reset_when_a_place_opens() {
    let rule = Rule::new(rate(1, 10, 0));
    let table = Table::new(2);
    let mut messages = 0;
    let mut ask = |i, second| table.take(&[&rule], ip(i), || second * SECOND, |_| messages += 1);
    assert_eq!(ask(1, 0), Ok(()));
    assert_eq!(ask(2, 2), Ok(()));
    assert_eq!(ask(3, 3), Ok(()));
    for i in 4..=250 {
        assert_eq!(ask(i, 4), Err(9));
        assert_eq!(ask(2, 4), Err(8));
    }
    assert_eq!(ask(3, 10), Err(3));
    assert_eq!(ask(3, 13), Ok(()));
    assert_eq!(ask(2, 13), Ok(()));
    assert_eq!(ask(4, 13), Ok(()));
    assert_eq!(messages, 2);
    table.expire(23 * SECOND);
    assert_eq!(table.lock().clients.len(), 0);
}

#[test]
fn a_simultaneous_first_burst_has_one_allowance() {
    let table = Table::new(32);
    let rule = Rule::new(rate(3, 60, 2));
    let ready = Barrier::new(16);
    thread::scope(|scope| {
        let callers: Vec<_> = (0..16)
            .map(|_| {
                scope.spawn(|| {
                    ready.wait();
                    table.take(&[&rule], ip(1), || 0, |_| panic!())
                })
            })
            .collect();
        assert_eq!(
            callers.into_iter().flat_map(|t| t.join().unwrap()).count(),
            5
        );
    });
}

#[test]
fn a_steady_client_can_return_at_the_promised_second_even_under_pressure() {
    let rule = Rule::new(rate(1, 10, 0));
    let table = Table::new(1);
    let ask = |i, t| table.take(&[&rule], ip(i), || t * SECOND, |_| {});
    assert_eq!(ask(1, 0), Ok(()));
    for t in [0, 10, 20, 30] {
        assert_eq!(ask(1, t + 1), Err(9));
        for i in 2..=250 {
            let _ = ask(i, t + 2);
        }
        assert_eq!(ask(1, t + 10), Ok(()));
    }
}

#[test]
fn unspecified_clients_share_one_allowance() {
    let table = Table::new(4);
    let rule = Rule::new(rate(1, 5, 0));
    let ask = |ip: &str| table.take(&[&rule], ip.parse().unwrap(), || 0, |_| panic!());
    assert_eq!(ask("0.0.0.0"), Ok(()));
    assert_eq!(ask("::"), Err(5));
    assert_eq!(ask("::ffff:0.0.0.0"), Err(5));
}

#[tokio::test(start_paused = true)]
async fn one_budget_for_every_rule_and_idle_memory_returns_in_batches() {
    use std::net::Ipv6Addr;
    let first = Rule::new(rate(1, 1, 0));
    let second = Rule::new(rate(1, 1, 0));
    let table = Arc::new(Table::default());
    let reaper = tokio::spawn(Arc::clone(&table).reclaim(Duration::from_secs(5)));
    tokio::task::yield_now().await;
    let mut warnings = 0;
    for i in 0..CAPACITY / 2 + 100 {
        let ip = Ipv6Addr::from_bits((0x2001_0db8_u128 << 96) | (i as u128) << 64);
        let result = table.take(
            &[&first, &second],
            ip.into(),
            || table.now(),
            |_| warnings += 1,
        );
        assert_eq!(result.is_ok(), i <= 28_087);
    }
    assert_eq!(table.lock().clients.len(), 56_174);
    // Other rules can still fill the rest of the same budget.
    for _ in 0..7 {
        let rule = Rule::new(rate(1, 1, 0));
        for i in 0..CAPACITY as u128 {
            if table
                .take(&[&rule], network(i), || table.now(), |_| warnings += 1)
                .is_err()
            {
                break;
            }
        }
    }
    assert_eq!(warnings, 1);
    assert_eq!(table.lock().clients.len(), CAPACITY);
    tokio::time::advance(Duration::from_secs(5)).await;
    for _ in 0..CAPACITY {
        tokio::task::yield_now().await;
        if table.lock().clients.len() == 0 {
            break;
        }
    }
    assert_eq!(table.lock().clients.len(), 0);
    reaper.abort();
}

#[test]
fn the_last_free_slot_reports_full_once_until_there_is_room() {
    let rule = Rule::new(rate(1, 10, 0));
    let table = Table::new(1);
    let messages = std::cell::Cell::new(0);
    let ask = |i, t| {
        table.take(
            &[&rule],
            ip(i),
            || t * SECOND,
            |_| messages.set(messages.get() + 1),
        )
    };
    assert_eq!(ask(1, 0), Ok(()));
    assert_eq!(messages.get(), 1);
    assert_eq!(ask(2, 0), Ok(()));
    assert_eq!(ask(3, 0), Err(10));
    assert_eq!(messages.get(), 1);
    assert_eq!(ask(4, 12), Ok(()));
    assert_eq!(messages.get(), 2);
}

/// One of many networks that a single owner can have.
fn network(i: u128) -> IpAddr {
    std::net::Ipv6Addr::from_bits(0x2001_0db8 << 96 | i << 64).into()
}

fn visitor(i: u32) -> IpAddr {
    std::net::Ipv4Addr::from_bits(0x0a00_0001 + (i << 8)).into()
}

#[test]
fn a_crowd_at_one_rule_leaves_the_others_and_other_networks_alone() {
    let table = Table::new(500);
    let strict = Rule::new(rate(5, 3600, 0));
    let other = Rule::new(rate(50, 60, 50));
    let ask = |rule: &Rule, who| table.take(&[rule], who, || 0, |_| {}).is_ok();
    let served = (0..20_000).filter(|&i| ask(&strict, network(i))).count();
    assert_eq!(served, 380, "the places, and one shared allowance");
    // About four visitors fall together in each part.
    let admitted = (0..1_000).filter(|&i| ask(&other, visitor(i))).count();
    assert_eq!(admitted, 1_000, "another rule");
    // Here a part holds five, and one part belongs to the crowd.
    let admitted = (0..256).filter(|&i| ask(&strict, visitor(i))).count();
    assert!(admitted > 230, "{admitted} of 256 at the same rule");
}

#[test]
fn a_place_that_is_used_again_and_again_is_reported_once() {
    let table = Table::new(100);
    let quick = Rule::new(rate(10, 1, 10));
    let lines = std::cell::Cell::new(0);
    let ask = |rule: &Rule, who, now| {
        let warn = |_: Full<'_>| lines.set(lines.get() + 1);
        table.take(&[rule], who, || now, warn).unwrap();
    };
    for count in [75, 19, 5] {
        let strict = Rule::new(rate(1, 3600, 0));
        for i in 0..count {
            ask(&strict, network(i), 0);
        }
    }
    assert_eq!(table.lock().clients.len(), 99);
    for i in 0..1_000 {
        ask(&quick, ip(1), i * SECOND);
    }
    assert_eq!(lines.get(), 1);
}

#[test]
fn a_refusal_holds_no_place_of_a_rule_that_agreed() {
    let table = Table::new(10);
    let site = Rule::new(rate(10, 1, 0));
    let login = Rule::new(rate(1, 3600, 0));
    let ask = |now| table.take(&[&site, &login], ip(1), || now, |_| {});
    assert_eq!(ask(0), Ok(()));
    assert_eq!(ask(0), Err(3600));
    assert_eq!(table.lock().clients.len(), 2);
    table.expire(SECOND);
    assert_eq!(table.lock().clients.len(), 1);
}

mod crowds;
mod places;

#[test]
fn metrics_one_shortage_until_half_is_free_for_one_second() {
    let table = Table::new(4);
    let rule = Rule::new(rate(1, 1, 0));
    let other = Rule::new(rate(1, 1, 0));
    let fill = |now| {
        for i in 0..4 {
            table.take(&[&rule], ip(i), || now, |_| {}).unwrap();
        }
        // The fourth client shares. Another rule can take the last place.
        assert_eq!(table.lock().clients.len(), 3);
        table.take(&[&other], ip(1), || now, |_| {}).unwrap();
    };
    let config = crate::config::Config::parse("[[sites]]\nhost='example.com'\nport=1\n").unwrap();
    let live = crate::live::Live::new(config).unwrap().with_metrics(1);
    let mut load = crate::load::Load::new(1);
    fill(0);
    assert_eq!(table.times_full(), 1);
    fill(2 * SECOND - 1);
    assert_eq!(table.times_full(), 1);
    fill(4 * SECOND - 1);
    assert_eq!(table.times_full(), 2);
    load.rates = Arc::new(table);
    assert_eq!(live.server_metrics(&load, None).unwrap().rate_table_full, 2);
}
