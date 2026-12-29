// Temporary timing test for rate/tests.rs. Use Rule in place of Limit before #291.

#[test]
fn measure_places() {
    eprintln!("limit {}", size_of::<Limit>());
    for full in [false, true] {
        let table = Table::default();
        let fill: Vec<_> = (0..10).map(|_| Rule::new(rate(5, 3600, 0))).collect();
        if full {
            for rule in &fill {
                for i in 0..CAPACITY as u128 {
                    if table.take(&[rule], network(i), || 0, || {}).is_err() {
                        break;
                    }
                }
                if table.lock().len() == CAPACITY {
                    break;
                }
            }
            assert_eq!(table.lock().len(), CAPACITY);
        }
        let rule = Rule::new(rate(1_000_000, 1, 0));
        let mut samples = Vec::new();
        for i in 0..20_000 {
            let mut start = None;
            table
                .take(
                    &[&rule],
                    network(i),
                    || {
                        start = Some(std::time::Instant::now());
                        0
                    },
                    || {},
                )
                .unwrap();
            samples.push(start.unwrap().elapsed().as_nanos());
        }
        samples.sort_unstable();
        eprintln!("full {full}: {} {}", samples[10000], samples[19000]);
    }
}
