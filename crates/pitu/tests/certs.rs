//! What an operator can learn from disk without starting the server.

mod issue;

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use issue::{KINDS, issue, issue_between};
use serde_json::json;

const SITES: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n\
                     [[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 8002\n";

fn setup(name: &str, sites: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("certs-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root).unwrap();
    let acme = format!(
        "[acme]\nemail = 'private@example.com'\nstorage = '{}/acme'\n",
        root.display()
    );
    fs::write(root.join("pitu.toml"), acme + sites).unwrap();
    root
}

fn private(path: &Path, content: impl AsRef<[u8]>) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
}

fn table(root: &Path) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .current_dir(root)
        .args(["certs", "pitu.toml", "--certificates", "."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        !text.contains("private") && !text.contains("PRIVATE KEY"),
        "{text}"
    );
    assert!(text.bytes().all(|byte| matches!(byte, b' '..=b'~' | b'\n')));
    text.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn the_files_decide_the_source_and_end_and_status_supplies_the_last_error_by_id() {
    let root = setup("sources", SITES);
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    let (crt, key) = issue_between(&["example.com"], ["20000101000000Z", "20010102030405Z"]);
    fs::write(root.join("example.com.crt"), crt).unwrap();
    private(&root.join("example.com.key"), key);
    let (_, crt, key) = issue(&KINDS[0], &["shop.example.com"]);
    private(&storage.join("sites/shop.pem"), key + &crt);
    let status = json!({"version":1,"updated_at":7,"sites":[
        {"id":"shop","state":"failing","names":["shop.example.com"],"missing":[],"expires_at":1,"error":"DNS lookup failed"},
        {"id":"gone","state":"valid","names":["gone.example.com"],"missing":[],"error":"private"},
        {"id":"example.com","state":"retrying","names":[],"missing":["example.com"],"error":"private"}
    ]})
    .to_string();
    private(&storage.join("status.json"), &status);
    assert_eq!(
        table(&root),
        [
            "SITE HOST SOURCE EXPIRES (UTC) STATE LAST ERROR",
            "example.com example.com own file 2001-01-02T03:04:05Z expired -",
            "shop shop.example.com ordered 4096-01-01T00:00:00Z failing DNS lookup failed",
        ]
    );
    assert_eq!(
        fs::read_to_string(storage.join("status.json")).unwrap(),
        status
    );
    assert!(!storage.join("accounts").exists());
    assert!(!storage.join("sites/shop.json").exists());
}

#[test]
fn a_broken_file_wins_over_ordering_and_missing_storage_is_left_alone() {
    let root = setup("absent", SITES);
    fs::write(root.join("example.com.crt"), "private line").unwrap();
    let rows = table(&root);
    assert_eq!(rows.len(), 3);
    assert!(rows[1].contains("own file - unreadable"), "{rows:?}");
    assert!(
        rows[2].contains("ordered -") && rows[2].contains("status"),
        "{rows:?}"
    );
    assert!(!root.join("acme").exists());
    fs::write(root.join("pitu.toml"), SITES).unwrap();
    assert!(table(&root)[2].contains("own file - missing"));
}

#[test]
fn bad_status_does_not_hide_a_certificate_or_spill_file_contents() {
    let root = setup("status", SITES);
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    let (_, crt, key) = issue(&KINDS[0], &["shop.example.com"]);
    private(&storage.join("sites/shop.pem"), key + &crt);
    for (text, why) in [
        ("private line", "invalid status file"),
        (
            r#"{"version":2,"sites":[{"id":"shop","state":"valid","names":["shop.example.com"],"missing":[]}]}"#,
            "unknown status version",
        ),
        (
            r#"{"version":1,"sites":[{"id":"shop","state":"private","names":["shop.example.com"],"missing":[]}]}"#,
            "invalid status",
        ),
        (
            r#"{"version":1,"sites":[{"id":"shop","state":"valid","names":["shop.example.com"],"missing":[]},{"id":"shop","state":"waiting","names":["shop.example.com"],"missing":[]}]}"#,
            "duplicate status",
        ),
    ] {
        private(&storage.join("status.json"), text);
        let rows = table(&root);
        assert_eq!(rows.len(), 3);
        assert!(
            rows[2].contains("4096-01-01T00:00:00Z") && rows[2].ends_with(why),
            "{rows:?}"
        );
    }
}

#[test]
fn a_certificate_that_arrived_after_the_last_status_no_longer_waits() {
    let root = setup("arrived", SITES);
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    let status = json!({"version":1,"sites":[
        {"id":"shop","state":"waiting","names":[],"missing":["shop.example.com"]}
    ]});
    private(&storage.join("status.json"), status.to_string());
    assert!(table(&root)[2].contains("ordered - waiting"));
    let (_, crt, key) = issue(&KINDS[0], &["shop.example.com"]);
    private(&storage.join("sites/shop.pem"), key + &crt);
    assert!(table(&root)[2].contains("4096-01-01T00:00:00Z valid"));
}

#[test]
fn certs_takes_only_a_file_and_one_optional_folder() {
    let help = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("pitu certs <config> [--certificates <folder>]")
    );
    let root = setup("arguments", SITES);
    fs::write(root.join("pitu.toml"), "private = true").unwrap();
    for (args, code) in [
        (vec!["certs"], 2),
        (vec!["certs", "pitu.toml", "--listen", "192.0.2.1:80"], 2),
        (vec!["certs", "pitu.toml", "--uploads", "."], 2),
        (
            vec![
                "certs",
                "pitu.toml",
                "--certificates",
                ".",
                "--certificates",
                ".",
            ],
            2,
        ),
        (vec!["certs", "pitu.toml"], 1),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(output.stdout, b"");
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(!message.contains("private"));
        if code == 1 {
            assert_eq!(
                message,
                "Cannot read the configuration. Run pitu --check with the same file to see why\n"
            );
        }
    }
}

#[test]
fn the_last_error_stays_on_one_line_and_ends_at_300_characters() {
    let root = setup("errors", &format!("{SITES}aliases = ['a.example.com']\n"));
    let storage = root.join("acme");
    fs::create_dir(&storage).unwrap();
    let error = format!(
        "account admin@example.com/acct\r\nextra row\x1b[31m{}",
        "a".repeat(500_000)
    );
    let status = json!({"version":1,"sites":[
        {"id":"example.com","state":"retrying","names":[],"missing":["example.com"],"error":error},
        {"id":"shop","state":"failing","names":["shop.example.com"],"missing":["a.example.com"],"error":"Connection refused"}
    ]});
    private(&storage.join("status.json"), status.to_string());
    let rows = table(&root);
    assert_eq!(rows.len(), 3);
    let expected = "account admin@example.com/acct??extra row?[31m";
    assert_eq!(
        rows[1],
        format!("example.com example.com ordered - retrying {expected:a<300}")
    );
    assert!(rows[2].ends_with("failing Connection refused"), "{rows:?}");
}

#[test]
fn certs_needs_no_listener_even_when_the_application_uses_port_80() {
    let root = setup("listen", &SITES.replace("8001", "80"));
    assert_eq!(table(&root).len(), 3);
}

#[test]
fn an_automatic_certificate_is_still_ordered_when_no_name_can_be_ordered_now() {
    let root = setup("local", "[[sites]]\nhost = 'localhost'\nport = 8001\n");
    let storage = root.join("acme/sites");
    fs::create_dir_all(&storage).unwrap();
    let (_, crt, key) = issue(&KINDS[0], &["localhost"]);
    private(&storage.join("localhost.pem"), key + &crt);
    assert!(table(&root)[1].starts_with("localhost localhost ordered 4096-01-01T00:00:00Z"));
}

#[test]
fn the_state_and_end_belong_to_the_earlier_certificate_in_use() {
    let root = setup("fallback", SITES);
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    fs::create_dir(storage.join("earlier")).unwrap();
    let (crt, key) = issue_between(&["example.com"], ["20000101000000Z", "20010102030405Z"]);
    private(&storage.join("sites/example.com.pem"), key + &crt);
    private(&storage.join("sites/shop.pem"), "broken");
    let (_, crt, key) = issue(&KINDS[0], &["example.com", "shop.example.com"]);
    for id in ["example.com", "shop"] {
        private(
            &storage.join(format!("earlier/{id}.pem")),
            format!("{key}{crt}"),
        );
    }
    let rows = table(&root);
    assert!(
        rows[1].contains("4096-01-01T00:00:00Z valid current file expired"),
        "{rows:?}"
    );
    assert!(
        rows[2].contains("4096-01-01T00:00:00Z valid invalid key"),
        "{rows:?}"
    );
}

#[test]
fn the_same_id_with_different_names_does_not_keep_the_old_error() {
    let root = setup("names", &format!("{SITES}aliases = ['www.example.com']\n"));
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    let status = json!({"version":1,"sites":[
        {"id":"example.com","state":"retrying","names":["old.example.com"],"missing":[],"error":"old"},
        {"id":"shop","state":"failing","names":["shop.example.com"],"missing":["old.example.com"],"error":"old"}
    ]});
    private(&storage.join("status.json"), status.to_string());
    let (_, crt, key) = issue(&KINDS[0], &["shop.example.com"]);
    private(&storage.join("sites/shop.pem"), key + &crt);
    let rows = table(&root);
    assert_eq!(rows[1], "example.com example.com ordered - waiting -");
    assert!(
        rows[2].ends_with("4096-01-01T00:00:00Z incomplete -"),
        "{rows:?}"
    );
}

#[test]
fn a_valid_status_cannot_replace_a_missing_or_broken_pair() {
    let root = setup("stale", SITES);
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    private(&storage.join("sites/shop.pem"), "private line");
    let status = json!({"version":1,"sites":[
        {"id":"example.com","state":"valid","names":["example.com"],"missing":[],"expires_at":500},
        {"id":"shop","state":"valid","names":["shop.example.com"],"missing":[],"expires_at":500}
    ]});
    private(&storage.join("status.json"), status.to_string());
    let rows = table(&root);
    assert!(rows[1].contains("ordered - missing"), "{rows:?}");
    assert!(rows[2].contains("ordered - unreadable"), "{rows:?}");
}

#[test]
fn an_alias_only_counts_as_covered_while_its_earlier_certificate_is_there() {
    let root = setup(
        "earlier",
        &format!("{SITES}aliases = ['www.example.com']\n"),
    );
    let storage = root.join("acme");
    fs::create_dir_all(storage.join("sites")).unwrap();
    let (_, crt, key) = issue(&KINDS[0], &["shop.example.com"]);
    private(&storage.join("sites/shop.pem"), key + &crt);
    let status = json!({"version":1,"sites":[
        {"id":"example.com","state":"private"},
        {"id":"shop","state":"valid","names":["shop.example.com","www.example.com"],"missing":[]}
    ]});
    private(&storage.join("status.json"), status.to_string());
    let rows = table(&root);
    assert!(rows[1].contains("invalid status"), "{rows:?}");
    assert!(
        rows[2].contains("4096-01-01T00:00:00Z incomplete"),
        "{rows:?}"
    );
    fs::create_dir(storage.join("earlier")).unwrap();
    let (crt, key) = issue_between(&["www.example.com"], ["20000101000000Z", "30960203040506Z"]);
    private(&storage.join("earlier/shop.pem"), key + &crt);
    assert!(table(&root)[2].ends_with("3096-02-03T04:05:06Z valid -"));
}
