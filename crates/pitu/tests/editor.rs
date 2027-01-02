//! The schema at the address used by the editor and the guide.

use serde_json::{Value, json};
use std::fs;

const FILE: &str = concat!(
    "../../docs/schema/",
    env!("CARGO_PKG_VERSION"),
    "/pitu.json"
);

#[test]
fn the_example_and_the_first_site_use_the_schema_of_this_release() {
    let url = format!(
        "{}/schema/{}/pitu.json",
        env!("CARGO_PKG_HOMEPAGE"),
        env!("CARGO_PKG_VERSION")
    );
    let directive = format!("#:schema {url}");
    let example = include_str!("../../../examples/pitu.toml");
    let guide = include_str!("../../../docs/getting-started.md");
    let reference = include_str!("../../../docs/configuration.md");
    assert_eq!(example.lines().next(), Some(directive.as_str()));
    assert!(guide.contains(&format!("```toml\n{directive}\n")));
    assert!(reference.lines().any(|line| line == directive));
    assert_eq!(schema()["$id"], url);
}

fn schema() -> Value {
    let text = fs::read_to_string(FILE).unwrap_or_else(|error| panic!("{FILE}: {error}"));
    serde_json::from_str(&text).unwrap()
}

#[test]
fn the_editor_can_suggest_site_keys_and_mark_a_quoted_port() {
    let schema = schema();
    let site = &schema["properties"]["sites"]["items"];
    assert_eq!(site["additionalProperties"], false);
    let keys = &site["properties"];
    assert!(
        keys["host"]["description"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    assert_eq!(keys["port"]["type"], "integer");
    assert_eq!(keys["port"]["minimum"], 1);
    assert_eq!(keys["port"]["maximum"], 65535);
    assert_eq!(keys["php"]["required"], json!(["socket"]));
}

#[path = "editor/keys.rs"]
mod keys;

#[test]
fn response_has_only_the_three_working_settings() {
    let schema = schema();
    let table = &schema["properties"]["sites"]["items"]["properties"]["response"];
    assert_eq!(table["additionalProperties"], false);
    let keys = &table["properties"];
    assert_eq!(keys.as_object().unwrap().len(), 3);
    assert_eq!(keys["compress"]["type"], "boolean");
    assert_eq!(keys["compress"]["default"], true);
    assert_eq!(keys["hsts_seconds"]["minimum"], 0);
    assert_eq!(keys["hsts_seconds"]["maximum"], 63_072_000);
    assert_eq!(keys["immutable"]["items"]["type"], "string");
    assert_eq!(keys["immutable"]["uniqueItems"], true);
}

#[test]
fn both_guides_warn_about_processing_a_request_twice_and_show_the_opt_out() {
    for guide in [
        include_str!("../../../docs/configuration.md"),
        include_str!("../../../docs/rfcs/0004-site-settings.md"),
    ] {
        assert!(guide.lines().any(|line| {
            line.contains("`GET`")
                && line.contains("`HEAD`")
                && line.contains("processed")
                && line.contains(r#"`application_client = "hyper"`"#)
        }));
    }
}
