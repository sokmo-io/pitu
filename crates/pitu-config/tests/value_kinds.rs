//! What to write when an option has the wrong kind of value.

use pitu_config::{Config, Location};

#[test]
fn wrong_numbers_point_at_the_value_and_give_the_range() {
    for (before, after, line, column, message) in [
        (
            "[server]\nmax_connections = ",
            "",
            2,
            19,
            "[server]: write max_connections as a whole number from 1 to 1000000, without quotes.",
        ),
        (
            "[[sites]]\n[sites.limits]\nbody_mib = ",
            "",
            3,
            12,
            "[sites.limits]: write body_mib as a whole number from 1 to 10240, without quotes.",
        ),
        (
            "[[sites]]\nphp = { socket = '/a', processes = ",
            " }",
            2,
            36,
            "php: write processes as a whole number from 1 to 1000, without quotes.",
        ),
    ] {
        for value in [
            "5.5",
            "9223372036854775808",
            r#""500""#,
            "true",
            "[5]",
            "'many'",
            "{ other = 5 }",
        ] {
            let input = format!("{before}{value}{after}");
            let error = Config::parse(&input).unwrap_err();
            assert_eq!(error.location(), Some(Location { line, column }), "{error}");
            assert_eq!(error.message(), message, "{input}");
        }
    }
}

#[test]
fn wrong_kinds_name_the_option_and_say_what_to_write() {
    for (input, key, advice) in [
        ("[[sites]]\npublic = 5", "public", "path in quotes"),
        ("[[sites]]\nstorage = []", "storage", "path in quotes"),
        ("[[sites]]\nphp.socket = true", "socket", "path in quotes"),
        ("[[sites]]\nhost = 1", "host", "text in quotes"),
        ("[[sites]]\nid = true", "id", "text in quotes"),
        ("[[sites]]\nport = 5.5", "port", "1 to 65535"),
        ("[[sites]]\naliases = 'example.com'", "aliases", "list"),
        (
            "[[sites]]\nredirect_from = [\n'example.com', 5]",
            "redirect_from",
            "list",
        ),
        ("[[sites]]\ntrusted_proxies.from = 5", "from", "list"),
        (
            "[[sites]]\ntrusted_proxies.header = false",
            "header",
            "x-forwarded-for",
        ),
        ("[acme]\nemail = true", "email", "text in quotes"),
        ("[acme]\nprofile = 5", "profile", "text in quotes"),
        ("[acme]\ndirectory = []", "directory", "text in quotes"),
        ("[acme]\ndirectory_ca = 5", "directory_ca", "path in quotes"),
        ("[acme]\nstorage = true", "storage", "path in quotes"),
        ("[server]\nhttp = 'example.com'", "http", "list"),
        ("[server]\nhttps = [false]", "https", "list"),
        (
            "[server]\nvisitor_engine = 5",
            "visitor_engine",
            "pitu-http",
        ),
        (
            "[server]\napplication_client = []",
            "application_client",
            "pitu-http",
        ),
        ("[networks]\nmax_connections = 5", "max_connections", "list"),
        (
            "[server]\nvisitor_engine = {}",
            "visitor_engine",
            "pitu-http",
        ),
        (
            "[server]\nvisitor_engine = { hyper = 1 }",
            "visitor_engine",
            "pitu-http",
        ),
        (
            "server = { visitor_engine.hyper = 1 }",
            "visitor_engine",
            "pitu-http",
        ),
        (
            "[server]\nvisitor_engine = { hyper = [1] }",
            "visitor_engine",
            "pitu-http",
        ),
        (
            "[server]\napplication_client = { hyper = { x = 1 } }",
            "application_client",
            "pitu-http",
        ),
        ("server = 2026-12-29", "server", "[server]"),
        ("server = [[], [], true]", "server", "[server]"),
        ("acme = [true]", "acme", "[acme]"),
        ("networks = true", "networks", "[networks]"),
        ("[[sites]]\nphp = [true]", "php", "socket"),
        ("[[sites]]\nphp = ['/a', true]", "php", "socket"),
        ("[[sites]]\nphp = []", "php", "socket"),
        ("[[sites]]\ntrusted_proxies = []", "trusted_proxies", "from"),
        ("[[sites]]\nlimits = [true]", "limits", "body_mib"),
        (
            "sites = [{ host = 'example.com', port = 8001, limits = true }]",
            "limits",
            "limits = { body_mib = 64 }",
        ),
        ("[[sites]]\ntrusted_proxies = 5", "trusted_proxies", "from"),
        (
            "sites = [['id', 'host', [], [], 8001, {socket='/a'}, true]]",
            "sites",
            "[[sites]]",
        ),
        ("sites = [1]", "sites", "[[sites]]"),
        ("sites = 'example.com'", "sites", "[[sites]]"),
    ] {
        let error = Config::parse(input).unwrap_err();
        let message = error.message();
        assert!(
            message.contains(key) && message.contains(advice),
            "{input}: {error}"
        );
        for word in ["invalid type", "i64", "path string", "\n"] {
            assert!(!message.contains(word), "{input}: {error}");
        }
    }
}

#[test]
fn a_key_named_like_the_parsers_datetime_field_is_still_unknown() {
    let input = "server = { '$__toml_private_datetime' = 1 }";
    let error = Config::parse(input).unwrap_err();
    assert_eq!(
        error.message(),
        toml::from_str::<Config>(input).unwrap_err().message()
    );
}
