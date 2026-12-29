use super::*;
use crate::config::Config;

// One /48 has room for 1,000 distinct clients in the same shared allowance.
fn visit(table: &Table, rule: &Rule, i: u128) -> bool {
    table.take(&[rule], network(i), || 0, |_| {}).is_ok()
}

fn other_site(table: &Table, rule: &Rule) -> usize {
    (0..1000).filter(|&i| visit(table, rule, i)).count()
}

#[test]
fn simultaneous_crowds_leave_room_at_another_site() {
    let mut results = Vec::new();
    for count in [1, 2, 10] {
        let table = Table::default();
        let rules: Vec<_> = (0..count).map(|_| Rule::new(rate(5, 3600, 0))).collect();
        // Take turns until even the shared allowances are spent.
        for i in 0..CAPACITY as u128 {
            let mut admitted = false;
            for rule in &rules {
                admitted |= visit(&table, rule, i);
            }
            if !admitted {
                break;
            }
        }
        let used = table.lock().clients.len();
        let served = other_site(&table, &Rule::new(rate(5, 3600, 0)));
        results.push((count, used, served));
    }
    assert_eq!(
        results,
        [(1, 49_152, 1000), (2, 56_174, 1000), (10, 63_422, 1000)]
    );
}

#[test]
fn crowds_whose_time_is_over_do_not_count_against_a_busy_site() {
    let table = Table::default();
    let old: Vec<_> = (0..4).map(|_| Rule::new(rate(5, 60, 0))).collect();
    for rule in &old {
        for i in 0..CAPACITY as u128 {
            if !visit(&table, rule, i) {
                break;
            }
        }
    }
    let busy = Rule::new(rate(5, 3600, 0));
    // The background task did not come round yet.
    let refused = (0..5000)
        .filter(|&i| {
            table
                .take(&[&busy], network(i), || 61 * SECOND, |_| {})
                .is_err()
        })
        .count();
    assert!(
        refused == 0 && busy.places() >= 4900,
        "{refused}, {}",
        busy.places()
    );
}

#[test]
fn a_site_added_by_reload_finds_room_after_a_lone_crowd() {
    let site =
        "[[sites]]\nhost='example.com'\nport=8001\nrate={requests=5,per_seconds=3600,burst=0}\n";
    let original = Config::parse(site).unwrap();
    let old = Rules::index(&original, None);
    let table = Table::default();
    let ask = |config: &Config, rules: &Rules, index: usize, i| {
        rules
            .admit(&config.sites[index], &[], |matched| {
                table.take(matched, network(i), || 0, |_| {})
            })
            .is_ok()
    };
    for i in 0..CAPACITY as u128 {
        ask(&original, &old[0], 0, i);
    }
    let used = table.lock().clients.len();
    let next = Config::parse(&format!(
        "{site}{}",
        site.replace("example.com", "new.example.com")
    ))
    .unwrap();
    let rules = Rules::index(&next, Some((&original, &old)));
    drop(old);
    let served = (0..1000).filter(|&i| ask(&next, &rules[1], 1, i)).count();
    assert_eq!((used, served), (49_152, 1000));
    assert!(!ask(&next, &rules[0], 0, 60_000));
    assert!(ask(&next, &rules[0], 0, 1));
}

#[test]
fn the_first_shared_charge_warns_once_until_half_the_table_is_free() {
    let table = Table::new(8);
    let rule = Rule::new(rate(1, 10, 100));
    let lines = std::cell::Cell::new(0);
    let ask = |i, t| {
        table.take(
            &[&rule],
            ip(i),
            || t * SECOND,
            |_| lines.set(lines.get() + 1),
        )
    };
    for i in 1..=6 {
        ask(i, 0).unwrap();
    }
    assert_eq!(lines.get(), 0);
    ask(7, 0).unwrap();
    assert_eq!(lines.get(), 1);
    for i in 8..=255 {
        let _ = ask(i, 0);
    }
    assert_eq!(lines.get(), 1);
    table.expire(10 * SECOND);
    for i in 1..=7 {
        ask(i, 10).unwrap();
    }
    assert_eq!(lines.get(), 1);
    // The new places inherited the whole shared burst spent at time zero.
    table.expire(1020 * SECOND);
    for i in 1..=7 {
        ask(i, 1021).unwrap();
    }
    assert_eq!(lines.get(), 2);
}

#[test]
fn a_client_cannot_get_a_second_burst_in_either_direction() {
    let table = Table::new(4);
    let rule = Rule::new(rate(1, 10, 2));
    let ask = |i, t| table.take(&[&rule], ip(i), || t * SECOND, |_| {});
    for i in 1..=3 {
        ask(i, 0).unwrap();
    }
    // The fourth client spends two shared requests, then finds a place.
    ask(4, 1).unwrap();
    ask(4, 1).unwrap();
    assert_eq!(table.lock().clients.len(), 3);
    ask(4, 10).unwrap();
    assert_eq!(ask(4, 10), Err(1));
    // Keep the other places busy past client four's refill.
    for i in 5..=6 {
        for _ in 0..2 {
            ask(i, 12).unwrap();
        }
    }
    ask(4, 20).unwrap();
    assert_eq!(ask(4, 20), Err(1));
    ask(5, 22).unwrap();
    ask(6, 22).unwrap();
    // Only now has client four earned its whole burst back. Another
    // client takes its place and one request is already spent in the /24.
    ask(7, 41).unwrap();
    ask(8, 41).unwrap();
    ask(4, 41).unwrap();
    ask(4, 41).unwrap();
    assert_eq!(ask(4, 41), Err(10));
}

#[test]
fn successive_crowds_can_spend_what_the_previous_crowds_left() {
    let table = Table::default();
    let mut free = Vec::new();
    for _ in 0..10 {
        let rule = Rule::new(rate(5, 3600, 0));
        for i in 0..CAPACITY as u128 {
            if !visit(&table, &rule, i) {
                break;
            }
        }
        free.push(CAPACITY - table.lock().clients.len());
    }
    assert_eq!(free, [16384, 4096, 1024, 256, 64, 16, 4, 1, 0, 0]);
    assert_eq!(other_site(&table, &Rule::new(rate(5, 3600, 0))), 5);
    while table.expire(720 * SECOND) {}
    assert_eq!(table.lock().clients.len(), 0);
}

#[test]
fn two_successive_crowds_leave_room_for_clients_in_one_ipv4_network() {
    let table = Table::default();
    let crowds = [Rule::new(rate(5, 3600, 0)), Rule::new(rate(5, 3600, 0))];
    for rule in &crowds {
        for i in 0..CAPACITY as u128 {
            if !visit(&table, rule, i) {
                break;
            }
        }
    }
    assert_eq!(CAPACITY - table.lock().clients.len(), 4096);
    let other = Rule::new(rate(5, 3600, 0));
    // Four requests each from 250 clients fit in one IPv4 /24.
    for _ in 0..4 {
        for i in 1..=250 {
            assert_eq!(table.take(&[&other], ip(i), || 0, |_| {}), Ok(()));
        }
    }
    assert_eq!(other.places(), 250);
}

#[test]
fn a_steady_client_stays_limited_among_a_hundred_thousand_others() {
    let table = Table::default();
    let rule = Rule::new(rate(1, 10, 0));
    let ask = |address, second| table.take(&[&rule], address, || second * SECOND, |_| {});
    let steady = ip(1);
    ask(steady, 0).unwrap();
    for second in 0..10 {
        for i in 0..10_000 {
            let _ = ask(network(second * 10_000 + i), second);
        }
        assert_eq!(
            ask(steady, second),
            Err(10 - u64::try_from(second).unwrap())
        );
    }
    assert_eq!(rule.places(), 3 * CAPACITY / 4);
    assert_eq!(table.times_full(), 1);
    assert_eq!(ask(steady, 10), Ok(()));
    assert_eq!(ask(steady, 10), Err(10));
}

#[test]
fn a_brief_gap_after_hours_full_does_not_repeat_the_warning() {
    let table = Table::new(1);
    let rule = Rule::new(rate(1, 1, 0));
    let lines = std::cell::Cell::new(0);
    let fill = |now| {
        for i in 1..=2 {
            table
                .take(&[&rule], ip(i), || now, |_| lines.set(lines.get() + 1))
                .unwrap();
        }
    };
    for second in 0..=7200 {
        fill(second * SECOND);
    }
    assert_eq!(lines.get(), 1);
    table.expire(7201 * SECOND);
    fill(7202 * SECOND - 1);
    assert_eq!(lines.get(), 1);
    fill(7204 * SECOND - 1);
    assert_eq!(lines.get(), 2);
    assert_eq!(table.times_full(), 2);
}

#[test]
fn a_quarter_of_the_table_free_does_not_repeat_the_warning() {
    let table = Table::new(100);
    let slow = Rule::new(rate(1, 3600, 0));
    let quick = Rule::new(rate(1, 1, 0));
    let lines = std::cell::Cell::new(0);
    let ask = |rule: &Rule, i, second| {
        let warn = |_: Full<'_>| lines.set(lines.get() + 1);
        let _ = table.take(&[rule], network(i), || second * SECOND, warn);
    };
    for i in 0..60 {
        ask(&slow, i, 0);
    }
    for second in [0, 4] {
        for i in 100..140 {
            ask(&quick, i, second);
        }
        assert_eq!(lines.get(), 1);
        while table.expire((second + 2) * SECOND) {}
        assert_eq!(table.lock().clients.len(), 60);
    }
}

#[test]
fn a_gap_before_the_warning_does_not_repeat_it() {
    let table = Table::new(1000);
    let (first, second) = (Rule::new(rate(1, 1, 0)), Rule::new(rate(1, 2, 0)));
    let lines = std::cell::Cell::new(0);
    let ask = |rule: &Rule, i: u128, at| {
        let warn = |_: Full<'_>| lines.set(lines.get() + 1);
        // Each in a /48 of its own, so that one shared allowance does not hold all back.
        let _ = table.take(&[rule], network(i << 16), || at * SECOND, warn);
    };
    for i in 0..740 {
        ask(&second, i, 0);
    }
    for i in 0..190 {
        ask(&first, i, 0);
    }
    assert_eq!((table.lock().clients.len(), lines.get()), (930, 0));
    // All places are over since second two, but nobody has reclaimed them yet.
    ask(&second, 2000, 5);
    assert_eq!(lines.get(), 1);
    for i in 2001..4000 {
        ask(&second, i, 5);
    }
    assert_eq!(second.places(), 750);
    assert_eq!(lines.get(), 1);
}

#[test]
fn only_a_new_client_fills_the_table_and_the_first_full_rule_is_named() {
    let (site, login) = (Rule::new(rate(5, 3600, 0)), Rule::new(rate(5, 3600, 0)));
    let table = Table::new(2);
    for _ in 0..3 {
        let quiet = |_: Full<'_>| panic!("a place is free");
        table.take(&[&site], ip(1), || 0, quiet).unwrap();
    }
    let table = Table::new(1);
    let mut named = false;
    let warn = |full: Full<'_>| named = std::ptr::eq(full.rule, &raw const site);
    table.take(&[&site, &login], ip(1), || 0, warn).unwrap();
    assert!(named);
}
