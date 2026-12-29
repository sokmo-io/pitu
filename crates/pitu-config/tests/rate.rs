//! Site and path rate limits have the same required fields and bounds.

use pitu_config::{Config, Location};
use std::fmt::Write;

const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
const PATH: &str = "[[sites.paths]]\nexact = '/login'\n";

#[test]
fn rates_round_trip_including_zero_extra_requests() {
    let source = format!(
        "{SITE}rate = {{requests=1000000, per_seconds=3600, burst=1000000}}\n{PATH}rate = {{requests=1, per_seconds=1, burst=0}}"
    );
    let config = Config::parse(&source).unwrap();
    let printed = toml::to_string(&config).unwrap();
    assert_eq!(printed.matches("burst").count(), 2);
    assert_eq!(Config::parse(&printed).unwrap(), config);
}

#[test]
fn rate_errors_point_to_the_number() {
    for (key, value, range) in [
        ("requests", "0", "1 to 1000000"),
        ("requests", "1000001", "1 to 1000000"),
        ("per_seconds", "0", "1 to 3600"),
        ("per_seconds", "3601", "1 to 3600"),
        ("burst", "-1", "0 to 1000000"),
        ("burst", "1000001", "0 to 1000000"),
        ("burst", "9223372036854775807", "0 to 1000000"),
        ("per_seconds", "'private'", "1 to 3600"),
        ("requests", "1.5", "1 to 1000000"),
    ] {
        for (owner, section, line) in [("", "sites", 5), (PATH, "sites.paths", 7)] {
            let mut text = format!("{SITE}{owner}[{section}.rate]\n{key} = {value}\n");
            for other in ["requests", "per_seconds", "burst"] {
                if key != other {
                    writeln!(text, "{other} = 1").unwrap();
                }
            }
            let error = Config::parse(&text).unwrap_err();
            assert!(error.message().contains(range), "{error}");
            assert!(!error.message().contains("private"));
            assert_eq!(
                error.location(),
                Some(Location {
                    line,
                    column: key.len() + 4
                }),
                "{text}"
            );
        }
    }
}

#[test]
fn rates_are_complete_and_only_count_requests() {
    for owner in ["", PATH] {
        for bad in [
            "true",
            "[1, 1, 0]",
            "{}",
            "{requests=1,burst=1}",
            "{requests=1,per_seconds=1}",
            "{per_seconds=1,burst=1}",
            "{requests=1,per_seconds=1,burst=0,count_only=true}",
        ] {
            let error = Config::parse(&format!("{SITE}{owner}rate = {bad}")).unwrap_err();
            assert!(error.location().is_some(), "{bad}");
        }
    }
    assert!(
        Config::parse(&format!(
            "{SITE}{PATH}block = true\nrate = {{requests=1, per_seconds=1, burst=0}}"
        ))
        .is_err()
    );
}
