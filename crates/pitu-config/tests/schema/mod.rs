//! Generate the editor's schema only when testing the configuration reader.

#[path = "../documentation/examples.rs"]
mod examples;

mod types;
mod validate;

use types::generate;
use validate::accepts;

use crate::Config;
use std::fs;
use std::path::Path;
use toml::Value;

const FILE: &str = concat!(
    "../../docs/schema/",
    env!("CARGO_PKG_VERSION"),
    "/pitu.json"
);

#[test]
fn release_schema() {
    let path = Path::new(FILE);
    let expected = format!("{}\n", json(&generate(), 0));
    if std::env::var("PITU_SCHEMA").as_deref() == Ok("write") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &expected).unwrap();
    }
    assert!(
        fs::read_to_string(path)
            .as_deref()
            .is_ok_and(|text| text == expected),
        "{FILE} differs from pitu-config. Run PITU_SCHEMA=write cargo test -p pitu-config --lib schema::release_schema"
    );
}

#[test]
fn every_example_fits_the_schema_before_defaults_are_filled_in() {
    let schema = generate();
    let check = |place: &str, input: &str, invalid: bool| {
        if !invalid {
            let document: Value = toml::from_str(input).unwrap();
            assert!(accepts(&schema, &document), "{place}: {input}");
        }
    };
    examples::all(check);
    check(
        "examples/pitu.toml",
        include_str!("../../../../examples/pitu.toml"),
        false,
    );
}

#[test]
fn rate_mistakes_are_visible_in_the_editor_and_at_check_time() {
    agree(&[
        ("port = 8001", true),
        ("port = 8001\nrate={requests=1,per_seconds=1,burst=0}", true),
        ("port = 8001\nrate={requests=1,per_seconds=1}", false),
        (
            "port = 8001\n[[sites.paths]]\nexact='/'\npublic=true\nrate={requests=1,per_seconds=1,burst=0}",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact='/'\nrate={requests=1,per_seconds=3601,burst=0}",
            false,
        ),
    ]);
}

#[test]
fn site_mistakes_are_visible_in_the_editor_and_at_check_time() {
    agree(&[
        ("port = 8001", true),
        ("port = 8001\nresponse.hsts_seconds = 0", true),
        ("port = 8001\nresponse.hsts_seconds = 63072001", false),
        ("port = 8001\nresponse.immutable = ['/a','/a']", false),
        ("port = 8001\nresponse.compress = true", true),
        ("port = 8001\nresponse.compress = false", true),
        ("port = 8001\nresponse.compress = 1", false),
        ("port = 8001\nresponse.compression = true", false),
        (
            "port = 8001\n[[sites.paths]]\nprefix = '/a'\nblock = true",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/'\nblock = true",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/'\nblock = false",
            false,
        ),
        ("port = 8001\n[[sites.paths]]\nblock = true", false),
        (
            "port = 8001\n[[sites.paths]]\nprefix = '/a'\nexact = '/b'\nblock = true",
            false,
        ),
        ("port = 8001\n[[sites.paths]]\nexact = '/a'", false),
        ("port = \"8001\"", false),
        (
            "port = 8001\n[[sites.paths]]\nprefix = '/a'\nport = 8002",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nlimits.body_mib = 2",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nport = 8002\nlimits.connect_seconds = 4",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nblock = true\nport = 8002",
            false,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nlimits = {}",
            false,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nlimits.body_mib = 0",
            false,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/a'\nport = 0",
            false,
        ),
    ]);
}

#[test]
fn backend_mistakes_are_visible_in_the_editor_and_at_check_time() {
    agree(&[
        ("port = 0", false),
        ("port = 65536", false),
        ("ports = 8001", false),
        ("port = 8001\nunknown = 1", false),
        ("port = 8001\naliases = [1]", false),
        ("port = 8001\n[server]\nvisitor_engine = 'other'", false),
        ("port = 8001\n[networks]\nfront = []", false),
        ("port = 8001\nlimits = { body_mib = 0 }", false),
        ("port = 8001\nlimits = { boddy_mib = 1 }", false),
        ("port = 8001\nstorage = '/srv/files'", false),
        ("php = { socket = '/run/example.sock' }", false),
        (
            "public = '/srv/public'\nphp = { socket = '/run/example.sock' }",
            true,
        ),
        (
            "public = '/srv/public'\nphp = { socket = '/run/example.sock' }\nport = 8001",
            false,
        ),
        ("public = '/srv/public'\nphp = { processes = 8 }", false),
        ("", false),
    ]);
}

#[test]
fn sensitive_paths_is_a_site_switch_only() {
    agree(&[
        ("port = 8001\nsensitive_paths = false", true),
        ("port = 8001\nsensitive_paths = true", true),
        ("port = 8001\nsensitive_paths = 'false'", false),
        ("port = 8001\nsensitive_paths = 0", false),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/'\npublic = true\nsensitive_paths = false",
            false,
        ),
    ]);
}

#[test]
fn access_mistakes_are_visible_in_the_editor_and_at_check_time() {
    agree(&[
        ("port = 8001\naccess.allow = ['192.0.2.0/24']", true),
        ("port = 8001\naccess.allow = []", false),
        ("port = 8001\naccess.users = ['admin']", false),
        (
            "port = 8001\n[[sites.paths]]\nprefix = '/'\naccess.deny = ['::/0']",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/up'\npublic = true",
            true,
        ),
        (
            "port = 8001\n[[sites.paths]]\nprefix = '/'\npublic = true",
            false,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/'\npublic = false",
            false,
        ),
        (
            "port = 8001\n[[sites.paths]]\nexact = '/'\npublic = true\naccess.deny = ['::/0']",
            false,
        ),
    ]);
}

/// Compare the schema and the check of the file for the settings of one site.
fn agree(cases: &[(&str, bool)]) {
    let schema = generate();
    for &(settings, valid) in cases {
        let input = format!("[[sites]]\nhost = 'example.com'\n{settings}");
        assert_eq!(Config::parse(&input).is_ok(), valid, "{input}");
        assert_eq!(
            accepts(&schema, &toml::from_str(&input).unwrap()),
            valid,
            "{input}"
        );
    }
}

// Only the schema has to be written as JSON. Its keys and descriptions are
// plain text from the declarations. The command tests read the result as JSON.
fn json(value: &Value, depth: usize) -> String {
    match value {
        Value::Table(table) => {
            let indent = "  ".repeat(depth);
            let fields: Vec<_> = table
                .iter()
                .map(|(key, value)| {
                    format!("{indent}  {}: {}", quoted(key), json(value, depth + 1))
                })
                .collect();
            format!("{{\n{}\n{indent}}}", fields.join(",\n"))
        }
        Value::Array(array) => {
            let items: Vec<_> = array.iter().map(|item| json(item, depth)).collect();
            format!("[{}]", items.join(", "))
        }
        Value::String(text) => quoted(text),
        Value::Integer(n) => n.to_string(),
        Value::Boolean(b) => b.to_string(),
        _ => panic!("unexpected schema value {value}"),
    }
}

fn quoted(text: &str) -> String {
    assert!(!text.contains(char::is_control));
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[test]
fn maintenance_in_the_editor_and_in_the_file() {
    agree(&[
        ("port=8001\n[sites.maintenance]", true),
        (
            "port=8001\nmaintenance.page='/var/lib/pitu/pages/shop.html'",
            true,
        ),
        ("port=8001\nmaintenance.retry_after_seconds=1", true),
        ("port=8001\nmaintenance.retry_after_seconds=86400", true),
        ("port=8001\nmaintenance.retry_after_seconds=0", false),
        ("port=8001\nmaintenance.retry_after_seconds=86401", false),
        ("port=8001\nmaintenance.retry_after_seconds='1'", false),
        ("port=8001\nmaintenance.secret='later'", false),
        ("port=8001\nmaintenance.secret_sha256='later'", false),
        ("port=8001\nmaintenance=[]", false),
        ("port=8001\nmaintenance=true", false),
    ]);
}

#[test]
fn maintenance_points_to_the_bad_setting() {
    let site = "[[sites]]\nhost='example.com'\nport=8001\n[sites.maintenance]\n";
    for bad in [
        "page='shop.html'",
        "page='/var/lib/pitu/pages'",
        "page='/var/lib/pitu/pages-old/shop.html'",
        "page='/var/lib/pitu/pages/../certs/key'",
        "page='/var/lib/pitu/pages/shop.html/'",
        "page='/var/lib/pitu/certs/key'",
        "retry_after_seconds=-1",
        "retry_after_seconds=9223372036854775807",
    ] {
        let error = Config::parse(&format!("{site}{bad}")).unwrap_err();
        assert_eq!(error.location().unwrap().line, 5, "{bad}: {error}");
        assert!(
            error.message().contains(bad.split_once('=').unwrap().0),
            "{error}"
        );
    }
}

#[test]
fn every_schema_key_names_all_its_tables_when_misplaced() {
    use std::collections::BTreeMap;

    fn collect(schema: &Value, path: &str, keys: &mut BTreeMap<String, Vec<String>>) {
        let items = schema.get("items");
        let Some(properties) = items.unwrap_or(schema).get("properties") else {
            return;
        };
        let table = if path.is_empty() {
            String::new()
        } else if items.is_some() {
            format!("`[[{path}]]`")
        } else {
            format!("`[{path}]`")
        };
        for (name, child) in properties.as_table().unwrap() {
            keys.entry(name.clone()).or_default().push(table.clone());
            let nested = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            collect(child, &nested, keys);
        }
    }

    let mut keys = BTreeMap::new();
    collect(&generate(), "", &mut keys);
    for (name, mut tables) in keys {
        let at_the_top = tables.iter().any(String::is_empty);
        let parent = if at_the_top { "[server]" } else { "" };
        let error = Config::parse(&format!("{parent}\n{name} = 'hidden'")).unwrap_err();
        let advice = if at_the_top {
            assert_eq!(tables.len(), 1, "{name}");
            let is_list = generate()["properties"][&name].get("items").is_some();
            let header = if is_list {
                format!("[[{name}]]")
            } else {
                format!("[{name}]")
            };
            format!("Write it as `{header}`.")
        } else {
            tables.sort();
            tables.join(" or ")
        };
        let said = error.message();
        let said = said.strip_prefix(&format!("`{name}` is no setting here. "));
        let said = said.unwrap_or_else(|| panic!("{error}"));
        if at_the_top {
            assert_eq!(said, advice);
        } else {
            let places = said.strip_prefix("It belongs directly below ").unwrap();
            let mut places: Vec<_> = places.trim_end_matches('.').split(" or ").collect();
            places.sort_unstable();
            assert_eq!(places.join(" or "), advice);
        }
        assert!(!error.message().contains("hidden"));
    }
}
