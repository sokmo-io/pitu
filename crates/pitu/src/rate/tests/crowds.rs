use super::*;
use crate::config::Config;

// One /48 has room for 1,000 distinct clients in the same shared allowance.
fn visit(table: &Table, rule: &Rule, i: u128) -> bool {
    table.take(&[rule], network(i), || 0, || {}).is_ok()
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
        let used = table.lock().len();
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
                .take(&[&busy], network(i), || 61 * SECOND, || {})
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
                table.take(matched, network(i), || 0, || {})
            })
            .is_ok()
    };
    for i in 0..CAPACITY as u128 {
        ask(&original, &old[0], 0, i);
    }
    let used = table.lock().len();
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
            || lines.set(lines.get() + 1),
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
    assert_eq!(lines.get(), 2);
}

#[test]
fn a_client_cannot_get_a_second_burst_in_either_direction() {
    let table = Table::new(4);
    let rule = Rule::new(rate(1, 10, 2));
    let ask = |i, t| table.take(&[&rule], ip(i), || t * SECOND, || {});
    for i in 1..=3 {
        ask(i, 0).unwrap();
    }
    // The fourth client spends two shared requests, then finds a place.
    ask(4, 1).unwrap();
    ask(4, 1).unwrap();
    assert_eq!(table.lock().len(), 3);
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
        free.push(CAPACITY - table.lock().len());
    }
    assert_eq!(free, [16384, 4096, 1024, 256, 64, 16, 4, 1, 0, 0]);
    assert_eq!(other_site(&table, &Rule::new(rate(5, 3600, 0))), 5);
    while table.expire(720 * SECOND) {}
    assert_eq!(table.lock().len(), 0);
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
    assert_eq!(CAPACITY - table.lock().len(), 4096);
    let other = Rule::new(rate(5, 3600, 0));
    // Four requests each from 250 clients fit in one IPv4 /24.
    for _ in 0..4 {
        for i in 1..=250 {
            assert_eq!(table.take(&[&other], ip(i), || 0, || {}), Ok(()));
        }
    }
    assert_eq!(other.places(), 250);
}
