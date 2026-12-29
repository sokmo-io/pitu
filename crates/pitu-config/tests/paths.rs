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
    for key in [
        "port",
        "limits",
        "access",
        "rate",
        "public",
        "websockets",
        "sensitive_paths",
    ] {
        let input = format!("{SITE}prefix = '/a'\nblock = true\n{key} = true");
        let error = Config::parse(&input).unwrap_err();
        assert!(
            error.message().contains(&format!("unknown field `{key}`")),
            "{error}"
        );
        assert_eq!(error.location(), Some(Location { line: 7, column: 1 }));
    }
}

#[test]
fn wrong_kinds_do_not_repeat_path_values() {
    for (entry, key) in [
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
