use super::run;

#[test]
fn the_check_points_to_each_visitor_limit_above_the_total() {
    let file = concat!(env!("CARGO_TARGET_TMPDIR"), "/check-visitor-limits.toml");
    for (settings, expected) in [
        (
            "max_connections = 50\nmax_connections_per_ip = 51",
            "3:26: advice: Pitu refuses new connections once max_connections is reached. \
             Set max_connections_per_ip to 50 or less.",
        ),
        (
            "max_requests_per_ip = 10001",
            "2:23: advice: Once the number of open requests reaches max_connections, \
             Pitu answers 503 on the next request. Set max_requests_per_ip to 10000 or less.",
        ),
        ("max_connections = 1", ""),
        (
            "max_connections = 50\nmax_connections_per_ip = 50\nmax_requests_per_ip = 50",
            "",
        ),
        (
            "max_connections_per_ip = 9999\nmax_requests_per_ip = 10000",
            "",
        ),
    ] {
        let input = format!(
            "[server]\n{settings}\n[[sites]]\nhost='example.com'\nport=8001\n\
             limits={{body_mib=1,response_seconds=2}}\n[[sites.paths]]\nexact='/import'\n\
             limits={{body_mib=128,response_seconds=90}}"
        );
        std::fs::write(file, input).unwrap();
        let output = run(&["--check", file]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            output.stdout,
            format!("{file}: configuration is valid\n").as_bytes()
        );
        let said = String::from_utf8(output.stderr).unwrap();
        let advice: Vec<_> = said
            .lines()
            .filter(|line| line.contains(": advice:"))
            .collect();
        let wanted = (!expected.is_empty()).then(|| format!("{file}:{expected}"));
        assert_eq!(advice, wanted.as_slice(), "{settings}");
    }
}
