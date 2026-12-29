//! The response policy belongs to one site.
use pitu_config::{Config, Location};

const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
const TABLE: &str = "[sites.response]\n";

#[test]
fn defaults_and_overrides_round_trip() {
    let implicit = Config::parse(SITE).unwrap();
    let defaults = "hsts_seconds = 31536000\nimmutable = ['/build/assets']";
    for fields in ["", defaults] {
        assert_eq!(
            Config::parse(&format!("{SITE}{TABLE}{fields}")).unwrap(),
            implicit
        );
    }
    for seconds in [0, 63_072_000] {
        let input = format!("{SITE}{TABLE}hsts_seconds = {seconds}\nimmutable = []");
        let config = Config::parse(&input).unwrap();
        assert_ne!(config, implicit);
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }
}

#[test]
fn bad_prefixes_point_to_the_element_and_keep_its_value_private() {
    let long = format!("/{}//end", "x".repeat(65536));
    for prefix in [
        "", "relative", "/a/", "/a//b", "/a/..", "/%61", "/a?b", "/a#b", "/same", &long,
    ] {
        let input = format!("{SITE}{TABLE}immutable = ['/same',\n  '{prefix}']");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(
            error.location(),
            Some(Location { line: 6, column: 3 }),
            "{error}"
        );
        assert!(error.message().len() < 200);
    }
}

#[test]
fn wrong_types_ranges_and_unknown_keys_have_locations() {
    for (field, value) in [
        ("compression", "true"),
        ("compress", "1"),
        ("compress", "'private'"),
        ("hsts_seconds", "-1"),
        ("hsts_seconds", "63072001"),
        ("hsts_seconds", "'private'"),
        ("immutable", "'private'"),
        ("immutable", "[true]"),
    ] {
        let input = format!("{SITE}{TABLE}{field} = {value}");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(error.location().unwrap().line, 5, "{error}");
        assert!(error.message().contains(field), "{error}");
        assert!(!error.message().contains("private"), "{error}");
    }
}

#[test]
fn gzip_is_on_by_default_and_can_be_disabled() {
    let default = Config::parse(SITE).unwrap();
    for enabled in [true, false] {
        let config = Config::parse(&format!("{SITE}{TABLE}compress = {enabled}")).unwrap();
        assert_eq!(config == default, enabled);
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }
}
