//! Compare the command's preview with reloads that need no listeners.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use pitu::config::Config;
use pitu::live::Live;
use pitu::routing::Route;

const SHOP: &str = "[[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 8001\n";

fn file(name: &str, text: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("plan-{name}.toml"));
    fs::write(&path, text).unwrap();
    path
}

fn run(command: &str, paths: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pitu"))
        .arg(command)
        .args(paths)
        .output()
        .unwrap()
}

fn plan(current: &Path, next: &Path) -> String {
    let output = run("plan", &[current, next]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn names_and_limits_follow_the_reloaded_sites() {
    let current = file(
        "before",
        &format!(
            "{SHOP}aliases = ['WWW.example.com']\n\
        redirect_from = ['old.example.com', 'go.example.com']\n\
        [[sites]]\nhost = 'gone.example.com'\nport = 8002\n"
        ),
    );
    let next = file(
        "after",
        "[server]\nheader_seconds = 15\n\
        [[sites]]\nid = 'shop'\nhost = 'store.example.com'\nport = 8101\n\
        aliases = ['old.example.com']\nredirect_from = ['www.example.com', 'go.example.com']\n\
        limits = { body_mib = 8 }\n\
        [[sites]]\nhost = 'new.example.com'\nport = 8003\n",
    );
    let text = plan(&current, &next);
    let live = Live::new(Config::load(&current).unwrap()).unwrap();
    live.reload(&next).unwrap();
    let after = live.current();
    for change in [
        "Removed site gone.example.com on port 8002",
        "Added site new.example.com on port 8003",
        "Site shop changed",
        "port changes from 8001 to 8101",
        "body_mib changes from 64 to 8",
        "header_seconds changes from 10 to 15",
        "Added name store.example.com",
        "Removed name shop.example.com",
        "Removed name gone.example.com",
        "Added name new.example.com",
        "www.example.com now redirects to store.example.com",
        "old.example.com now serves site shop",
        "go.example.com now redirects to store.example.com",
    ] {
        assert!(text.contains(change), "{change} missing in {text}");
    }
    assert!(!text.contains("Restart"));
    assert_eq!(after.server().header_seconds, 15);
    for name in ["www.example.com", "go.example.com"] {
        let Some(Route::Redirect(site)) = after.resolve(name) else {
            panic!("{name}")
        };
        assert_eq!(site.host, "store.example.com");
    }
    let Some(Route::Proxy(site)) = after.resolve("old.example.com") else {
        panic!()
    };
    assert_eq!(site.id(), "shop");
    assert_eq!(site.port, Some(8101));
    assert_eq!(site.limits.body_mib, 8);
    assert!(after.resolve("gone.example.com").is_none());
}

#[test]
fn restart_advice_agrees_with_reload_even_when_addresses_change_order() {
    let current = file(
        "listeners",
        &format!("[server]\nhttps = ['[::]:8443', '[::]:9443']\n{SHOP}"),
    );
    for (listeners, expected) in [
        (
            "https = ['[::]:9443', '[::]:8443']",
            "HTTPS redirect port changes from 8443 to 9443",
        ),
        ("https = ['[::]:443']", "[::]:443"),
        (
            "http = ['[::]:8080']\nhttps = ['[::]:8443', '[::]:9443']",
            "[::]:8080",
        ),
        ("http = ['[::]:8080']\nhttps = ['[::]:7443']", "[::]:7443"),
    ] {
        let next = file("ports", &format!("[server]\n{listeners}\n{SHOP}"));
        let text = plan(&current, &next);
        let live = Live::new(Config::load(&current).unwrap()).unwrap();
        let reload = live.reload(&next);
        assert_eq!(text.contains("Restart Pitu"), reload.is_err(), "{text}");
        if let Err(error) = reload {
            assert!(
                error.to_string().ends_with(text.lines().next().unwrap()),
                "{error} {text}"
            );
        }
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn reload_checks_the_application_port_before_a_change_of_listeners() {
    let current = file("open", &format!("[server]\nhttps = ['[::]:8443']\n{SHOP}"));
    let next = file("conflict", &SHOP.replace("8001", "8443"));
    let config = Config::load(&current).unwrap();
    let open = [&config.server.http[..], &config.server.https].concat();
    let live = Live::new(config).unwrap().with_open_addresses(open);
    let error = live.reload(&next).unwrap_err().to_string();
    let text = plan(&current, &next);
    assert!(error.contains("cannot use port 8443"), "{error}");
    assert!(
        error.ends_with(text.lines().next().unwrap()),
        "{error} {text}"
    );
    // A repaired port alone would still not let the reload through.
    assert!(text.contains("Restart Pitu"), "{text}");
}

#[test]
fn the_default_number_of_connections_is_only_an_upper_limit() {
    let default = file("default", SHOP);
    let fixed = file(
        "fixed",
        &format!("[server]\nmax_connections = 1800\n{SHOP}"),
    );
    assert_eq!(
        plan(&fixed, &default),
        "[server] max_connections changes from 1800 to the default (at most 10000).\n"
    );
    assert_eq!(
        plan(&default, &fixed),
        "[server] max_connections changes from the default (at most 10000) to 1800.\n"
    );
}

#[test]
fn the_order_of_addresses_and_proxy_names_does_not_matter() {
    let proxies = |addresses: &str, names: &str| {
        format!(
            "[networks]\nfront = [{addresses}]\nedge = ['203.0.113.0/24']\n\
             {SHOP}trusted_proxies = {{ from = [{names}], header = 'x-forwarded-for' }}\n"
        )
    };
    let before = proxies("'192.0.2.1', '192.0.2.2'", "'front', 'edge'");
    let after = proxies("'192.0.2.2', '192.0.2.1'", "'edge', 'front'");
    assert_eq!(
        plan(
            &file("proxies", &before),
            &file("reordered-proxies", &after)
        ),
        "No changes.\n"
    );
}

#[test]
fn a_trailing_slash_changes_a_path() {
    let paths = |end: &str| {
        format!(
            "[acme]\ndirectory_ca = '/ca{end}'\nstorage = '/certs{end}'\n\
             [[sites]]\nhost = 'example.com'\npublic = '/public{end}'\nstorage = '/uploads{end}'\n\
             php.socket = '/php.sock{end}'\n"
        )
    };
    let text = plan(&file("paths", &paths("")), &file("slashes", &paths("/")));
    assert_eq!(
        text,
        "[acme] directory_ca changed.\n[acme] storage changed.\n\
        Site example.com changed.\n  php.socket changed.\n  public changed.\n  storage changed.\n"
    );
}

#[test]
fn equivalent_files_have_no_changes() {
    let second = "[[sites]]\nhost = 'Other.example.com'\nport = 8002\n";
    let current = file(
        "same",
        &format!(
            "[server]\nhttp = ['[::]:80', '[::]:8080']\n\
        https = ['[::]:443', '[::]:8443']\n{SHOP}aliases = ['a.example.com', 'b.example.com']\n{second}"
        ),
    );
    let next = file(
        "reordered",
        &format!(
            "[server]\nhttp = ['[::]:8080', '[::]:80']\n\
        https = ['[::]:8443', '[::]:443']\n{second}id = 'other.example.com'\n\
        {SHOP}aliases = ['B.example.com', 'a.example.com']\nlimits = {{ body_mib = 64 }}\n"
        ),
    );
    for other in [&current, &next] {
        assert_eq!(plan(&current, other), "No changes.\n");
    }
}

#[test]
fn certificate_settings_and_paths_are_named_but_never_shown() {
    let current = file("manual", SHOP);
    let next = file(
        "automatic",
        &format!(
            "[acme]\nemail = 'private@example.com'\n\
        directory = 'https://example.com/private'\ndirectory_ca = '/private/ca'\n\
        profile = 'private'\nstorage = '/private/certs'\n{SHOP}public = '/private/public'\n"
        ),
    );
    let changed = file(
        "changed",
        &format!("[acme]\nemail = 'other@example.com'\n{SHOP}"),
    );
    for (before, after, action) in [
        (&current, &next, "Automatic certificates enabled"),
        (&next, &current, "Automatic certificates disabled"),
        (&next, &changed, "email"),
    ] {
        let text = plan(before, after);
        for field in [
            action,
            "email",
            "directory",
            "directory_ca",
            "profile",
            "storage",
            "public",
        ] {
            assert!(text.contains(field), "{field} missing in {text}");
        }
        assert!(
            !text.contains("private") && !text.contains('@') && !text.contains('/'),
            "{text}"
        );
    }
}

#[test]
fn either_invalid_file_gives_the_check_error_without_a_partial_plan() {
    let good = file("good", SHOP);
    for bad in [
        "[[sites]]",
        "port = '1'",
        "aliases = ['SHOP.example.com']",
        r#""bad\rkey" = 1"#,
        "limits = { body_mib = 0 }",
    ] {
        let invalid = file("bad", &format!("{SHOP}{bad}\n"));
        let check = run("--check", &[&invalid]);
        assert_eq!(check.status.code(), Some(1));
        for paths in [[&invalid, &good], [&good, &invalid]] {
            let output = run("plan", &[paths[0], paths[1]]);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert_eq!(output.stdout, b"");
            assert_eq!(output.stderr, check.stderr);
        }
    }
}

#[test]
fn plan_takes_exactly_two_files() {
    for args in [
        &[][..],
        &["a"],
        &["a", "b", "c"],
        &["--check", "b"],
        &["a", ""],
        &["a", "--serve"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .arg("plan")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("pitu plan")
        );
    }
    let help = run("--help", &[]);
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("pitu plan <current> <next>")
    );
}

#[test]
fn a_name_can_move_between_sites_without_a_change_of_port() {
    let other = "[[sites]]\nhost = 'other.example.com'\nport = 8001\n";
    let alias = "aliases = ['www.example.com']\n";
    let current = file("from", &format!("{SHOP}{alias}{other}"));
    let next = file("to", &format!("{SHOP}{other}{alias}"));
    let text = plan(&current, &next);
    assert!(text.contains("Site shop changed"), "{text}");
    assert!(text.contains("Site other.example.com changed"), "{text}");
    assert!(
        text.contains("www.example.com now serves site other.example.com"),
        "{text}"
    );
    assert!(!text.contains("port"), "{text}");
}

#[test]
fn php_and_server_changes_do_not_disclose_paths_or_proxy_lists() {
    let current = file("app", SHOP);
    let next = file(
        "php",
        "[server]\nmax_connections = 500\nmax_requests_per_ip = 17\n\
        [networks]\nprivate = ['192.0.2.1']\n\
        [[sites]]\nid = 'shop'\nhost = 'SHOP.example.com'\npublic = '/private/public'\n\
        php = { socket = '/private/php.sock', processes = 4 }\n\
        trusted_proxies = { from = ['private'], header = 'x-forwarded-for' }\n",
    );
    let text = plan(&current, &next);
    for part in [
        "max_connections",
        "500",
        "max_requests_per_ip",
        "17",
        "8001",
        "PHP-FPM",
        "socket",
        "processes",
        "trusted_proxies",
        "networks",
    ] {
        assert!(text.contains(part), "{part} missing in {text}");
    }
    assert!(
        !text.contains("private") && !text.contains("192.0.2.1"),
        "{text}"
    );
}

#[test]
fn adding_or_removing_a_site_includes_its_own_limits() {
    let one = file("one", SHOP);
    let two = file(
        "two",
        &format!(
            "{SHOP}[[sites]]\nhost = 'blog.example.com'\n\
        port = 8002\nlimits = {{ response_seconds = 42 }}\npublic = '/private/blog'\n"
        ),
    );
    for text in [plan(&one, &two), plan(&two, &one)] {
        assert!(
            text.contains("response_seconds") && text.contains("42"),
            "{text}"
        );
        assert!(
            text.contains("public") && !text.contains("private"),
            "{text}"
        );
    }
}
