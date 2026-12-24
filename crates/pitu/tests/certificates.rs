//! Certificates on disk: what is used, what is refused, and what is said about
//! it.

mod issue;

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::tls::Certificates;

use crate::issue::{KINDS, Kind, issue_between};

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

/// Years in which a certificate is good, but not today.
const EXPIRED: [&str; 2] = ["20200101000000Z", "20210101000000Z"];
const LATER: [&str; 2] = ["20900101000000Z", "20910101000000Z"];
/// Its end comes before its start.
const REVERSED: [&str; 2] = ["20900101000000Z", "20210101000000Z"];

/// A time from now on, in the format of a certificate.
fn in_minutes(minutes: u64) -> String {
    // `Fri, 25 Dec 2026 10:00:00 GMT`
    let text = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(minutes * 60));
    let months = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = months.find(&text[8..11]).unwrap() / 3 + 1;
    let time = text[17..25].replace(':', "");
    format!("{}{month:02}{}{time}Z", &text[12..16], &text[5..7])
}

/// The folder of a shop with two names. The good certificate covers both, and one with
/// other dates covers only the first. So the second name tells which one is in use.
struct Shop {
    config: Config,
    folder: Folder,
    path: PathBuf,
    /// One file for both, as Pitu saves what it gets from an issuer.
    automatic: Option<PathBuf>,
}

impl Shop {
    fn new(test: &str, automatic: bool) -> Self {
        let path = folder(test);
        let storage = path.join("acme");
        let mut config = String::new();
        if automatic {
            fs::create_dir_all(storage.join("sites")).unwrap();
            config = format!("[acme]\nstorage = '{}'\n", storage.display());
        }
        config += "[[sites]]\nid = 'shop'\nhost = 'shop.example.com'\n\
            aliases = ['good.example.com']\nport = 8002\n";
        Self {
            config: Config::parse(&config).unwrap(),
            folder: Folder::new(path.clone()).unwrap(),
            automatic: automatic.then(|| storage.join("sites/shop.pem")),
            path,
        }
    }

    fn store(&self, (certificate, key): (String, String)) {
        if let Some(file) = &self.automatic {
            write(file, 0o600, certificate + &key);
        } else {
            write(&self.path.join("shop.crt"), 0o644, certificate);
            write(&self.path.join("shop.key"), 0o600, key);
        }
    }

    fn store_good(&self) {
        self.store(issue(&["shop.example.com", "good.example.com"]));
    }

    fn store_with(&self, dates: [&str; 2]) {
        self.store(issue_between(&["shop.example.com"], dates));
    }

    /// Whether the good one is in use, if any is, and what is said about it.
    fn load(&self, last: &Certificates) -> (Certificates, Option<bool>, String) {
        let (certificates, problems) = self.folder.load(&self.config, last);
        let is_good = certificates
            .find("shop.example.com")
            .map(|_| certificates.find("good.example.com").is_some());
        let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
        (certificates, is_good, problems.join("\n"))
    }
}

#[test]
fn a_certificate_outside_its_dates_does_not_replace_a_good_one() {
    let shop = Shop::new("dates", false);
    shop.store_good();
    let (good, is_good, problems) = shop.load(&Certificates::default());
    assert_eq!((is_good, problems.as_str()), (Some(true), ""));
    for (dates, reason) in [
        (EXPIRED, "the certificate has expired"),
        (LATER, "the certificate is not valid yet"),
    ] {
        shop.store_with(dates);
        let (after, is_good, problems) = shop.load(&good);
        assert_eq!(is_good, Some(true), "{problems}");
        let file = shop.path.join("shop.crt");
        let start = "Site shop keeps its last certificate";
        let expected = format!("{start}: {}: {reason}", file.display());
        assert_eq!(problems, expected);
        // Also at the next reload, with the same files.
        assert_eq!(shop.load(&after).1, Some(true));

        // Without a better one it is used, so that the redirect to HTTPS stays.
        let (cold, is_good, problems) = shop.load(&Certificates::default());
        assert_eq!(is_good, Some(false));
        let refused = "Browsers refuse the certificate of site shop: ";
        assert!(problems.contains(refused), "{problems}");
        assert!(problems.ends_with(reason), "{problems}");
        // The last one is no better here.
        let (_, is_good, problems) = shop.load(&cold);
        assert_eq!(is_good, Some(false));
        assert!(problems.contains(refused), "{problems}");
        assert!(!problems.contains("keeps"), "{problems}");
    }
    // A good one replaces another good one, and one with other dates.
    shop.store(issue(&["shop.example.com"]));
    assert_eq!(shop.load(&good).1, Some(false));
    shop.store_with(EXPIRED);
    let (cold, ..) = shop.load(&Certificates::default());
    shop.store_good();
    assert_eq!(shop.load(&cold).1, Some(true));
}

#[test]
fn dates_that_cannot_be_read_do_not_replace_a_good_certificate() {
    for (test, automatic) in [("no-dates", false), ("no-dates-automatic", true)] {
        let shop = Shop::new(test, automatic);
        shop.store_good();
        let (good, ..) = shop.load(&Certificates::default());
        shop.store_with(REVERSED);
        let (_, is_good, problems) = shop.load(&good);
        assert_eq!(is_good, Some(true), "{problems}");
        let start = "Site shop keeps its last certificate: ";
        assert!(problems.starts_with(start), "{problems}");
        let end = "its dates cannot be read";
        assert!(problems.ends_with(end), "{problems}");
        // Without a better one it is used.
        let (_, is_good, _) = shop.load(&Certificates::default());
        assert_eq!(is_good, Some(false));
    }
}

#[test]
fn an_automatic_certificate_outside_its_dates_does_not_replace_a_good_one() {
    let shop = Shop::new("automatic", true);
    shop.store_good();
    let (good, is_good, problems) = shop.load(&Certificates::default());
    assert_eq!((is_good, problems.as_str()), (Some(true), ""));
    // Another copy of the folder came back, for example.
    for (dates, reason) in [
        (EXPIRED, "the certificate has expired"),
        (LATER, "the certificate is not valid yet"),
    ] {
        shop.store_with(dates);
        let (_, is_good, problems) = shop.load(&good);
        assert_eq!(is_good, Some(true), "{problems}");
        let start = "Site shop keeps its last certificate: ";
        assert!(problems.starts_with(start), "{problems}");
        assert!(problems.ends_with(reason), "{problems}");
        assert_eq!(shop.load(&Certificates::default()).1, Some(false));
    }
}

/// An order accepts a certificate that starts within five minutes, because the clock of
/// this server can be slow. Loading it has to agree. For uploaded files there is no
/// order, and the operator can send the signal again.
#[test]
fn only_an_automatic_certificate_may_start_a_little_later() {
    for (test, automatic, minutes, keeps) in [
        ("soon-automatic", true, 3, false),
        ("late-automatic", true, 10, true),
        ("soon", false, 3, true),
    ] {
        let shop = Shop::new(test, automatic);
        shop.store_good();
        let (good, ..) = shop.load(&Certificates::default());
        shop.store_with([&in_minutes(minutes), LATER[1]]);
        let (_, is_good, problems) = shop.load(&good);
        assert_eq!(is_good, Some(keeps), "{test}: {problems}");
    }
}

#[test]
fn a_last_certificate_for_other_names_is_not_kept() {
    let mut shop = Shop::new("moved", false);
    shop.store_good();
    let (last, ..) = shop.load(&Certificates::default());
    // The site has another name now, and the last certificate is no help for it.
    let moved = "[[sites]]\nid = 'shop'\nhost = 'new.example.com'\nport = 8002\n";
    shop.config = Config::parse(moved).unwrap();
    shop.store(issue_between(&["new.example.com"], EXPIRED));
    let (after, _, problems) = shop.load(&last);
    assert!(after.find("new.example.com").is_some(), "{problems}");
    let start = "Browsers refuse the certificate of site shop: ";
    assert!(problems.starts_with(start), "{problems}");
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
