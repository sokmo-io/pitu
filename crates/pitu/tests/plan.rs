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

fn json_plan(current: &Path, next: &Path, code: i32) -> serde_json::Value {
    let output = run("plan", &[current, next, Path::new("--json")]);
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(
        report["restart_required"],
        report["restart_reason"].is_string()
    );
    assert_eq!(report["refused"], report["refusal_reason"].is_string());
    assert_eq!(
        report["reloadable"],
        code == 0 && report["restart_required"] == false && report["refused"] == false
    );
    report
}

#[test]
fn json_has_one_versioned_plan_for_names_sites_and_limits() {
    use serde_json::json;

    let current = file(
        "json-current",
        &format!("{SHOP}aliases = ['WWW.example.com']\n"),
    );
    let next = file(
        "json-next",
        &format!(
            "[server]\nheader_seconds = 15\n{}redirect_from = ['www.example.com']\nlimits.body_mib = 8\n",
            SHOP.replace("8001", "8101")
        ),
    );
    let mut expected = json!({
        "version": 1, "reloadable": true, "restart_required": false, "restart_reason": null,
        "refused": false, "refusal_reason": null, "current_error": null, "changes": []
    });
    assert_eq!(json_plan(&current, &current, 0), expected);
    expected["changes"] = json!([
        {"kind":"server","field":"header_seconds","before":10,"after":15},
        {"kind":"name","name":"www.example.com",
         "before":{"site":"shop","redirect":null},
         "after":{"site":"shop","redirect":"shop.example.com"}},
        {"kind":"site","site":"shop","before":8001,"after":8101,
         "settings":[{"field":"body_mib","before":64,"after":8}]}
    ]);
    assert_eq!(json_plan(&current, &next, 0), expected);
}

#[test]
fn json_distinguishes_a_restart_from_a_port_refusal_and_keeps_both_reasons() {
    let current = file(
        "json-open",
        &format!("[server]\nhttps = ['[::]:8443']\n{SHOP}"),
    );
    for (port, refused) in [("8001", false), ("8443", true)] {
        let next = file("json-port", &SHOP.replace("8001", port));
        let report = json_plan(&current, &next, 0);
        assert_eq!(report["restart_required"], true);
        assert_eq!(report["refused"], refused);
        let text = plan(&current, &next);
        let mut lines = text.lines();
        if refused {
            assert_eq!(report["refusal_reason"], lines.next().unwrap());
        }
        assert_eq!(report["restart_reason"], lines.next().unwrap());
        assert_eq!(
            report["changes"][0],
            serde_json::json!({
                "kind":"address","scheme":"https","before":"[::]:8443","after":null
            })
        );
        assert_eq!(
            report["changes"][2],
            serde_json::json!({
                "kind":"server","field":"redirect_port","before":8443,"after":443
            })
        );
    }
}

#[test]
fn json_reports_private_changes_without_the_values() {
    let current = file("json-basic", SHOP);
    let next = file(
        "json-private",
        "[server]\napplication_client = 'hyper'\nvisitor_engine = 'pitu-http'\nmax_connections = 500\n\
         [networks]\nprivate = ['192.0.2.1']\n\
         [acme]\nemail = 'private@example.com'\ndirectory = 'https://example.com/private'\n\
         directory_ca = '/private/ca'\nprofile = 'private'\nstorage = '/private/certs'\n\
         [[sites]]\nid = 'shop'\nhost = 'shop.example.com'\npublic = '/private/public'\n\
         storage = '/private/storage'\nphp = { socket = '/private/php.sock', processes = 4 }\n\
         trusted_proxies = { from = ['private'], header = 'x-forwarded-for' }\n",
    );
    for (before, after) in [(&current, &next), (&next, &current)] {
        let report = json_plan(before, after, 0);
        let text = report.to_string();
        for private in ["private", "192.0.2.1", "@", "/"] {
            assert!(!text.contains(private), "{text}");
        }
        let plain = plan(before, after);
        for field in [
            "directory",
            "directory_ca",
            "email",
            "profile",
            "storage",
            "public",
            "trusted_proxies",
            "php.socket",
            "php.processes",
            "networks",
            "max_connections",
            "application_client",
            "visitor_engine",
        ] {
            assert!(
                text.contains(&format!("\"{field}\"")) && plain.contains(field),
                "{field}"
            );
        }
        assert!(text.contains("php-fpm") && text.contains("pitu-http"));
        let changes = report["changes"].as_array().unwrap();
        let storage = |entry: &&serde_json::Value| entry["field"] == "storage";
        // Both sides have a certificate folder, one of them by default.
        let acme = changes.iter().filter(|c| c["kind"] == "acme").find(storage);
        assert_eq!(acme.unwrap()["before"], true);
        assert_eq!(acme.unwrap()["after"], true);
        let shop = changes.iter().find(|c| c["kind"] == "site").unwrap();
        let folder = shop["settings"].as_array().unwrap().iter().find(storage);
        let added = before == &current;
        assert_eq!(folder.unwrap()["before"], !added);
        assert_eq!(folder.unwrap()["after"], added);
    }
}

#[test]
fn json_file_errors_never_echo_paths_or_invalid_input() {
    let good = file("json-good", SHOP);
    let missing = good.with_file_name("plan-private-missing.toml");
    for bad in [
        "private = 'value'".to_owned(),
        format!("{SHOP}aliases = ['private/example.com']"),
        format!("{SHOP}\"private\\rkey\" = 1"),
        format!("{SHOP}{} = 1", "private".repeat(10000)),
    ] {
        let invalid = file("json-private-invalid", &bad);
        for path in [&invalid, &missing] {
            for (current, next) in [(path, &good), (&good, path)] {
                let report = json_plan(current, next, 1);
                assert!(!report.to_string().contains("private"));
                assert_eq!(report["current_error"].is_string(), current == path);
                assert_eq!(report["refused"], next == path);
                assert_eq!(report["restart_required"], false);
                assert_eq!(report["changes"], serde_json::json!([]));
                let reason = if current == path {
                    "current_error"
                } else {
                    "refusal_reason"
                };
                let message = report[reason].as_str().unwrap();
                assert!(message.contains(if path == &missing { "read" } else { "invalid" }));
            }
        }
    }
}

#[test]
fn json_needs_two_files_and_no_other_options() {
    for args in [
        &["a", "--json"][..],
        &["a", "b", "--json", "--json"],
        &["a", "b", "--json", "--serve"],
        &["--json", "--json", "b"],
        &["a", "b", "--json=1"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .arg("plan")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(output.stdout, b"");
    }
    assert!(
        String::from_utf8(run("--help", &[]).stdout)
            .unwrap()
            .contains("--json")
    );
}

#[test]
fn json_uses_null_for_absent_sites_names_and_settings() {
    use serde_json::json;
    let one = file("json-one", SHOP);
    let two = file(
        "json-two",
        &format!(
            "{SHOP}[[sites]]\nhost = 'blog.example.com'\n\
        port = 8002\nlimits.response_seconds = 42\npublic = '/private/blog'\n"
        ),
    );
    let mut changes = json!([
        {"kind":"name","name":"blog.example.com","before":null,
         "after":{"site":"blog.example.com","redirect":null}},
        {"kind":"site","site":"blog.example.com","before":null,"after":8002,"settings":[
            {"field":"response_seconds","before":null,"after":42},
            {"field":"public","before":null,"after":true}
        ]}
    ]);
    assert_eq!(json_plan(&one, &two, 0)["changes"], changes);
    for entry in changes.as_array_mut().unwrap() {
        entry["before"] = entry["after"].take();
        if let Some(settings) = entry
            .get_mut("settings")
            .and_then(serde_json::Value::as_array_mut)
        {
            for setting in settings {
                setting["before"] = setting["after"].take();
            }
        }
    }
    assert_eq!(json_plan(&two, &one, 0)["changes"], changes);
}
