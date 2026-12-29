//! Access settings and the location of mistakes.

use pitu_config::{Config, Location};

const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";

#[test]
fn access_round_trips_without_expanding_names_or_adding_defaults() {
    let text = format!(
        "[networks]\noffice = ['192.0.2.0/24']\n{SITE}
        [sites.access]
        allow = ['office', '2001:db8::1']
        deny = ['192.0.2.1']
        [[sites.paths]]
        prefix = '/admin'
        port = 8002
        access = {{ deny = ['::/0'] }}
        [[sites.paths]]
        exact = '/admin/up'
        public = true
        limits.body_mib = 1"
    );
    let config = Config::parse(&text).unwrap();
    let printed = toml::to_string(&config).unwrap();
    assert_eq!(printed.matches("office").count(), 2);
    assert_eq!(Config::parse(&printed).unwrap(), config);
}

#[test]
fn access_errors_point_to_the_setting_or_list_entry() {
    for (bad, line, column, message) in [
        ("access.allow = []", 4, 16, "allow"),
        ("access.deny = ['192.0.2.1', 'missing']", 4, 29, "networks"),
        ("access.allow = ['192.0.2.1/24']", 4, 17, "192.0.2.0/24"),
        ("access.deny = ['::ffff:192.0.2.0/120']", 4, 16, "IPv4"),
        (
            "[[sites.paths]]\nprefix = '/'\naccess.allow = ['missing']",
            6,
            17,
            "networks",
        ),
        (
            "[[sites.paths]]\nprefix = '/'\npublic = true",
            6,
            10,
            "exact",
        ),
        (
            "[[sites.paths]]\nexact = '/'\npublic = true\naccess.allow = ['::/0']",
            6,
            10,
            "access",
        ),
        (
            "[[sites.paths]]\nexact = '/'\npublic = false",
            6,
            10,
            "true",
        ),
        (
            "[[sites.paths]]\nexact = '/'\npublic = '/private'",
            6,
            10,
            "true",
        ),
        ("access.allow = [false]", 4, 17, "allow"),
    ] {
        let error = Config::parse(&format!("{SITE}{bad}")).unwrap_err();
        assert!(error.message().contains(message), "{bad}: {error}");
        assert_eq!(
            error.location(),
            Some(Location { line, column }),
            "{bad}: {error}"
        );
    }
}

#[test]
fn users_are_still_unknown() {
    for bad in [
        "users = []",
        "[[sites.users]]",
        "access.users = []",
        "[[sites.paths]]\nexact = '/'\naccess.users = []",
    ] {
        let error = Config::parse(&format!("{SITE}{bad}")).unwrap_err();
        assert!(error.message().contains("unknown field `users`"), "{error}");
    }
}

#[test]
fn unknown_clients_never_pass_an_allow_even_for_every_address() {
    let config = Config::parse(&format!("{SITE}access.allow = ['0.0.0.0/0', '::/0']")).unwrap();
    let access = config.sites[0].access.as_ref().unwrap();
    for ip in ["0.0.0.0", "::", "::ffff:0.0.0.0"] {
        assert!(!access.permits(&config, ip.parse().unwrap()));
    }
}

#[test]
fn a_rule_refuses_the_name_of_a_list_that_reads_like_an_address() {
    for name in [
        "192.0.2.1/32",
        "192.0.2.1/24",
        "::ffff:192.0.2.1",
        "192.0.2.300",
        "10",
    ] {
        let text =
            format!("[networks]\n'{name}' = ['203.0.113.2']\n{SITE}access.deny = ['{name}']");
        let error = Config::parse(&text).unwrap_err();
        assert!(error.message().contains("Rename the list"), "{error}");
    }
}

#[test]
fn deny_checks_even_unspecified_addresses_before_allow() {
    let config = Config::parse(&format!("{SITE}access.deny = ['0.0.0.0/0', '::/0']")).unwrap();
    let access = config.sites[0].access.as_ref().unwrap();
    for ip in [
        "0.0.0.0",
        "::",
        "::ffff:0.0.0.0",
        "192.0.2.1",
        "2001:db8::1",
    ] {
        assert!(!access.permits(&config, ip.parse().unwrap()), "{ip}");
    }
}
