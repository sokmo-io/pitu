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
    let basic = format!("[server]\nvisitor_engine = 'hyper'\n{SHOP}");
    let current = file("json-basic", &basic);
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
        let acme = ["directory", "directory_ca", "email", "profile", "storage"];
        let site = ["public", "trusted_proxies", "php.socket", "php.processes"];
        let global = [
            "networks",
            "max_connections",
            "application_client",
            "visitor_engine",
        ];
        for field in acme.into_iter().chain(site).chain(global) {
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
fn json_file_errors_never_echo_paths_or_values() {
    let good = file("json-good", SHOP);
    let missing = good.with_file_name("plan-private-missing.toml");
    for bad in [
        "unknown = 'private'".to_owned(),
        format!("{SHOP}aliases = ['private/example.com']"),
        format!("{SHOP}\"unknown\\rkey\" = 'private'"),
        format!("{SHOP}{} = 'private'", "unknown".repeat(10000)),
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
                if path == &missing {
                    assert!(message.contains("read"));
                } else if bad.contains("unknown") && !bad.contains("\\r") {
                    assert!(message.contains("unknown field `unknown"));
                    assert!(!message.contains(char::is_control) && message.len() < 512);
                } else {
                    assert!(message.contains("invalid"));
                }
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

fn ask(name: &str, config: &str, questions: &str, json: bool) -> Output {
    let next = file(&format!("{name}-next"), config);
    let questions = file(&format!("{name}-questions"), questions);
    let mut args = vec![next.as_path(), Path::new("--questions"), &questions];
    if json {
        args.push(Path::new("--json"));
    }
    run("plan", &args)
}

const QUESTIONS: &str = "
[[question]]
url = 'https://SHOP.example.com:8443/checkout'
site = 'shop'
[[question]]
url = 'https://www.example.com:8443/a%20b'
redirect = 'https://shop.example.com:8443/a%20b'
[[question]]
url = 'http://nobody.example.com/'
refused = true
[[question]]
url = 'http://alias.example.com/up'
site = 'other.example.com'
";

#[test]
fn questions_check_every_route_even_after_a_wrong_answer() {
    let config = format!(
        "{SHOP}redirect_from = ['www.example.com']\n\
         [[sites]]\nhost = 'Other.example.com'\naliases = ['alias.example.com']\nport = 8002\n"
    );
    for (expected, code) in [("shop", 0), ("other", 1)] {
        let input = QUESTIONS.replace("site = 'shop'", &format!("site = '{expected}'"));
        let output = ask("routes", &config, &input, false);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(output.stderr, b"");
        let text = String::from_utf8(output.stdout).unwrap();
        let output = ask("routes", &config, &input, true);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(output.stderr, b"");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let answers = report["questions"].as_array().unwrap();
        assert_eq!(answers.len(), 4);
        assert_eq!(text.lines().count(), answers.len());
        for (line, row) in text.lines().zip(answers) {
            assert!(line.contains(row["url"].as_str().unwrap()), "{line}");
            assert_eq!(row["matches"], row["expected"] == row["actual"]);
        }
        assert_eq!(answers[0]["expected"]["site"], expected);
        assert_eq!(answers[0]["actual"]["site"], "shop");
        assert!(text.contains("site shop"));
        if code == 1 {
            assert!(text.contains("expected site other"), "{text}");
        }
        let target = "https://shop.example.com:8443/a%20b";
        assert_eq!(answers[1]["actual"]["redirect"], target);
        assert!(text.contains(target));
        assert_eq!(answers[2]["actual"], "refused");
        assert!(text.contains("refused"));
        assert_eq!(answers[3]["actual"]["site"], "other.example.com");
        assert!(text.contains("site other.example.com"));
    }
}

#[test]
fn questions_count_the_whole_http1_head_in_bytes() {
    let host = "SHOP.example.com.:00443";
    let head = format!("GET /cart?q= HTTP/1.1\r\nHost: {host}\r\n\r\n");
    let query = "a".repeat(8 * 1024 - head.len());
    let url = format!("https://{host}/cart?q={query}");
    let input = format!(
        "[[question]]\nurl = '{url}'\nsite = 'shop'\n\
         [[question]]\nurl = '{url}b'\nrefused = true\n\
         [[question]]\nurl = '{url}{query}'\nrefused = true\n"
    );
    let config = format!("[server]\nheader_kib = 8\n{SHOP}");
    let output = ask("head", &config, &input, false);
    assert!(output.status.success());
    let output = ask(
        "head",
        SHOP,
        &input.replace("refused = true", "site = 'shop'"),
        false,
    );
    assert!(output.status.success());
}

#[test]
fn questions_require_a_possible_certificate_name_only_for_https() {
    let config = format!("{SHOP}aliases = ['shop.123']\nredirect_from = ['www.123']\n");
    let input = "
        [[question]]
        url = 'http://shop.123/'
        site = 'shop'
        [[question]]
        url = 'https://shop.123/'
        refused = true
        [[question]]
        url = 'https://www.123/'
        refused = true
    ";
    let output = ask("certificate-name", &config, input, false);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn questions_accept_utf8_paths_even_when_the_server_cannot_redirect_them() {
    let config = format!("{SHOP}redirect_from = ['www.example.com']\n");
    let input = "
        [[question]]
        url = 'https://shop.example.com/café'
        site = 'shop'
        [[question]]
        url = 'http://www.example.com/café?q=茶'
        refused = true
    ";
    let output = ask("utf8", &config, input, false);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn questions_limit_the_target_without_the_scheme_or_authority() {
    let config = format!("[server]\nheader_kib = 128\n{SHOP}redirect_from = ['www.example.com']\n");
    let query = "a".repeat(pitu_http::request::MOST_TARGET - "/?q=".len());
    let url = format!("http://www.example.com/?q={query}");
    let input =
        format!("[[question]]\nurl = '{url}'\nredirect = 'http://shop.example.com/?q={query}'\n");
    assert!(ask("target", &config, &input, false).status.success());
    let invalid = format!("[[question]]\nurl = '{url}b'\nrefused = true\n");
    let output = ask("target", &config, &invalid, false);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
}

#[test]
fn example_questions_use_the_default_ports() {
    let config = include_str!("../../../examples/pitu.toml");
    let input = include_str!("../../../examples/questions.toml");
    assert!(include_str!("../../../docs/configuration.md").contains(input));
    let output = ask("examples", config, input, true);
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for row in report["questions"].as_array().unwrap() {
        let url: http::Uri = row["url"].as_str().unwrap().parse().unwrap();
        assert_eq!(url.port(), None, "{url}");
    }
}

#[test]
fn questions_reject_bad_entries_without_showing_values() {
    for (url, answer, problem) in [
        ("http://example.com/private", "typo = 'private'", "unknown"),
        ("http://example.com/private", "", "exactly one"),
        ("http://example.com/private", "refused = false", "true"),
        (
            "http://example.com/private",
            "site = 'a'\nrefused = true",
            "exactly one",
        ),
        ("http://example.com/private", "site = 5", "site"),
        (
            "http://example.com/private",
            "redirect = 'private'",
            "redirect",
        ),
        ("http://private@example.com/", "refused = true", "url"),
        ("https://café.example.com/private", "refused = true", "url"),
        ("https://example.com/café#private", "refused = true", "url"),
        ("http://example.com:0/private", "refused = true", "url"),
        ("http://example.com/#private", "refused = true", "url"),
        ("file:///private", "refused = true", "url"),
        ("https://private", "refused = true", "url"),
    ] {
        let input = format!("{QUESTIONS}[[question]]\nurl = '{url}'\n{answer}\n");
        for json in [false, true] {
            let output = ask("invalid-entry", SHOP, &input, json);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let message = if json {
                assert_eq!(output.stderr, b"");
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["questions"], serde_json::json!([]));
                assert!(!report.to_string().contains("private"));
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert_eq!(output.stdout, b"");
                String::from_utf8(output.stderr).unwrap()
            };
            assert!(message.contains("question 5"), "{message}");
            assert!(message.contains(problem), "{message}");
            assert!(!message.contains("private"));
        }
    }
}

#[test]
fn questions_cannot_enable_wildcards_or_path_rules_the_server_rejects() {
    for setting in [
        "aliases = ['*.example.com']",
        "[[sites.paths]]\nprefix = '/checkout'\nport = 0",
    ] {
        let config = format!("{SHOP}{setting}\n");
        assert!(Config::parse(&config).is_err());
        let output = ask("unsupported", &config, QUESTIONS, true);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["questions"], serde_json::json!([]));
        assert!(report["error"].as_str().unwrap().contains("configuration"));
    }
}

#[test]
fn questions_never_turn_malformed_input_into_a_matching_refusal() {
    let long = "a".repeat(100_000);
    for invalid in [
        String::new(),
        "private = 1".to_owned(),
        "question = []".to_owned(),
        "[[question]]\nrefused = true".to_owned(),
        format!("[[question]]\nurl = 'http://example.com/{long}'\nrefused = true"),
        "[[question]]\nurl = 'http://example.com/private'\nrefused = true\nrefused = true"
            .to_owned(),
    ] {
        let output = ask("malformed", SHOP, &invalid, false);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(output.stdout, b"");
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(!text.contains("private") && text.len() < 200);
    }
}

#[test]
fn questions_need_one_config_and_one_questions_file() {
    for args in [
        &["a", "--questions"][..],
        &["a", "--questions", "--json"],
        &["a", "b", "--questions", "c"],
        &["a", "--questions", "c", "--json", "--json"],
    ] {
        let paths: Vec<_> = args.iter().map(Path::new).collect();
        let output = run("plan", &paths);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, b"");
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("--questions")
        );
    }
}

#[test]
fn questions_cannot_change_the_route_by_changing_the_expectation() {
    let mut input = String::new();
    for name in ["shop.example.com", "www.example.com", "unknown.example.com"] {
        for answer in [
            "site = 'shop'",
            "redirect = 'http://shop.example.com/up'",
            "refused = true",
        ] {
            input.push_str("[[question]]\nurl = 'http://");
            input.push_str(name);
            input.push_str("/up'\n");
            input.push_str(answer);
            input.push('\n');
        }
    }
    let config = format!("{SHOP}redirect_from = ['www.example.com']\n");
    let output = ask("all-expectations", &config, &input, true);
    assert_eq!(output.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = report["questions"].as_array().unwrap();
    assert_eq!(rows.len(), 9);
    for group in rows.chunks(3) {
        assert!(group.iter().all(|row| row["actual"] == group[0]["actual"]));
        assert_eq!(group.iter().filter(|row| row["matches"] == true).count(), 1);
    }
}

#[test]
fn path_rules_are_private_and_order_does_not_matter() {
    let a = "[[sites.paths]]\nprefix = '/private'\nblock = true\n";
    let b = "[[sites.paths]]\nexact = '/hidden'\nblock = true\n";
    let empty = file("no-paths", SHOP);
    let one = file("one-path", &format!("{SHOP}{a}"));
    let both = file("both-paths", &format!("{SHOP}{a}{b}"));
    let reversed = file("paths-reversed", &format!("{SHOP}{b}{a}"));
    for (old, new, before, after) in [
        (&empty, &one, false, true),
        (&one, &both, true, true),
        (&both, &empty, true, false),
    ] {
        let text = plan(old, new);
        assert!(text.contains("paths changed."), "{text}");
        assert!(!text.contains("/private") && !text.contains("/hidden"));
        let json = json_plan(old, new, 0);
        assert_eq!(
            json["changes"][0]["settings"],
            serde_json::json!([
                {"field":"paths", "before":before, "after":after}
            ])
        );
    }
    assert_eq!(
        json_plan(&both, &reversed, 0)["changes"],
        serde_json::json!([])
    );
}

#[test]
fn path_questions_use_the_same_refusal_as_the_server() {
    let config = format!("{SHOP}[[sites.paths]]\nprefix = '/checkout'\nblock = true");
    let questions = "
[[question]]
url = 'https://shop.example.com/check%6Fut%2forders'
refused = true
[[question]]
url = 'https://shop.example.com/a/%2e'
refused = true
[[question]]
url = 'https://shop.example.com/checkout2?next=/checkout'
site = 'shop'
";
    for json in [false, true] {
        let output = ask("paths", &config, questions, json);
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn path_ports_and_limits_change_the_plan_but_keep_the_site_id() {
    let config = |port, size| {
        format!(
            "{SHOP}[[sites.paths]]\nprefix = '/private'\nport = {port}\nlimits.body_mib = {size}\n"
        )
    };
    let old = file("path-routes-old", &config(8080, 1));
    for next in [config(8081, 1), config(8080, 2)] {
        let new = file("path-routes-new", &next);
        let text = plan(&old, &new);
        assert!(
            text.contains("paths changed.") && !text.contains("private"),
            "{text}"
        );
        assert_eq!(
            json_plan(&old, &new, 0)["changes"][0]["settings"],
            serde_json::json!([{"field":"paths","before":true,"after":true}])
        );
        for json in [false, true] {
            let output = ask(
                "path-routes",
                &next,
                "[[question]]\nurl = 'https://shop.example.com/pr%69vate/a'\nsite = 'shop'",
                json,
            );
            assert!(output.status.success(), "{output:?}");
        }
    }
}

#[test]
fn path_port_conflicts_with_a_current_listener_refuse_the_reload_and_the_plan() {
    let current = file(
        "path-open",
        &format!("[server]\nhttps = ['[::]:8443']\n{SHOP}"),
    );
    let next = file(
        "path-conflict",
        &format!("{SHOP}[[sites.paths]]\nexact = '/private'\nport = 8443"),
    );
    let config = Config::load(&current).unwrap();
    let open = [&config.server.http[..], &config.server.https].concat();
    let live = Live::new(config).unwrap().with_open_addresses(open);
    let error = live.reload(&next).unwrap_err().to_string();
    let text = plan(&current, &next);
    let reason = text.lines().next().unwrap();
    assert!(
        reason.contains("cannot use port 8443") && error.ends_with(reason),
        "{text} {error}"
    );
    assert!(!text.contains("/private"));
    let report = json_plan(&current, &next, 0);
    assert_eq!(report["refused"], true);
    assert_eq!(report["refusal_reason"], reason);
}

#[path = "plan/access.rs"]
mod access;

#[path = "plan/response.rs"]
mod response;

#[path = "plan/maintenance.rs"]
mod maintenance;
#[path = "plan/rate.rs"]
mod rate;
