use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeSet;

#[path = "../../../pitu-config/tests/schema/names.rs"]
mod names;

fn check<T: DeserializeOwned>(schema: &Value) {
    let names: BTreeSet<_> = if let Some(values) = schema["enum"].as_array() {
        values.iter().map(|v| v.as_str().unwrap()).collect()
    } else {
        assert_eq!(schema["additionalProperties"], false);
        let fields = schema["properties"].as_object().unwrap();
        for (key, field) in fields {
            assert!(
                field["description"].as_str().is_some_and(|s| !s.is_empty()),
                "{key}"
            );
        }
        fields.keys().map(String::as_str).collect()
    };
    assert_eq!(
        names,
        names::names::<T>().iter().copied().collect(),
        "{}",
        std::any::type_name::<T>()
    );
}

#[test]
fn neither_the_editor_nor_pitu_has_an_extra_key_or_choice() {
    use pitu_config::{
        Acme, ApplicationClient, Config, Limits, Php, ProxyHeader, Server, Site, TrustedProxies,
        VisitorEngine,
    };
    let schema = super::schema();
    check::<Config>(&schema);
    let root = &schema["properties"];
    check::<Acme>(&root["acme"]);
    check::<Server>(&root["server"]);
    let server = &root["server"]["properties"];
    check::<ApplicationClient>(&server["application_client"]);
    check::<VisitorEngine>(&server["visitor_engine"]);
    let site = &root["sites"]["items"];
    check::<Site>(site);
    let keys = &site["properties"];
    check::<pitu_config::Response>(&keys["response"]);
    check::<pitu_config::Maintenance>(&keys["maintenance"]);
    check::<pitu_config::Access>(&keys["access"]);
    check::<pitu_config::Access>(&keys["paths"]["items"]["properties"]["access"]);
    check::<pitu_config::Rate>(&keys["rate"]);
    check::<pitu_config::Rate>(&keys["paths"]["items"]["properties"]["rate"]);
    check::<Limits>(&keys["limits"]);
    check::<Php>(&keys["php"]);
    check::<TrustedProxies>(&keys["trusted_proxies"]);
    check::<ProxyHeader>(&keys["trusted_proxies"]["properties"]["header"]);
}
