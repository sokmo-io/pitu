use super::{SHOP, file, json_plan, plan};
use serde_json::json;

#[test]
fn response_settings_hide_prefixes_and_ignore_their_order() {
    let old = file("response-old", SHOP);
    let changed = |name, paths| {
        file(
            name,
            &format!("{SHOP}[sites.response]\nhsts_seconds = 0\nimmutable = [{paths}]"),
        )
    };
    let new = changed("response-new", "'/private', '/other'");
    let text = plan(&old, &new);
    assert!(
        text.contains("response.hsts_seconds changes from 31536000 to 0"),
        "{text}"
    );
    assert!(text.contains("response.immutable changed."), "{text}");
    assert!(!text.contains("/private"));
    assert_eq!(
        json_plan(&old, &new, 0)["changes"][0]["settings"],
        json!([
            {"field":"response.hsts_seconds","before":31_536_000,"after":0},
            {"field":"response.immutable","before":true,"after":true}
        ])
    );
    let disabled = changed("response-disabled", "");
    assert_eq!(
        json_plan(&new, &disabled, 0)["changes"][0]["settings"],
        json!([{"field":"response.immutable","before":true,"after":false}])
    );
    let reversed = changed("response-reversed", "'/other', '/private'");
    assert_eq!(json_plan(&new, &reversed, 0)["changes"], json!([]));
}

#[test]
fn gzip_changes_are_visible_in_both_plans() {
    let old = file("gzip-on", SHOP);
    let new = file("gzip-off", &format!("{SHOP}response.compress = false"));
    assert!(plan(&old, &new).contains("response.compress changes from true to false"));
    assert_eq!(
        json_plan(&old, &new, 0)["changes"][0]["settings"],
        json!([{"field":"response.compress","before":true,"after":false}])
    );
}
