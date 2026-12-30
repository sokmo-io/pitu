//! Misspellings stay errors, even when the correction is clear.

use pitu_config::{Config, Location};

fn suggestion(input: &str, wrong: &str, right: &str) {
    let error = Config::parse(input).unwrap_err();
    assert_eq!(
        error.message(),
        format!("`{wrong}` is no setting. Did you mean `{right}`?"),
        "{input}"
    );
}

#[test]
fn one_letter_in_each_table() {
    let site = "[[sites]]\n";
    let path = "[[sites]]\n[[sites.paths]]\n";
    for (parent, table, key) in [
        ("", "", "sites"),
        ("", "[server]", "header_seconds"),
        ("", "[acme]", "email"),
        (site, "", "host"),
        (site, "[sites.php]", "socket"),
        (site, "[sites.trusted_proxies]", "header"),
        (site, "[sites.limits]", "body_mib"),
        (site, "[sites.access]", "allow"),
        (site, "[sites.rate]", "requests"),
        (site, "[sites.maintenance]", "page"),
        (site, "[sites.response]", "compress"),
        (path, "", "prefix"),
        (path, "[sites.paths.access]", "allow"),
        (path, "[sites.paths.rate]", "requests"),
        (path, "[sites.paths.limits]", "body_mib"),
    ] {
        let (first, rest) = key.split_at(1);
        let (second, tail) = rest.split_at(1);
        for wrong in [
            rest.to_owned(),
            format!("{first}{first}{rest}"),
            format!("{second}{first}{tail}"),
            format!("z{rest}"),
        ] {
            let input = format!("{parent}{table}\n{wrong} = 'hidden'");
            suggestion(&input, &wrong, key);
        }
    }
}

#[test]
fn spelling_in_headers_dotted_and_inline_keys() {
    for (input, wrong, right) in [
        ("[[site]]", "site", "sites"),
        ("[[sites]]\n[[sites.path]]", "path", "paths"),
        (
            "[[sites]]\ntrusted_proxy = {}",
            "trusted_proxy",
            "trusted_proxies",
        ),
        ("[acme]\ndirectories = []", "directories", "directory"),
        ("[[sites]]\nalias = []", "alias", "aliases"),
        ("[[sites]]\nphp.process = 1", "process", "processes"),
        (
            "server.max-connections = 1",
            "max-connections",
            "max_connections",
        ),
        ("[server]\nHTTPS = []", "HTTPS", "https"),
        (
            "[server]\nmaxConnectionsPerIp = 1",
            "maxConnectionsPerIp",
            "max_connections_per_ip",
        ),
        ("[[sites]]\nID = 'hidden'", "ID", "id"),
        (
            "[[sites]]\nresponse = { hsts_second = 1 }",
            "hsts_second",
            "hsts_seconds",
        ),
    ] {
        suggestion(input, wrong, right);
    }
}

#[test]
fn misplaced_keys_name_all_their_tables() {
    for (table, key, where_to) in [
        ("[[sites]]", "hsts_seconds", "`[sites.response]`"),
        ("[server]", "email", "`[acme]`"),
        ("[[sites]]", "http", "`[server]`"),
        ("[server]", "host", "`[[sites]]`"),
        ("[[sites]]", "exact", "`[[sites.paths]]`"),
        ("[server]", "storage", "`[acme]` or `[[sites]]`"),
        (
            "[[sites]]",
            "allow",
            "`[sites.access]` or `[sites.paths.access]`",
        ),
        (
            "[[sites]]",
            "body_mib",
            "`[sites.limits]` or `[sites.paths.limits]`",
        ),
        ("[server]", "port", "`[[sites]]` or `[[sites.paths]]`"),
    ] {
        let input = format!("{table}\n  {key}='hidden'");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(error.location(), Some(Location { line: 2, column: 3 }));
        assert_eq!(
            error.message(),
            format!("`{key}` is no setting here. It belongs directly below {where_to}.")
        );
    }
}

#[test]
fn a_table_inside_another_one_gets_its_own_line() {
    for (input, key, header) in [
        ("[server.acme]", "acme", "[acme]"),
        ("[server]\nserver = 1", "server", "[server]"),
        ("[server.networks]", "networks", "[networks]"),
        ("[[server.sites]]", "sites", "[[sites]]"),
        ("[[sites]]\n[sites.server]", "server", "[server]"),
    ] {
        assert_eq!(
            Config::parse(input).unwrap_err().message(),
            format!("`{key}` is no setting here. Write it as `{header}`.")
        );
    }
}

/// A key can be a path or an address that stands in the wrong place. Only the terminal shows it.
#[test]
fn a_report_repeats_only_a_key_that_looks_like_a_setting() {
    for (key, is_plain) in [
        ("hots", true),
        ("max-connections", true),
        ("unrelated", true),
        ("'203.0.113.4'", false),
        ("'/home/customer/upload'", false),
        ("'shop.example.com'", false),
        ("''", false),
        (r#""ho\nst""#, false),
    ] {
        let error = Config::parse(&format!("[server]\n{key} = 'hidden'")).unwrap_err();
        let shared = error.unknown_key_message();
        assert_eq!(shared, is_plain.then_some(error.message()), "{key}");
        assert!(error.message().contains(key.trim_matches('\'')) || key.starts_with('"'));
    }
}

#[test]
fn a_suggestion_escapes_the_key_too() {
    for (key, shown) in [(r"ho\nst", r"ho\nst"), (r"ho\u001bst", r"ho\u{1b}st")] {
        suggestion(&format!("[[sites]]\n\"{key}\" = 'hidden'"), shown, "host");
    }
}

#[test]
fn no_guess_for_a_tie_a_short_key_or_a_distant_name() {
    for key in ["post", "ip", "i", "it", "listen", "unrelated"] {
        let input = format!("[[sites]]\n{key}='hidden'");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(
            error.message(),
            toml::from_str::<Config>(&input).unwrap_err().message()
        );
    }
}

#[test]
fn unknown_names_are_bounded_escaped_and_never_include_the_value() {
    for key in [
        r"bad\r\n\u001b\u0085\u202ekey",
        r"bad`, expected one of `forged",
        r"bad\\key",
        &"a".repeat(100_000),
        &"界".repeat(100_000),
    ] {
        let input = format!("server = {{ \"{key}\" = 'hidden' }}");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(
            error.location(),
            Some(Location {
                line: 1,
                column: 12
            })
        );
        let message = error.message();
        assert!(message.len() < 512, "{}", message.len());
        let other = input.replace("'hidden'", "{ other = 1 }");
        assert_eq!(error, Config::parse(&other).unwrap_err());
        assert!(message.contains("expected one of `http`"));
        assert!(!message.contains(char::is_control));
        assert!(!message.contains('\u{202e}') && !message.contains("hidden"));
        if key.starts_with("bad") {
            assert!(
                message.contains("bad\\") && !message.contains("of `forged"),
                "{message}"
            );
        }
    }
}

#[test]
fn parser_wording_for_unknown_fields() {
    for (input, expected) in [
        (
            "site = 1",
            "unknown field `site`, expected one of `server`, `acme`, `networks`, `sites`",
        ),
        (
            "[[sites]]\naccess.foo = 1",
            "unknown field `foo`, expected `deny` or `allow`",
        ),
    ] {
        assert_eq!(
            toml::from_str::<Config>(input).unwrap_err().message(),
            expected
        );
    }
}
