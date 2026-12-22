//! Certificates on disk: what is used, what is refused, and what is said about
//! it.

mod issue;

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::tls::Certificates;

use crate::issue::{KINDS, Kind};

const CONFIG: &str = "[[sites]]\nhost = 'example.com'\naliases = ['Example.org']\n\
    redirect_from = ['www.example.com']\nport = 8001\n\
    [[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 8002\n";

/// A new folder with nothing in it.
fn folder(test: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-files"));
    // Left over from an earlier run of the same test.
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    path
}

fn issue(names: &[&str]) -> (String, String) {
    issue_with(&KINDS[0], names)
}

fn issue_with(kind: &Kind, names: &[&str]) -> (String, String) {
    let (_, certificate, key) = issue::issue(kind, names);
    (certificate, key)
}

fn write(path: &Path, mode: u32, content: impl AsRef<[u8]>) {
    let _ = fs::remove_file(path);
    fs::write(path, content).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn load(path: &Path, last: &Certificates) -> (Certificates, Vec<String>) {
    let config = Config::parse(CONFIG).unwrap();
    let folder = Folder::new(path.to_owned()).unwrap();
    let (certificates, problems) = folder.load(&config, last);
    let problems = problems.iter().map(ToString::to_string).collect();
    (certificates, problems)
}

#[test]
fn each_name_gets_the_certificate_of_its_site() {
    let path = folder("names");
    let (first, first_key) = issue(&["example.com", "*.example.com"]);
    write(&path.join("example.com.crt"), 0o644, first);
    write(&path.join("example.com.key"), 0o600, first_key);
    let (shop, shop_key) = issue(&["shop.example.com"]);
    write(&path.join("shop.crt"), 0o644, shop);
    write(&path.join("shop.key"), 0o400, shop_key);
    let (certificates, problems) = load(&path, &Certificates::default());
    let site = certificates.of_site("example.com").unwrap();
    let is_first = |name| {
        certificates
            .find(name)
            .map(|found| Arc::ptr_eq(found, site))
    };
    assert_eq!(is_first("example.com"), Some(true));
    // A wildcard covers one label.
    assert_eq!(is_first("www.example.com"), Some(true));
    // It covers this name too, but the name belongs to the other site.
    assert_eq!(is_first("shop.example.com"), Some(false));
    // No site has these names, so the wildcard does not count.
    assert_eq!(is_first("blog.example.com"), None);
    assert_eq!(is_first(""), None);
    // One alias is not in the certificate. The other names work.
    assert_eq!(is_first("example.org"), None);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let start = "Site example.com has no HTTPS for example.org: ";
    assert!(problems[0].starts_with(start), "{problems:?}");
}

#[test]
fn every_common_type_of_key_works() {
    for kind in &KINDS {
        let path = folder("types");
        let (certificate, key) = issue_with(kind, &["shop.example.com"]);
        write(&path.join("shop.crt"), 0o644, certificate);
        write(&path.join("shop.key"), 0o600, key);
        let (certificates, _) = load(&path, &Certificates::default());
        assert!(certificates.of_site("shop").is_some(), "{kind:?}");
    }
}

/// What a test does to the files of the shop.
type Harm<'a> = &'a dyn Fn(&Path, &Path);

#[test]
#[expect(clippy::too_many_lines, reason = "one table")]
fn a_problem_is_named_without_secrets_and_leaves_the_other_site_alone() {
    let names = ["example.com", "example.org", "www.example.com"];
    let (first, first_key) = issue(&names);
    let (shop, key) = issue(&["shop.example.com"]);
    let (_, other_key) = issue(&["shop.example.com"]);
    let half = key.len() / 2;
    let harms: &[(&str, Harm<'_>)] = &[
        ("it does not exist", &|crt, _| fs::remove_file(crt).unwrap()),
        ("it does not exist", &|_, key| fs::remove_file(key).unwrap()),
        ("mode 0644", &|_, path| write(path, 0o644, &key)),
        ("mode 0640", &|_, path| write(path, 0o640, &key)),
        ("mode 0602", &|_, path| write(path, 0o602, &key)),
        ("mode 0601", &|_, path| write(path, 0o601, &key)),
        ("this is not a file", &|_, path| {
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
        }),
        // Nobody writes to the pipe, so reading it would never end.
        ("this is not a file", &|_, path| {
            fs::remove_file(path).unwrap();
            let made = Command::new("mkfifo").arg(path).status().unwrap();
            assert!(made.success());
        }),
        ("larger than 256 KiB", &|_, path| {
            write(path, 0o600, key.repeat(2_000));
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, "");
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, &key[..half]);
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, key.replace("-----END", "----END"));
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, key.replacen("-----\n", "-----\n*", 1));
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, format!("{key}{other_key}"));
        }),
        ("exactly one PEM private key", &|_, path| {
            write(path, 0o600, &shop);
        }),
        ("not supported", &|_, path| {
            write(path, 0o600, key.replacen("-----\nM", "-----\nN", 1));
        }),
        ("does not belong to the certificate", &|_, path| {
            write(path, 0o600, &other_key);
        }),
        ("no valid PEM certificate", &|path, _| {
            write(path, 0o644, "");
        }),
        ("no valid PEM certificate", &|path, _| {
            write(path, 0o644, shop.replacen("-----\nM", "-----\nN", 1));
        }),
        ("no valid PEM certificate", &|path, _| {
            write(path, 0o644, [0xff; 100]);
        }),
        ("there is a private key in it", &|path, _| {
            write(path, 0o644, format!("{shop}{key}"));
        }),
        ("is for other names", &|path, private| {
            write(path, 0o644, &first);
            write(private, 0o600, &first_key);
        }),
    ];
    for (number, (expected, harm)) in harms.iter().enumerate() {
        let path = folder("harm");
        write(&path.join("example.com.crt"), 0o644, &first);
        write(&path.join("example.com.key"), 0o600, &first_key);
        let [crt, private] = ["shop.crt", "shop.key"].map(|name| path.join(name));
        write(&crt, 0o644, &shop);
        write(&private, 0o600, &key);
        let (before, problems) = load(&path, &Certificates::default());
        assert!(before.of_site("shop").is_some());
        assert_eq!(problems, [""; 0]);
        harm(&crt, &private);
        let (certificates, problems) = load(&path, &Certificates::default());
        assert!(
            certificates.of_site("shop").is_none(),
            "{number}: {expected}"
        );
        assert!(certificates.find("shop.example.com").is_none());
        assert!(certificates.find("example.com").is_some());
        let [problem] = &problems[..] else {
            panic!("{number}: {problems:?}");
        };
        assert!(problem.starts_with("Site shop has no HTTPS"), "{problem}");
        assert!(problem.contains("harm-files/shop."), "{problem}");
        assert!(problem.contains(expected), "{number}: {problem}");
        assert!(!problem.contains('\n'), "{problem}");
        for secret in key.lines().chain(other_key.lines()) {
            let secret = secret.trim_start_matches('*');
            let part = &secret[..secret.len().min(12)];
            assert!(!problem.contains(part), "{number}: {problem}");
        }

        // A running server keeps what worked.
        let (kept, problems) = load(&path, &before);
        assert!(kept.find("shop.example.com").is_some(), "{number}");
        assert_eq!(problems.len(), 1);
        let start = "Site shop keeps its last certificate: ";
        assert!(problems[0].starts_with(start), "{problems:?}");
    }
}

#[test]
fn a_missing_folder_is_one_problem_for_all_sites() {
    let path = folder("missing");
    let (certificate, key) = issue(&["shop.example.com"]);
    write(&path.join("shop.crt"), 0o644, certificate);
    write(&path.join("shop.key"), 0o600, key);
    let (before, _) = load(&path, &Certificates::default());
    fs::remove_dir_all(&path).unwrap();
    let (certificates, problems) = load(&path, &Certificates::default());
    assert!(certificates.find("shop.example.com").is_none());
    let expected = format!(
        "No certificate was read: {}: it does not exist",
        path.display()
    );
    assert_eq!(problems, [expected]);
    let (kept, problems) = load(&path, &before);
    assert!(kept.find("shop.example.com").is_some());
    assert_eq!(problems.len(), 1);
}
