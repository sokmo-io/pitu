#[test]
fn time_admissions() {
    use std::hint::black_box;
    const COUNT: u32 = 500_000;
    for full in [false, true] {
        let table = Table::new(if full { 1 } else { CAPACITY });
        let rule = Rule::new(rate(1_000_000, 1, 0));
        let filler = Rule::new(rate(1, 3600, 0));
        let anchor = if full { &filler } else { &rule };
        table.take(&[anchor], ip(1), || 0, |_| {}).unwrap();
        let mut times = Vec::new();
        for round in 0..11 {
            let start = std::time::Instant::now();
            for i in 0..COUNT {
                let address = black_box(ip(if full { 2 } else { 1 }));
                table
                    .take(
                        &[&rule],
                        address,
                        || u128::from(round * COUNT + i) * 950,
                        |_| black_box(()),
                    )
                    .unwrap();
            }
            times.push(start.elapsed().as_secs_f64() * 1e9 / f64::from(COUNT));
        }
        times.sort_by(f64::total_cmp);
        eprintln!("full={full} ns/request {times:.2?}");
    }
}
