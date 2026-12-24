//! Automatic certificates, from an issuer to a visitor.
//!
//! `authority` is an issuer in this process that can misbehave. `pebble` runs
//! the test server of Let's Encrypt, if there is one.

mod authority;
#[path = "../issue/mod.rs"]
mod issue;
mod pebble;
#[allow(dead_code, reason = "shared with the tests of the server")]
#[path = "../server/secure.rs"]
mod secure;
mod site;
#[allow(dead_code, reason = "shared with the tests of the server")]
#[path = "../server/support.rs"]
mod support;

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use authority::{Faults, LIFETIME};
use site::{SHOP, Setup, WWW};
use support::{eventually, header, status};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

#[test]
fn a_six_day_certificate_is_issued_used_and_renewed() {
    let setup = Setup::new("renewed");
    // The site works before it has a certificate.
    assert_eq!(setup.plain("/").0, 200);
    let mut manager = setup.start();
    setup.wait_for_certificates(1);
    let (first, body) = setup.secured(SHOP).unwrap();
    assert_eq!(body, "hello");
    assert_eq!(setup.secured(WWW).unwrap().0, first);
    let (code, location) = setup.plain("/a?b=c");
    let port = setup.proxy.https.unwrap().port();
    let expected = format!("https://{SHOP}:{port}/a?b=c");
    assert_eq!((code, location), (308, Some(expected)));
    // A challenge that nobody waits for is a path like any other.
    assert_eq!(setup.plain("/.well-known/acme-challenge/token-0-0").0, 308);

    let shop = setup.status_of("shop");
    assert_eq!(shop["state"], "valid");
    assert_eq!(shop["names"], serde_json::json!([SHOP, WWW]));
    let expires = shop["expires_at"].as_u64().unwrap();
    assert!(expires.abs_diff(setup.clock.now() + LIFETIME) < 60);
    let left = expires - shop["renew_at"].as_u64().unwrap();
    // A third of six days, or up to a 24th of them more.
    assert!((2 * DAY..=2 * DAY + 6 * HOUR).contains(&left), "{left}");

    // Nothing happens before that, not even after a restart.
    setup.forward(3 * DAY);
    drop(manager);
    manager = setup.start();
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 1);

    setup.forward(DAY + HOUR);
    setup.wait_for_certificates(2);
    let replaces = setup.authority.orders(|order| order.replaces.clone());
    assert_eq!(replaces, [None, Some("YXV0aG9yaXR5.AQ".into())]);
    let profiles = setup.authority.orders(|order| order.profile.clone());
    assert_eq!(
        profiles,
        [Some("shortlived".into()), Some("shortlived".into())]
    );
    assert_ne!(setup.secured(SHOP).unwrap().0, first);
    let state = setup.authority.state.lock().unwrap();
    assert_eq!(state.accounts.len(), 1);
    assert_eq!(state.accounts[0].1[0], "mailto:admin@example.com");
    drop(manager);
}

#[test]
fn every_file_is_private_and_the_account_survives() {
    let setup = Setup::new("private");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    drop(manager);
    let mut files = 0;
    let mut folders = vec![setup.storage.clone()];
    while let Some(folder) = folders.pop() {
        assert_eq!(mode(&folder), 0o700, "{}", folder.display());
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                assert_eq!(mode(&path), 0o600, "{}", path.display());
                files += 1;
            }
        }
    }
    // The account, the certificate, the state and the status.
    assert_eq!(files, 4);
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_issuer_can_ask_for_an_early_renewal() {
    let setup = Setup::new("early");
    let now = setup.clock.now();
    setup.authority.state.lock().unwrap().window = Some((now + 3 * DAY, now + 3 * DAY + 60));
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    eventually("the window is known", || {
        let renew = setup.status_of("shop")["renew_at"].as_u64().unwrap();
        (now + 3 * DAY..=now + 3 * DAY + 60).contains(&renew)
    });
    // The issuer has to revoke the certificate.
    setup.authority.state.lock().unwrap().window = Some((now - 60, now - 30));
    setup.forward(HOUR + 60);
    eventually("the new window is known", || {
        setup.status_of("shop")["renew_at"].as_u64().unwrap() < now
    });
    // Two certificates in a row for the same names are never closer.
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 1);
    setup.forward(5 * HOUR);
    // The issuer still names the old window, so the new one is due as well.
    setup.wait_until_issued(2);
}

#[test]
fn a_restart_continues_the_open_order() {
    let setup = Setup::new("restart");
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    drop(manager);
    let path = "/.well-known/acme-challenge/token-0-0";
    // Pitu does not wait for this token any more.
    assert_eq!(setup.plain(path).0, 200);
    assert_eq!(setup.app.requests().last().unwrap(), &format!("GET {path}"));
    let saved = fs::read_to_string(setup.storage.join("sites/shop.json")).unwrap();
    assert!(saved.contains("/order/0"), "no open order");

    setup.authority.faults(Faults::default());
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert_eq!(setup.authority.count("/order"), 1);
    assert_eq!(setup.authority.count("/account"), 1);
    assert!(setup.secured(SHOP).is_ok());
}

#[test]
fn a_check_that_nobody_answered_is_not_the_fault_of_the_site() {
    let setup = Setup::new("absent");
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    drop(manager);
    // The issuer checks before Pitu is ready again.
    setup.authority.faults(Faults {
        eager: true,
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.len());
    assert_eq!(names, [2, 2]);
    assert_eq!(setup.lines().len(), 1);
}

#[test]
fn a_certificate_that_could_not_be_saved_is_not_ordered_twice() {
    let setup = Setup::new("unsaved");
    let file = setup.storage.join("sites/shop.pem");
    fs::create_dir_all(&file).unwrap();
    for folder in [&setup.storage, &setup.storage.join("sites")] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _manager = setup.start();
    setup.wait_for_line("there is no certificate yet: ");
    fs::remove_dir(&file).unwrap();
    setup.forward(15 * 60);
    setup.wait_for_certificates(1);
    assert!(setup.secured(SHOP).is_ok());
    assert_eq!(setup.authority.count("/order"), 1);
}

#[test]
fn a_refused_name_does_not_stop_the_others() {
    let setup = Setup::new("refused");
    setup.authority.faults(Faults {
        names: HashSet::from([WWW.to_owned()]),
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert!(setup.secured(SHOP).is_ok());
    assert!(setup.secured(WWW).is_err());
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [vec![SHOP, WWW], vec![SHOP]]);
    let shop = setup.status_of("shop");
    assert_eq!(shop["state"], "retrying");
    assert_eq!(shop["missing"], serde_json::json!([WWW]));
    // The issuer's text has a line break.
    assert_eq!(shop["error"], format!("{WWW}: Nobody?answers."));
    // The old name still redirects, straight to HTTPS.
    let location = setup.plain_of(WWW, "/").1.unwrap();
    assert!(
        location.starts_with(&format!("https://{SHOP}:")),
        "{location}"
    );

    setup.authority.faults(Faults::default());
    setup.forward(20 * HOUR);
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 2);
    setup.forward(11 * HOUR);
    setup.wait_for_certificates(2);
    assert!(setup.secured(WWW).is_ok());
    eventually("nothing is missing", || {
        setup.status_of("shop")["state"] == "valid"
    });
}

#[test]
fn a_busy_issuer_is_left_alone() {
    let setup = Setup::new("busy");
    setup.authority.faults(Faults {
        busy: Some(2 * HOUR),
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_line("there is no certificate yet: Too many orders. Next attempt in 2 hours.");
    setup.authority.faults(Faults::default());
    setup.forward(HOUR + 50 * 60);
    // The operator is impatient, but that changes nothing.
    setup.reload();
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 1);
    setup.forward(15 * 60);
    setup.wait_for_certificates(1);
}

#[test]
fn a_failed_renewal_is_reported_while_there_is_time() {
    let setup = Setup::new("reported");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let first = setup.secured(SHOP).unwrap().0;
    setup.authority.faults(Faults {
        down: true,
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    setup.fail_until_reported();
    setup.wait_for_line("(3 failures in a row)");
    setup.wait_for_line("Please check this site.");
    let left = setup.status_of("shop")["expires_at"].as_u64().unwrap() - setup.clock.now();
    assert!(left > 46 * HOUR, "{left}");
    assert_eq!(setup.secured(SHOP).unwrap().0, first);

    setup.authority.faults(Faults::default());
    setup.forward(HOUR);
    setup.wait_for_certificates(2);
    let shop = setup.status_of("shop");
    assert_eq!(
        (&shop["state"], &shop["failures"]),
        (&"valid".into(), &0.into())
    );
    assert_ne!(setup.secured(SHOP).unwrap().0, first);
}

#[test]
fn wrong_answers_leave_the_site_as_it_is() {
    let setup = Setup::new("wrong");
    let nonsense = |text| Faults {
        nonsense: Some(text),
        ..Faults::default()
    };
    let deep = Box::leak("[".repeat(100_000).into_boxed_str());
    let large = Box::leak("a".repeat(300 * 1024).into_boxed_str());
    let faults = [
        nonsense(""),
        nonsense("<html>\u{1b}[31m</html>"),
        nonsense("{}"),
        nonsense("{\"newNonce\":\"http://127.0.0.1/\",\"newAccount\":\"\",\"newOrder\":\"\"}"),
        nonsense("{\"newNonce\":\"file:///etc/passwd\",\"newAccount\":\"x\",\"newOrder\":\"x\"}"),
        nonsense(deep),
        nonsense(large),
        Faults {
            token: Some("../../etc/passwd"),
            ..Faults::default()
        },
        Faults {
            token: Some(""),
            ..Faults::default()
        },
        Faults {
            other_name: Some("example.net"),
            ..Faults::default()
        },
        Faults {
            nonces: 100,
            ..Faults::default()
        },
    ];
    for (index, fault) in faults.into_iter().enumerate() {
        setup.authority.faults(fault);
        let storage = setup.fresh_storage();
        let manager = setup.start();
        eventually("a failure", || setup.status_of("shop")["failures"] == 1);
        drop(manager);
        assert!(!storage.join("sites/shop.pem").exists(), "{index}");
        assert_eq!(setup.plain("/").0, 200, "{index}");
    }
    for line in setup.lines() {
        assert!(line.bytes().all(|b| (b' '..=b'~').contains(&b)), "{line}");
        assert!(line.len() < 600, "{line}");
    }
}

#[test]
fn an_issuer_can_refuse_nonces_forget_accounts_and_dislike_a_field() {
    let setup = Setup::new("moody");
    setup.authority.faults(Faults {
        nonces: 4,
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    setup.authority.faults(Faults {
        replaced: true,
        forget: true,
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    setup.wait_for_line("Who are you?");
    setup.forward(15 * 60);
    setup.wait_for_certificates(2);
    let replaces = setup.authority.orders(|order| order.replaces.clone());
    assert_eq!(replaces, [None, None]);
    assert_eq!(setup.authority.state.lock().unwrap().accounts.len(), 1);
}

#[test]
fn the_longest_id_can_be_saved() {
    let setup = Setup::new("long-id");
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("long-id-acme.toml");
    setup.reload();
    let text = fs::read_to_string(file).unwrap();
    let with =
        |length: usize| text.replace("id = 'shop'", &format!("id = '{}'", "a".repeat(length)));
    // Its files could not be written, so nobody may choose it.
    assert!(pitu::config::Config::parse(&with(246)).is_err());
    setup.set_config(&with(245));
    setup.reload();
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert!(setup.secured(SHOP).is_ok());
}

#[test]
fn many_sites_share_one_account_and_a_new_site_needs_only_a_reload() {
    let setup = Setup::with_sites("many", 6);
    let _manager = setup.start();
    setup.wait_for_certificates(6);
    assert_eq!(setup.authority.count("/account"), 1);
    setup.set_sites(7);
    setup.reload();
    setup.wait_for_certificates(7);
    for site in 1..7 {
        assert!(setup.secured(&format!("shop{site}.example.com")).is_ok());
    }
}

#[test]
fn certificates_of_the_operator_come_first() {
    let setup = Setup::new("operator");
    let client = setup.certificates.issue("shop", &[SHOP]);
    setup.reload();
    let _manager = setup.start();
    setup.pause();
    setup.forward(DAY);
    setup.pause();
    assert_eq!(setup.authority.state.lock().unwrap().requests, [""; 0]);
    assert!(client.connect(&setup.proxy, SHOP).is_ok());

    // Without them, Pitu gets its own.
    for ending in ["crt", "key"] {
        fs::remove_file(setup.certificates.path().join(format!("shop.{ending}"))).unwrap();
    }
    setup.reload();
    setup.wait_for_certificates(1);
    assert!(setup.secured(SHOP).is_ok());
}

#[test]
fn nothing_is_asked_without_the_table() {
    let setup = Setup::new("without");
    setup.set_config(&setup.sites(1));
    setup.reload();
    let _manager = setup.start();
    setup.pause();
    setup.forward(DAY);
    setup.pause();
    assert_eq!(setup.authority.state.lock().unwrap().requests, [""; 0]);
    assert!(!setup.storage.exists());
    assert_eq!(setup.plain("/").0, 200);
}

#[test]
fn a_challenge_is_answered_with_and_without_a_body() {
    let setup = Setup::new("head");
    let challenges = setup.proxy.live.challenges();
    let _waiting = challenges.wait(SHOP, "abc", "abc.def").unwrap();
    let mut wire = setup.proxy.connect();
    for (method, expected) in [("GET", 200), ("HEAD", 200), ("POST", 200)] {
        wire.send(format!(
            "{method} /.well-known/acme-challenge/abc HTTP/1.1\r\nHost: {SHOP}\r\n\
             Content-Length: 0\r\n\r\n"
        ));
        let head = wire.head().unwrap();
        assert_eq!(status(&head), expected);
        let length: usize = header(&head, "content-length").unwrap().parse().unwrap();
        let body = if method == "HEAD" {
            Vec::new()
        } else {
            wire.exactly(length).unwrap()
        };
        // The application gets a POST like on any other path.
        let expected = [&b"abc.def"[..], b"", b"hello"];
        let index = ["GET", "HEAD", "POST"].iter().position(|m| *m == method);
        assert_eq!(body, expected[index.unwrap()], "{method}");
    }
    assert_eq!(setup.app.requests().len(), 1);
}
