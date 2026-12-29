//! Check the draft 7 keywords that the generator emits on the original TOML.

use toml::{Table, Value};

pub fn accepts(schema: &Value, value: &Value) -> bool {
    let rules = schema.as_table().unwrap();
    match rules["type"].as_str().unwrap() {
        "object" => value.as_table().is_some_and(|table| object(rules, table)),
        "array" => value.as_array().is_some_and(|items| {
            let count = i64::try_from(items.len()).unwrap();
            rules
                .get("minItems")
                .is_none_or(|min| count >= min.as_integer().unwrap())
                && rules
                    .get("maxItems")
                    .is_none_or(|max| count <= max.as_integer().unwrap())
                && (!rules.contains_key("uniqueItems")
                    || items
                        .iter()
                        .enumerate()
                        .all(|(i, item)| !items[..i].contains(item)))
                && items.iter().all(|item| accepts(&rules["items"], item))
        }),
        "string" => {
            value.is_str()
                && rules
                    .get("enum")
                    .is_none_or(|choices| choices.as_array().unwrap().contains(value))
        }
        "boolean" => value.is_bool() && rules.get("const").is_none_or(|expected| value == expected),
        "integer" => value.as_integer().is_some_and(|n| {
            (rules["minimum"].as_integer().unwrap()..=rules["maximum"].as_integer().unwrap())
                .contains(&n)
        }),
        other => panic!("unhandled schema type {other}"),
    }
}

fn object(rules: &Table, table: &Table) -> bool {
    let count = i64::try_from(table.len()).unwrap();
    if rules
        .get("minProperties")
        .is_some_and(|n| count < n.as_integer().unwrap())
        || rules
            .get("maxProperties")
            .is_some_and(|n| count > n.as_integer().unwrap())
    {
        return false;
    }
    let present = |keys: &Value| {
        keys.as_array()
            .unwrap()
            .iter()
            .all(|key| table.contains_key(key.as_str().unwrap()))
    };
    if rules
        .get("not")
        .is_some_and(|excluded| object(excluded.as_table().unwrap(), table))
    {
        return false;
    }
    if let Some(keys) = rules.get("required") {
        if !present(keys) {
            return false;
        }
    }
    if let Some(choices) = rules.get("oneOf") {
        if choices
            .as_array()
            .unwrap()
            .iter()
            .filter(|choice| present(&choice["required"]))
            .count()
            != 1
        {
            return false;
        }
    }
    if let Some(needs) = rules.get("dependencies") {
        for (key, keys) in needs.as_table().unwrap() {
            if !table.contains_key(key) {
                continue;
            }
            if let Some(condition) = keys.as_table() {
                if !object(condition, table) {
                    return false;
                }
            } else if !present(keys) {
                return false;
            }
        }
    }
    if !rules.contains_key("properties") && !rules.contains_key("additionalProperties") {
        return true;
    }
    table.iter().all(|(key, value)| {
        let field = rules
            .get("properties")
            .and_then(|fields| fields.get(key))
            .unwrap_or(&rules["additionalProperties"]);
        field.is_table() && accepts(field, value)
    })
}
