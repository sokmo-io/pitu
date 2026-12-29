use super::{SHOP, file, json_plan, plan};

#[test]
fn rate_changes_show_numbers_and_keep_paths_private() {
    let revision = |name, n| {
        file(
            name,
            &format!(
                "{SHOP}rate = {{requests={n}, per_seconds=60, burst=0}}\n[[sites.paths]]\nexact='/private'\nrate={{requests=2, per_seconds=1, burst={n}}}"
            ),
        )
    };
    let old = revision("rate-old", 2);
    let next = revision("rate-next", 3);
    let text = plan(&old, &next);
    assert!(text.contains("rate.requests changes from 2 to 3"), "{text}");
    assert!(text.contains("paths.rate changed"), "{text}");
    let report = json_plan(&old, &next, 0);
    assert!(!text.contains("/private") && !report.to_string().contains("/private"));
    let settings = report["changes"][0]["settings"].as_array().unwrap();
    assert!(settings.contains(&serde_json::json!({"field":"rate.requests","before":2,"after":3})));
    assert!(
        settings.contains(&serde_json::json!({"field":"paths.rate","before":true,"after":true}))
    );
}
