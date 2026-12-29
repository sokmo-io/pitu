use super::{SHOP, ask, file, json_plan, plan};
use serde_json::json;

#[test]
fn access_changes_are_visible_and_private() {
    let config = |name, network, allow, extra: &str| {
        file(
            name,
            &format!("[networks]\noffice = ['{network}']\n{SHOP}access.allow = [{allow}]\n{extra}"),
        )
    };
    let path = "[[sites.paths]]\nprefix = '/private'\naccess.deny = ['office']\n";
    let rules = format!("{path}[[sites.paths]]\nexact = '/private/up'\npublic = true");
    let old = config("restricted", "192.0.2.1", "'office', '192.0.2.2'", &rules);
    let reordered = config("same-access", "192.0.2.1", "'192.0.2.2','office'", &rules);
    assert_eq!(json_plan(&old, &reordered, 0)["changes"], json!([]));
    let wider = config("wider", "192.0.2.0/24", "'office','192.0.2.2'", &rules);
    let removed = file("without-access", SHOP);
    for (next, after, word) in [(&wider, true, "changed"), (&removed, false, "removed")] {
        let text = plan(&old, next);
        let report = json_plan(&old, next, 0);
        assert_eq!(report["reloadable"], true);
        for field in ["access", "paths.access"] {
            assert!(text.contains(&format!("\n  {field} {word}.")), "{text}");
            assert!(
                report["changes"].as_array().unwrap().last().unwrap()["settings"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"field":field,"before":true,"after":after})),
                "{report}"
            );
        }
        for private in ["/private", "office", "192.0.2."] {
            assert!(!text.contains(private) && !report.to_string().contains(private));
        }
    }
    let public = config("no-exception", "192.0.2.1", "'office','192.0.2.2'", path);
    assert!(plan(&public, &old).contains("\n  paths.public added."));
    let text = plan(&removed, &old);
    assert!(
        text.contains("\n  access added.") && text.contains("\n  paths.access added."),
        "{text}"
    );
}

#[test]
fn questions_use_the_direct_client_and_exact_exception() {
    let config = format!(
        "{SHOP}access.allow = ['203.0.113.1']\n[[sites.paths]]\nexact = '/up'\npublic = true"
    );
    let questions = "
        [[question]]
        url = 'https://shop.example.com/%75p'
        refused = true
        [[question]]
        url = 'https://shop.example.com/up'
        site = 'shop'";
    for json in [true, false] {
        let result = ask("access", &config, questions, json);
        assert!(result.status.success(), "{result:?}");
    }
}

#[test]
fn sensitive_paths_switch_is_visible_in_both_plans() {
    let default = file("sensitive-default", SHOP);
    let on = file("sensitive-on", &format!("{SHOP}sensitive_paths=true"));
    let off = file("sensitive-off", &format!("{SHOP}sensitive_paths=false"));
    assert_eq!(json_plan(&default, &on, 0)["changes"], json!([]));
    assert!(plan(&default, &off).contains("sensitive_paths changes from true to false."));
    assert_eq!(
        json_plan(&off, &default, 0)["changes"][0]["settings"],
        json!([{"field":"sensitive_paths","before":false,"after":true}])
    );
}

#[test]
fn sensitive_paths_questions_follow_the_site() {
    let question = "[[question]]\nurl='https://shop.example.com//host/index.php/%43omposer.lock'\n";
    for json in [true, false] {
        let result = ask(
            "sensitive-refusal",
            SHOP,
            &format!("{question}refused=true"),
            json,
        );
        assert!(result.status.success(), "{result:?}");
        let result = ask(
            "sensitive-opt-out",
            &format!("{SHOP}sensitive_paths=false"),
            &format!("{question}site='shop'"),
            json,
        );
        assert!(result.status.success(), "{result:?}");
    }
}
