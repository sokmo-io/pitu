//! Serde supplies the names. Read just the field declarations for the
//! descriptions and types, which the deserializer cannot tell us.

use super::names::names;
use crate::{
    Acme, ApplicationClient, Config, Limits, Php, ProxyHeader, Server, Site, TrustedProxies,
    VisitorEngine,
};
use serde::de::DeserializeOwned;
use toml::{Table, Value};

const ROOT: &str = include_str!("../../src/lib.rs");
const LIMITS: &str = include_str!("../../src/limits.rs");
const NETWORKS: &str = include_str!("../../src/networks.rs");

pub fn generate() -> Value {
    let mut root = object::<Config>(ROOT, "Config");
    let version = env!("CARGO_PKG_VERSION");
    let home = env!("CARGO_PKG_HOMEPAGE");
    root.insert(
        "$schema".into(),
        "http://json-schema.org/draft-07/schema#".into(),
    );
    root.insert(
        "$id".into(),
        format!("{home}/schema/{version}/pitu.json").into(),
    );
    root.insert("title".into(), format!("Pitu {version}").into());
    root.into()
}

fn object<T: DeserializeOwned>(source: &str, name: &str) -> Table {
    let (before, body) = source.split_once(&format!("pub struct {name} {{")).unwrap();
    let default = match before.lines().last().unwrap() {
        "#[serde(default, deny_unknown_fields)]" => true,
        "#[serde(deny_unknown_fields)]" => false,
        other => panic!("unrecognized attributes for {name}: {other}"),
    };
    let body = body.split_once("\n}").unwrap().0;
    let mut properties = Table::new();
    let mut required = Vec::new();
    for &key in names::<T>() {
        let (prefix, field) = body
            .split_once(&format!("pub {key}: "))
            .unwrap_or_else(|| panic!("no declaration for {name}.{key}"));
        let ty = field.lines().next().unwrap().strip_suffix(',').unwrap();
        let metadata = prefix
            .rsplit_once("\n    pub ")
            .map_or(prefix, |(_, rest)| rest);
        let docs: Vec<_> = metadata
            .lines()
            .filter_map(|line| line.trim().strip_prefix("/// "))
            .collect();
        assert!(!docs.is_empty(), "no description for {name}.{key}");
        let has_default = metadata.lines().any(|line| {
            let line = line.trim();
            line.starts_with("#[serde(default") || line == "default,"
        });
        if !default && !has_default && !ty.starts_with("Option<") {
            required.push(Value::from(key));
        }
        let mut schema = field_schema(ty, key);
        schema.insert("description".into(), docs.join(" ").into());
        properties.insert(key.into(), schema.into());
    }
    let mut schema = toml::toml! {
        type = "object"
        additionalProperties = false
    };
    schema.insert("properties".into(), properties.into());
    if !required.is_empty() {
        schema.insert("required".into(), required.into());
    }
    schema
}

fn choices<T: DeserializeOwned>() -> Table {
    let mut schema = toml::toml! { type = "string" };
    schema.insert("enum".into(), Value::try_from(names::<T>()).unwrap());
    schema
}

fn field_schema(ty: &str, key: &str) -> Table {
    if let Some(inner) = ty.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
        return field_schema(inner, key);
    }
    if let Some(inner) = ty.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        let mut array = toml::toml! { type = "array" };
        array.insert("items".into(), field_schema(inner, key).into());
        if matches!(inner, "Site" | "Network" | "SocketAddr" | "Source") || key == "from" {
            array.insert("minItems".into(), 1.into());
        }
        if key == "immutable" {
            array.insert("uniqueItems".into(), true.into());
        }
        if inner == "SocketAddr" {
            array.insert("maxItems".into(), 16.into());
        }
        return array;
    }
    match ty {
        "Server" => object::<Server>(LIMITS, ty),
        "Acme" => object::<Acme>(include_str!("../../src/acme.rs"), ty),
        "Maintenance" => object::<crate::Maintenance>(include_str!("../../src/maintenance.rs"), ty),
        "Response" => object::<crate::Response>(include_str!("../../src/response.rs"), ty),
        "Limits" => object::<Limits>(LIMITS, ty),
        "TrustedProxies" => object::<TrustedProxies>(NETWORKS, ty),
        "Rate" => object::<crate::Rate>(include_str!("../../src/rate.rs"), ty),
        "Access" => {
            let mut access = object::<crate::Access>(include_str!("../../src/access.rs"), ty);
            access.insert("minProperties".into(), 1.into());
            access
        }
        "PathLimits" => {
            let mut limits =
                object::<crate::rules::PathLimits>(include_str!("../../src/rules.rs"), ty);
            limits.insert("minProperties".into(), 1.into());
            limits
        }
        "PathRule" => {
            let mut rule =
                object::<crate::rules::Entry>(include_str!("../../src/rules.rs"), "Entry");
            rule.extend(toml::toml! {
                oneOf = [{ required = ["prefix"] }, { required = ["exact"] }]
                minProperties = 2
                dependencies = {
                    block = { maxProperties = 2 },
                    public = { required = ["exact"], not = { required = ["access"] } }
                }
            });
            rule
        }
        "bool" if matches!(key, "block" | "public") => toml::toml! { type = "boolean"
            const = true
        },
        "bool" if matches!(key, "compress" | "sensitive_paths") => toml::toml! { type = "boolean"
            default = true
        },
        "Php" => object::<Php>(ROOT, ty),
        "Site" => {
            let mut site = object::<Site>(ROOT, ty);
            site.extend(toml::toml! {
                oneOf = [{ required = ["port"] }, { required = ["php"] }]
                dependencies = { php = ["public"], storage = ["public"] }
            });
            site
        }
        "BTreeMap<String, Vec<Network>>" => {
            let mut map = toml::toml! { type = "object" };
            map.insert(
                "additionalProperties".into(),
                field_schema("Vec<Network>", key).into(),
            );
            map
        }
        "VisitorEngine" => choices::<VisitorEngine>(),
        "ApplicationClient" => choices::<ApplicationClient>(),
        "ProxyHeader" => choices::<ProxyHeader>(),
        "Source" | "String" | "PathBuf" | "Network" | "SocketAddr" => {
            toml::toml! { type = "string" }
        }
        "u16" | "u32" => integer(key),
        _ => panic!("no editor schema for {key} of type {ty}"),
    }
}

fn integer(key: &str) -> Table {
    let range = crate::limits::number_range(key).unwrap_or_else(|| panic!("no range for {key}"));
    let mut schema = toml::toml! { type = "integer" };
    schema.insert("minimum".into(), i64::from(*range.start()).into());
    schema.insert("maximum".into(), i64::from(*range.end()).into());
    schema
}
