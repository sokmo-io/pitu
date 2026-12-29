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
use pitu::live::Live;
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
const EXPIRED_FILE: &str =
    "the certificate has expired (valid until 2021-01-01T00:00:00Z). Replace it and reload Pitu";
const LATER: [&str; 2] = ["20900101000000Z", "20910101000000Z"];
/// Its end comes before its start.
const REVERSED: [&str; 2] = ["20900101000000Z", "20210101000000Z"];

/// A time from now on, in the format of a certificate.
fn in_minutes(minutes: u64) -> String {
    at(SystemTime::now() + Duration::from_secs(minutes * 60))
}

fn at(time: SystemTime) -> String {
    // `Fri, 25 Dec 2026 10:00:00 GMT`
    let text = httpdate::fmt_http_date(time);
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
            .map(|found| found.names().allow("good.example.com"));
        let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
        (certificates, is_good, problems.join("\n"))
    }
}

fn check(file: &Path, folder: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .arg("--check")
        .arg(file)
        .arg("--certificates")
        .arg(folder)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn the_check_names_the_end_of_an_expired_file_and_succeeds() {
    let shop = Shop::new("check-expiry", false);
    shop.store_with(EXPIRED);
    let file = shop.path.join("pitu.toml");
    fs::write(
        &file,
        "[[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 8002\n",
    )
    .unwrap();
    let path = shop.path.join("shop.crt");
    let expected = format!(
        "Browsers refuse the certificate of site shop: {}: {EXPIRED_FILE}\n",
        path.display()
    );
    assert_eq!(check(&file, &shop.path), expected);
}

#[test]
fn the_last_third_of_a_file_warns_at_check_start_and_reload() {
    let shop = Shop::new("last-third", true);
    let now = SystemTime::now();
    let day = Duration::from_secs(86_400);
    let end = at(now + day);
    let pair = issue_between(&[SHOP, GOOD], [&at(now - 5 * day), &end]);
    shop.store(pair.clone());
    assert_eq!(shop.load(&Certificates::default()).2, "");

    // The same certificate supplied by the operator takes precedence over ACME.
    let path = shop.path.join("shop.crt");
    write(&path, 0o644, pair.0);
    write(&shop.path.join("shop.key"), 0o600, pair.1);
    let file = shop.path.join("pitu.toml");
    let config = format!(
        "[acme]\nstorage = '{}/acme'\n[[sites]]\nid = 'shop'\nhost = '{SHOP}'\naliases = ['{GOOD}']\nport = 8002\n",
        shop.path.display()
    );
    fs::write(&file, config).unwrap();
    let warning = check(&file, &shop.path);
    let (live, start) = Live::with_certificates(shop.config, shop.folder).unwrap();
    assert!(live.current().certificates().find(SHOP).is_some());
    let reload = live.reload(&file).unwrap();
    assert!(live.current().certificates().find(GOOD).is_some());
    let end = format!(
        "{}-{}-{}T{}:{}:{}Z",
        &end[..4],
        &end[4..6],
        &end[6..8],
        &end[8..10],
        &end[10..12],
        &end[12..14]
    );
    let expected = format!(
        "Site shop: {}: the certificate expires at {end}. Renew it and reload Pitu",
        path.display()
    );
    let file_name = file.display();
    let advice = format!(
        "{file_name}:5:8: advice: Pitu cannot get a public certificate for {SHOP}. Use a public name you control.\n\
         {file_name}:6:12: advice: Pitu cannot get a public certificate for {GOOD}. Use a public name you control.\n"
    );
    assert_eq!(warning, format!("{advice}{expected}\n"));
    for problems in [start, reload.problems] {
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].to_string(), expected);
    }
    // A fresh six-day certificate clears the warning.
    let (certificate, key) = issue_between(&[SHOP, GOOD], [&at(now - day), &at(now + 5 * day)]);
    write(&path, 0o644, certificate);
    write(&shop.path.join("shop.key"), 0o600, key);
    assert_eq!(live.reload(&file).unwrap().problems, []);
    assert_eq!(check(&file, &shop.path), advice);
}

#[test]
fn a_certificate_outside_its_dates_does_not_replace_a_good_one() {
    let shop = Shop::new("dates", false);
    shop.store_good();
    let (good, is_good, problems) = shop.load(&Certificates::default());
    assert_eq!((is_good, problems.as_str()), (Some(true), ""));
    for (dates, reason) in [
        (EXPIRED, EXPIRED_FILE),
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

const THREE: &str = "[[sites]]\nid = 'shop'\nhost = 'a.example.com'\n\
    aliases = ['b.example.com', 'c.example.com']\nport = 8002\n";

/// Which certificate each of the three names has, by the number of names that it covers.
fn covers(certificates: &Certificates) -> [usize; 3] {
    let names = ["a.example.com", "b.example.com", "c.example.com"];
    names.map(|name| {
        let found = certificates.find(name);
        found.map_or(0, |found| {
            names
                .iter()
                .filter(|name| found.names().allow(name))
                .count()
        })
    })
}

#[test]
fn a_name_that_a_new_certificate_lacks_keeps_an_earlier_one() {
    const NAMES: [&str; 3] = ["a.example.com", "b.example.com", "c.example.com"];
    for (test, automatic) in [("fewer", false), ("fewer-automatic", true)] {
        let mut shop = Shop::new(test, automatic);
        let acme = shop.automatic.as_ref();
        let storage = acme.map_or_else(String::new, |_| {
            format!("[acme]\nstorage = '{}'\n", shop.path.join("acme").display())
        });
        let of = |sites: &str| Config::parse(&(storage.clone() + sites)).unwrap();
        shop.config = of(THREE);
        let mut last = Certificates::default();
        let earlier = shop.path.join("acme/earlier");
        let mut all = String::new();
        for (count, expected) in [(3, [3, 3, 3]), (2, [2, 2, 3]), (1, [1, 2, 3])] {
            let new = issue(&NAMES[..count]);
            if automatic {
                // As Pitu does it before a new one takes its place.
                fs::create_dir_all(&earlier).unwrap();
                write(&earlier.join("shop.pem"), 0o600, &all);
                all.insert_str(0, &saved(new.clone()));
            }
            shop.store(new);
            // Also at the next reload, with the same files.
            for _ in 0..2 {
                let (next, _, problems) = shop.load(&last);
                assert_eq!(covers(&next), expected, "{test}: {problems}");
                // Pitu takes care of its own ones without the operator.
                let is_told = problems.contains("Site shop keeps an earlier certificate for ");
                assert_eq!(is_told, count < 3 && !automatic, "{problems}");
                assert!(!problems.contains("no HTTPS"), "{problems}");
                last = next;
            }
        }
        // A name that the operator takes away is gone.
        let fewer = "[[sites]]\nid = 'shop'\nhost = 'a.example.com'\n\
            aliases = ['b.example.com']\nport = 8002\n";
        shop.config = of(fewer);
        let (without, ..) = shop.load(&last);
        assert_eq!(covers(&without), [1, 2, 0], "{test}");
        shop.config = of(THREE);
        let (back, _, problems) = shop.load(&without);
        // If it comes back, it uses what Pitu saved. For files of the operator, Pitu saves
        // nothing.
        let again = if automatic { 3 } else { 0 };
        assert_eq!(covers(&back), [1, 2, again], "{test}: {problems}");
        // One that covers all names replaces every other one.
        shop.store(issue(&NAMES));
        assert_eq!(covers(&shop.load(&last).0), [3, 3, 3], "{test}");
    }
}

#[test]
fn a_site_keeps_eight_earlier_certificates_at_most() {
    let mut shop = Shop::new("eight", false);
    let names: Vec<_> = (0..10)
        .map(|number| format!("n{number}.example.com"))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let config = format!(
        "[[sites]]\nid = 'shop'\nhost = '{}'\naliases = ['{}']\nport = 8002\n",
        names[0],
        names[1..].join("', '")
    );
    shop.config = Config::parse(&config).unwrap();
    let mut last = Certificates::default();
    for count in (1..=10).rev() {
        shop.store(issue(&names[..count]));
        last = shop.load(&last).0;
    }
    // The oldest one goes first.
    let found = names.iter().map(|name| last.find(name).is_some());
    assert!(found.eq((0..10).map(|number| number < 9)));
}

#[test]
fn a_broken_file_with_earlier_certificates_is_named() {
    let shop = Shop::new("broken", true);
    let folder = shop.path.join("acme/earlier");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("shop.pem");
    shop.store(issue(&["shop.example.com"]));
    let (certificate, key) = issue(&["good.example.com"]);
    let good = key + &certificate;
    let (_, other_key) = issue(&["good.example.com"]);
    for (mode, content, reason) in [
        (0o600, String::new(), None),
        (0o600, "nothing".to_owned(), None),
        (0o600, format!("{good}{good}"), Some("")),
        (0o644, good.clone(), Some("other users can use this key")),
        (
            0o600,
            format!("{good}{other_key}"),
            Some("no valid PEM certificate"),
        ),
        (0o600, other_key + &certificate, Some("does not belong")),
        (0o600, "x".repeat(3 << 20), Some("larger than 2304 KiB")),
    ] {
        write(&file, mode, &content);
        let (found, _, problems) = shop.load(&Certificates::default());
        assert!(found.find("shop.example.com").is_some(), "{problems}");
        let is_used = found.find("good.example.com").is_some();
        assert_eq!(is_used, reason == Some(""), "{problems}");
        let reason = reason.filter(|reason| !reason.is_empty());
        let start = format!(
            "Site shop has no HTTPS for good.example.com: {}",
            file.display()
        );
        assert_eq!(problems.starts_with(&start), reason.is_some(), "{problems}");
        assert!(problems.contains(reason.unwrap_or_default()), "{problems}");
    }
}

#[test]
fn an_earlier_certificate_is_used_until_it_ends() {
    let shop = Shop::new("ends", false);
    let names = ["shop.example.com", "good.example.com"];
    let end = SystemTime::now() + Duration::from_secs(3);
    shop.store(issue_between(&names, ["20200101000000Z", &at(end)]));
    let (last, ..) = shop.load(&Certificates::default());
    shop.store(issue(&names[..1]));
    let (next, _, problems) = shop.load(&last);
    assert!(next.find("good.example.com").is_some(), "{problems}");
    let left = end.duration_since(SystemTime::now()).unwrap_or_default();
    std::thread::sleep(left + Duration::from_secs(2));
    assert!(next.find("good.example.com").is_none());
    assert!(next.find("shop.example.com").is_some());
    // One that has ended is not kept either.
    let (_, _, problems) = shop.load(&last);
    let expected = "Site shop has no HTTPS for good.example.com: ";
    assert!(problems.starts_with(expected), "{problems}");
}

#[test]
fn a_problem_of_the_last_certificate_is_not_blamed_on_the_new_file() {
    let shop = Shop::new("blame", false);
    shop.store(issue(&["shop.example.com"]));
    let (last, ..) = shop.load(&Certificates::default());
    // It covers more, but nobody can use it.
    let both = ["shop.example.com", "good.example.com"];
    shop.store(issue_between(&both, EXPIRED));
    let (_, _, problems) = shop.load(&last);
    let file = shop.path.join("shop.crt");
    let expected = format!(
        "Site shop keeps its last certificate: {}: {EXPIRED_FILE}\n\
         Site shop has no HTTPS for good.example.com: its last certificate is for other names",
        file.display()
    );
    assert_eq!(problems, expected);
    // The same for its dates.
    let shop = Shop::new("blame-dates", false);
    shop.store_with(EXPIRED);
    let (last, ..) = shop.load(&Certificates::default());
    write(&shop.path.join("shop.crt"), 0o644, "nothing");
    let (_, _, problems) = shop.load(&last);
    let expected = "Browsers refuse the certificate of site shop: its last certificate has expired";
    assert!(problems.ends_with(expected), "{problems}");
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

/// A certificate with its key, as Pitu saves it.
fn saved((certificate, key): (String, String)) -> String {
    key + &certificate
}

#[test]
fn an_earlier_certificate_takes_over_when_its_name_is_the_only_one() {
    let names = ["shop.example.com", "good.example.com"];
    for (test, automatic, is_cold) in [
        ("left", false, false),
        ("left-automatic", true, false),
        ("left-cold", true, true),
    ] {
        let mut shop = Shop::new(test, automatic);
        shop.store_good();
        let (last, ..) = shop.load(&Certificates::default());
        if automatic {
            let folder = shop.path.join("acme/earlier");
            fs::create_dir(&folder).unwrap();
            write(&folder.join("shop.pem"), 0o600, saved(issue(&names)));
        }
        shop.store(issue(&names[..1]));
        let (mut last, _, problems) = shop.load(&last);
        assert!(last.find("good.example.com").is_some(), "{problems}");
        // Now the site has only the name that the new certificate lacks.
        let storage = shop.path.join("acme");
        let mut config = String::new();
        if automatic {
            config = format!("[acme]\nstorage = '{}'\n", storage.display());
        }
        config += "[[sites]]\nid = 'shop'\nhost = 'good.example.com'\nport = 8002\n";
        shop.config = Config::parse(&config).unwrap();
        if is_cold {
            last = Certificates::default();
        }
        // Also at the next reload.
        for _ in 0..2 {
            let (next, _, problems) = shop.load(&last);
            assert!(
                next.find("good.example.com").is_some(),
                "{test}: {problems}"
            );
            assert!(next.find("shop.example.com").is_none(), "{test}");
            last = next;
        }
    }
}

#[test]
fn a_name_gets_the_earlier_certificate_that_lasts_longest() {
    let mut shop = Shop::new("longest", false);
    shop.config = Config::parse(THREE).unwrap();
    let names = ["a.example.com", "b.example.com", "c.example.com"];
    let start = "20200101000000Z";
    shop.store(issue_between(&names, [start, "20900101000000Z"]));
    let (last, ..) = shop.load(&Certificates::default());
    shop.store(issue_between(&names[..2], [start, "20800101000000Z"]));
    let (last, ..) = shop.load(&last);
    shop.store(issue_between(&names[..1], [start, "20900101000000Z"]));
    let (last, _, problems) = shop.load(&last);
    // The second one ends first, so it is no help for the second name.
    assert_eq!(covers(&last), [1, 3, 3], "{problems}");
}

#[test]
fn eight_earlier_certificates_of_any_allowed_size_can_be_read() {
    let mut shop = Shop::new("large", true);
    let names: Vec<_> = (0..9)
        .map(|number| format!("n{number}.example.com"))
        .collect();
    let config = format!(
        "[acme]\nstorage = '{}'\n[[sites]]\nid = 'shop'\nhost = '{}'\naliases = ['{}']\nport = 8002\n",
        shop.path.join("acme").display(),
        names[0],
        names[1..].join("', '")
    );
    shop.config = Config::parse(&config).unwrap();
    shop.store(issue(&[&names[0]]));
    let folder = shop.path.join("acme/earlier");
    fs::create_dir(&folder).unwrap();
    let large = |name: &String| {
        let mut text = saved(issue(&[name]));
        text.push_str(&"-\n".repeat((256 * 1024 - text.len()) / 2));
        text
    };
    // While a new certificate takes its place, there is one more than eight.
    let all: String = names.iter().map(large).collect();
    write(&folder.join("shop.pem"), 0o600, all);
    let (found, _, problems) = shop.load(&Certificates::default());
    for name in &names {
        assert!(found.find(name).is_some(), "{name}: {problems}");
    }
}

/// The shop with other names, of which the first one is its host.
fn with_names(shop: &mut Shop, names: &[&str]) {
    let storage = shop.path.join("acme");
    let acme = shop.automatic.as_ref();
    let acme = acme.map(|_| format!("[acme]\nstorage = '{}'\n", storage.display()));
    let (acme, host) = (acme.unwrap_or_default(), names[0]);
    let aliases: Vec<_> = names[1..].iter().map(|name| format!("'{name}'")).collect();
    let aliases = aliases.join(", ");
    let site = format!("id = 'shop'\nhost = '{host}'\naliases = [{aliases}]\nport = 8002\n");
    shop.config = Config::parse(&format!("{acme}[[sites]]\n{site}")).unwrap();
}

fn store_earlier(shop: &Shop, certificate: (String, String)) {
    let folder = shop.path.join("acme/earlier");
    fs::create_dir_all(&folder).unwrap();
    write(&folder.join("shop.pem"), 0o600, saved(certificate));
}

const SHOP: &str = "shop.example.com";
const GOOD: &str = "good.example.com";

#[test]
fn an_earlier_certificate_that_took_over_is_used_until_it_ends() {
    let end = SystemTime::now() + Duration::from_secs(4);
    let end_text = at(end);
    let short = |names: &[&str]| issue_between(names, ["20200101000000Z", &end_text]);
    let mut all = Vec::new();
    for (test, automatic) in [("took-over", false), ("took-over-automatic", true)] {
        let mut shop = Shop::new(test, automatic);
        shop.store(short(&[SHOP, GOOD]));
        let (last, ..) = shop.load(&Certificates::default());
        shop.store(issue(&[SHOP]));
        let (last, ..) = shop.load(&last);
        with_names(&mut shop, &[GOOD]);
        let (first, _, problems) = shop.load(&last);
        assert!(first.find(GOOD).is_some(), "{test}: {problems}");
        // Also through later reloads.
        let (second, ..) = shop.load(&first);
        let (third, ..) = shop.load(&second);
        all.extend([(test, 1, first), (test, 2, second), (test, 3, third)]);
    }
    // The current file is gone, and the earlier one is there.
    let shop = Shop::new("took-over-cold", true);
    store_earlier(&shop, short(&[GOOD]));
    let (cold, _, problems) = shop.load(&Certificates::default());
    assert!(cold.find(GOOD).is_some(), "{problems}");
    all.push(("cold", 1, cold));
    let left = end.duration_since(SystemTime::now()).unwrap_or_default();
    std::thread::sleep(left + Duration::from_secs(2));
    for (test, reload, certificates) in all {
        assert!(certificates.find(GOOD).is_none(), "{test} {reload}");
    }
}

#[test]
fn a_valid_earlier_certificate_goes_before_one_outside_its_dates() {
    const OTHER: &str = "other.example.com";
    // The operator replaces the files, and changes the names of the site.
    let mut shop = Shop::new("before-expired", false);
    with_names(&mut shop, &[SHOP, GOOD, OTHER]);
    // The end of the earlier certificate must not be reported as the end of the file.
    let end = in_minutes(24 * 60);
    shop.store(issue_between(&[SHOP, GOOD, OTHER], [EXPIRED[0], &end]));
    let (last, ..) = shop.load(&Certificates::default());
    shop.store(issue(&[SHOP]));
    let (last, ..) = shop.load(&last);
    with_names(&mut shop, &[GOOD, OTHER]);
    shop.store(issue_between(&[GOOD], EXPIRED));
    let (found, _, problems) = shop.load(&last);
    let names = found.find(GOOD).unwrap().names();
    assert!(names.allow(OTHER), "{problems}");
    let expected = format!(
        "Site shop keeps an earlier certificate for {GOOD}, {OTHER}: {}: {EXPIRED_FILE}",
        shop.path.join("shop.crt").display()
    );
    assert_eq!(problems, expected);

    // The same after a restart, for one of the names of the certificate.
    let shop = Shop::new("before-expired-cold", true);
    shop.store(issue_between(&[SHOP, GOOD], EXPIRED));
    store_earlier(&shop, issue(&[GOOD]));
    let (found, _, problems) = shop.load(&Certificates::default());
    let covers = |host: &str, name| found.find(host).unwrap().names().allow(name);
    assert!(!covers(GOOD, SHOP), "{problems}");
    // Without a valid one it is used.
    assert!(covers(SHOP, SHOP) && !covers(SHOP, GOOD), "{problems}");
}

#[test]
fn an_earlier_certificate_works_without_the_current_file() {
    for (test, current) in [("no-current", None), ("broken-current", Some("nothing"))] {
        let shop = Shop::new(test, true);
        let file = shop.path.join("acme/sites/shop.pem");
        if let Some(text) = current {
            write(&file, 0o600, text);
        }
        assert!(shop.load(&Certificates::default()).0.find(GOOD).is_none());
        store_earlier(&shop, issue(&[GOOD]));
        let (found, _, problems) = shop.load(&Certificates::default());
        assert!(found.find(GOOD).is_some(), "{test}: {problems}");
        assert!(found.find(SHOP).is_none(), "{test}");
        let expected = current.map(|_| {
            format!(
                "Site shop keeps an earlier certificate for {GOOD}: {}: there must be exactly \
                 one PEM private key in it",
                file.display()
            )
        });
        assert_eq!(problems, expected.unwrap_or_default(), "{test}");
    }
}
