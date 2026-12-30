use super::{SHOP, file, json_plan, plan, run};
use pitu::config::Config;
use pitu::live::Live;
use serde_json::json;

#[test]
fn maintenance_changes_in_both_plans() {
    let old = file("maintenance-off", SHOP);
    let new = file("maintenance-on", &format!("{SHOP}[sites.maintenance]\n"));
    for (a, b, enabled) in [(&old, &new, true), (&new, &old, false)] {
        let text = plan(a, b);
        assert!(text.contains("Site shop changed"), "{text}");
        assert!(
            text.contains(&format!(
                "maintenance changes from {} to {enabled}",
                !enabled
            )),
            "{text}"
        );
        assert_eq!(
            json_plan(a, b, 0)["changes"][0]["settings"],
            json!([{"field":"maintenance","before":!enabled,"after":enabled}])
        );
    }
    let page = file(
        "maintenance-page",
        &format!(
            "{SHOP}[sites.maintenance]\npage='/var/lib/pitu/pages/shop.html'\nretry_after_seconds=60"
        ),
    );
    let text = plan(&new, &page);
    assert!(
        text.contains("maintenance.page changed") && !text.contains("shop.html"),
        "{text}"
    );
    assert!(
        text.contains("maintenance.retry_after_seconds changes from 300 to 60"),
        "{text}"
    );
}

#[test]
fn maintenance_check_and_reload_locate_a_missing_page_and_keep_the_old_site() {
    let on = file("maintenance-valid", &format!("{SHOP}[sites.maintenance]\n"));
    assert!(run("--check", &[&on]).status.success());
    let live = Live::new(Config::load(&on).unwrap()).unwrap();
    let before = live.current();
    let bad = file(
        "maintenance-missing",
        &format!(
            "{SHOP}[sites.maintenance]\npage='/var/lib/pitu/pages/missing-23.html'\n\
             [[sites]]\nhost='other.example.com'\nport=8002\n[sites.maintenance]\n\
             page='/var/lib/pitu/pages/missing-23.html'"
        ),
    );
    let location = format!("{}:6:6: Site shop:", bad.display());
    let output = run("--check", &[&bad]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(
        message.contains(&location) && message.contains("page"),
        "{message}"
    );

    let other = format!("{}:11:6: Site other.example.com:", bad.display());
    assert!(message.contains(&other), "{message}");

    let output = run("--check", &[&bad, std::path::Path::new("--server")]);
    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(
        message.contains(&location) && message.contains("page"),
        "{message}"
    );
    let error = live.reload(&bad).unwrap_err().to_string();
    assert!(
        error.contains(&location) && error.contains("page"),
        "{error}"
    );
    assert!(std::sync::Arc::ptr_eq(&before, &live.current()));
}
