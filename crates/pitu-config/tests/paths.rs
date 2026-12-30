//! The checker points to the rule to fix without printing its path.

use pitu_config::{Config, Location};

const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n[[sites.paths]]\n";

#[test]
fn path_rules_belong_to_one_site_and_round_trip() {
    let input = format!(
        "{SITE}prefix = '/private'\nblock = true\n\
         [[sites.paths]]\nexact = '/private/item'\nblock = true\n\
         [[sites]]\nhost = 'other.example.com'\nport = 8002\n\
         [[sites.paths]]\nexact = '/private'\nblock = true"
    );
    let config = Config::parse(&input).unwrap();
    assert_eq!(
        Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
        config
    );
}

#[test]
fn path_errors_have_a_line_and_column() {
    for (entry, line, message) in [
        ("block = true", 4, "prefix"),
        (
            "prefix = '/private'\nexact = '/b'\nblock = true",
            4,
            "exact",
        ),
        ("exact = '/private'", 4, "block"),
        ("prefix = '/'\nblock = false", 4, "true"),
        (
            "prefix = '/private'\nblock = true\n[[sites.paths]]\nexact = '/private'\nblock = true",
            8,
            "already",
        ),
    ] {
        let error = Config::parse(&format!("{SITE}{entry}")).unwrap_err();
        let column = if line == 8 { 9 } else { 1 };
        assert_eq!(error.location(), Some(Location { line, column }), "{error}");
        assert!(error.message().contains(message), "{error}");
        assert!(!error.message().contains("/private"));
    }
}

#[test]
fn only_normal_paths_can_be_written() {
    for path in [
        "", "private", "//a", "/a/", "/a//b", "/.", "/a/..", "/%61", "/a%2Fb", "/a\\b", "/a?q",
        "/a#b", "/%", "/%00",
    ] {
        let error = Config::parse(&format!("{SITE}prefix = '{path}'\nblock = true")).unwrap_err();
        assert_eq!(
            error.location(),
            Some(Location {
                line: 5,
                column: 10
            }),
            "{error}"
        );
        assert!(error.message().contains("normal"), "{error}");
    }
}

#[test]
fn other_path_settings_are_unknown() {
    for key in ["users", "websockets", "sensitive_paths"] {
        let input = format!("{SITE}prefix = '/a'\nblock = true\n{key} = true");
        let error = Config::parse(&input).unwrap_err();
        if key == "sensitive_paths" {
            assert_eq!(
                error.message(),
                "`sensitive_paths` is no setting here. It belongs directly below `[[sites]]`."
            );
        } else {
            assert_eq!(
                error.message(),
                toml::from_str::<Config>(&input).unwrap_err().message()
            );
        }
        assert_eq!(error.location(), Some(Location { line: 7, column: 1 }));
    }
}

#[test]
fn wrong_kinds_do_not_repeat_path_values() {
    for (entry, key) in [
        ("exact = '/a'\nrate = true", "rate"),
        ("exact = '/a'\nport = true", "port"),
        ("prefix = '/a'\nlimits = true", "limits"),
        ("prefix = 1\nblock = true", "prefix"),
        ("exact = true\nblock = true", "exact"),
        ("prefix = '/a'\nblock = '/private'", "block"),
    ] {
        let error = Config::parse(&format!("{SITE}{entry}")).unwrap_err();
        assert!(error.message().contains(key), "{error}");
        assert!(!error.message().contains("/private"), "{error}");
        assert!(error.location().is_some());
    }
}

#[test]
fn path_settings_round_trip_without_filling_in_missing_limits() {
    let input = format!(
        "{SITE}prefix = '/app'\nport = 8080\nlimits = {{ connect_seconds = 3 }}\n\
        [[sites.paths]]\nexact = '/app/send'\nlimits = {{ restart_wait_seconds = 0 }}"
    );
    let config = Config::parse(&input).unwrap();
    let text = toml::to_string(&config).unwrap();
    assert_eq!(text.matches("body_mib").count(), 1);
    assert_eq!(Config::parse(&text).unwrap(), config);
}

#[test]
fn path_settings_have_the_site_ranges_and_cannot_point_back_to_pitu() {
    for (setting, message) in [
        ("port = 0", "65535"),
        ("port = -1", "65535"),
        ("port = 65536", "65535"),
        ("port = 80", "listens"),
        ("port = 443", "listens"),
        ("limits.body_mib = 10241", "10240"),
        ("limits.connect_seconds = -1", "60"),
        ("limits.response_seconds = 0", "3600"),
        ("limits.stream_idle_seconds = 86401", "86400"),
        ("limits.restart_wait_seconds = 61", "60"),
        ("limits.body_mib = '/private'", "10240"),
    ] {
        let input = format!("{SITE}exact = '/private'\n{setting}");
        let error = Config::parse(&input).unwrap_err();
        assert!(error.message().contains(message), "{setting}: {error}");
        assert!(!error.message().contains("/private"));
        assert_eq!(
            error.location(),
            Some(Location {
                line: 6,
                column: setting.find(" = ").unwrap() + 4
            }),
            "{error}"
        );
    }
    for setting in [
        "limits = {}",
        "limits.unknown = 1",
        "block = false\nport = 9000",
        "block = true\nport = 9000",
        "block = true\nlimits.body_mib = 2",
    ] {
        assert!(
            Config::parse(&format!("{SITE}prefix = '/'\n{setting}")).is_err(),
            "{setting}"
        );
    }
}

#[test]
fn path_ports_are_checked_against_the_actual_listeners_too() {
    let config = Config::parse(&format!("{SITE}prefix = '/app'\nport = 8080")).unwrap();
    for address in ["[::]:8080", "0.0.0.0:8080", "[::ffff:127.0.0.1]:8080"] {
        assert!(config.check_open(&[address.parse().unwrap()]).is_err());
    }
    assert!(
        config
            .check_open(&["192.0.2.1:8080".parse().unwrap()])
            .is_ok()
    );
}

#[test]
fn sensitive_paths_round_trips_and_reports_wrong_values() {
    let site = "[[sites]]\nhost='example.com'\nport=8001\n";
    let config = Config::parse(site).unwrap();
    for value in [true, false] {
        let settings = Config::parse(&format!("{site}sensitive_paths = {value}")).unwrap();
        assert_eq!(config == settings, value);
        assert_eq!(
            Config::parse(&toml::to_string(&settings).unwrap()).unwrap(),
            settings
        );
    }
    let error = Config::parse(&format!("{site}sensitive_paths = 'private'")).unwrap_err();
    assert_eq!(
        error.location(),
        Some(Location {
            line: 4,
            column: 19
        })
    );
    assert!(error.message().contains("true or false"), "{error}");
    assert!(!error.message().contains("private"));
}
