//! Automatic certificates, from an issuer to a visitor.
//!
//! `authority` is an issuer in this process that can misbehave. `pebble` runs
//! the test server of Let's Encrypt, if there is one.

mod authority;
#[path = "../reasons/mod.rs"]
mod counted;
#[path = "../issue/mod.rs"]
mod issue;
mod pebble;
mod retry;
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
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use authority::{Faults, LIFETIME, Order, Stop};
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
    setup.stop(manager);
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
    setup.stop(manager);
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
    setup.stop(manager);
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
    setup.stop(manager);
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
fn a_certificate_is_used_when_the_note_about_it_cannot_be_saved() {
    let setup = Setup::new("note");
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let _manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    // Pitu writes the note under this name first.
    fs::create_dir(setup.storage.join("sites/.shop.json.new")).unwrap();
    setup.authority.faults(Faults::default());
    let certificate = setup.storage.join("sites/shop.pem");
    eventually("the certificate is saved", || certificate.exists());
    eventually("the certificate is used", || setup.secured(SHOP).is_ok());
}

#[test]
fn a_restart_remembers_the_names_that_were_refused() {
    let (setup, manager) = waiting_after_a_refusal("second-order");
    setup.stop(manager);
    setup.authority.faults(refused(false, None));
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [vec![SHOP, WWW], vec![SHOP]]);
}

/// The clock was ahead by ten days during an attempt that failed, and is right after that.
#[test]
fn a_clock_that_was_ahead_does_not_put_off_the_next_attempt_for_days() {
    for (test, restarts) in [("clock-back", false), ("clock-back-restart", true)] {
        let setup = Setup::new(test);
        setup.authority.faults(Faults {
            busy: Some(HOUR),
            ..Faults::default()
        });
        setup.forward(10 * DAY);
        let mut manager = setup.start();
        eventually("the first failure", || {
            setup.status_of("shop")["failures"] == 1
        });
        setup.authority.faults(Faults::default());
        // The sum starts again at zero after the largest number, so this goes back.
        setup.forward(0_u64.wrapping_sub(10 * DAY));
        if restarts {
            manager = setup.restart(manager);
        }
        setup.pause();
        assert_eq!(setup.status_of("shop")["failures"], 1, "{test}");
        eventually(&format!("{test}: a next attempt that is near"), || {
            let next = setup.status_of("shop")["next_attempt_at"].as_u64();
            next.is_some_and(|next| next <= setup.clock.now() + 30 * HOUR)
        });
        // A later restart does not begin the pause again.
        setup.forward(DAY);
        setup.pause();
        if restarts {
            manager = setup.restart(manager);
        }
        setup.forward(6 * HOUR + 1);
        setup.wait_for_certificates(1);
        drop(manager);
    }
}

#[test]
fn a_name_that_is_refused_at_a_renewal_keeps_its_certificate() {
    let mut setup = Setup::new("fewer");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    let first = setup.secured(WWW).unwrap().0;
    setup.authority.faults(Faults {
        names: HashSet::from([WWW.to_owned()]),
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    setup.wait_until_issued(2);
    let kept = |setup: &Setup| {
        assert_ne!(setup.secured(SHOP).unwrap().0, first);
        // It covers this name for two more days.
        let found = setup.secured(WWW).map(|(certificate, _)| certificate);
        assert_eq!(found, Ok(first.clone()), "{:?}", setup.lines());
    };
    kept(&setup);
    setup.wait_for_line(&format!(
        "Site shop: an earlier certificate stays for {WWW}: "
    ));
    eventually("the status", || {
        setup.status_of("shop")["state"] == "retrying"
    });
    let shop = setup.status_of("shop");
    assert_eq!(shop["names"], serde_json::json!([SHOP, WWW]));
    // The first certificate ends before the new one.
    assert!(shop["expires_at"].as_u64().unwrap() < setup.clock.now() + 3 * DAY);
    setup.stop(manager);
    setup.restart_server();
    kept(&setup);
    // Without the name in the configuration, nobody gets it. It can come back.
    setup.remove_www();
    setup.reload();
    assert!(setup.secured(WWW).is_err());
    setup.set_sites(1);
    setup.reload();
    kept(&setup);
    // The second certificate is no help when a third one lacks the name too.
    let manager = setup.start();
    setup.add_name("new.shop.example.com");
    setup.reload();
    setup.forward(7 * HOUR);
    setup.wait_until_issued(3);
    setup.stop(manager);
    let earlier = setup.storage.join("earlier/shop.pem");
    let text = fs::read_to_string(&earlier).unwrap();
    assert_eq!(text.matches("BEGIN PRIVATE KEY").count(), 1);
    setup.restart_server();
    kept(&setup);
    assert!(setup.secured("new.shop.example.com").is_ok());
    // When the issuer takes the name again, nothing of the first one stays.
    setup.authority.faults(Faults::default());
    let _manager = setup.start();
    let mode = fs::metadata(&earlier).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    setup.forward(2 * DAY);
    setup.wait_until_issued(4);
    assert_ne!(setup.secured(WWW).unwrap().0, first);
    assert!(!earlier.exists());
}

#[test]
fn a_refused_name_is_asked_for_again_before_its_certificate_ends() {
    let setup = Setup::new("refused-soon");
    // Moving the clock does not shorten the wait for a pending challenge.
    let issuer = |faults: Faults| {
        setup.authority.faults(Faults {
            eager: true,
            ..faults
        });
    };
    issuer(Faults::default());
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let first = setup.secured(WWW).unwrap().0;
    let ends = setup.status_of("shop")["expires_at"].as_u64().unwrap();
    issuer(refused(false, None));
    setup.forward(4 * DAY + 60);
    setup.wait_until_issued(2);
    let (mut next, _) = next_and_end(&setup);
    let mut attempts = 0;
    while ends - setup.clock.now() > 5 * HOUR {
        let now = setup.clock.now();
        // A quarter of the time that is left, and up to a quarter of that more.
        assert!(next - now <= (ends - now) * 5 / 16 + 60, "{attempts}");
        let orders = setup.authority.count("/order");
        setup.forward(next - now);
        eventually("the name is asked for", || {
            setup.authority.count("/order") > orders
        });
        (next, _) = next_and_end(&setup);
        let names = setup.authority.orders(|order| order.names.clone());
        assert_eq!(names[orders], [SHOP, WWW]);
        attempts += 1;
    }
    assert!((5..12).contains(&attempts), "{attempts}");
    // There is still time when the issuer takes the name again.
    assert_eq!(setup.secured(WWW).unwrap().0, first);
    issuer(Faults::default());
    setup.forward(next - setup.clock.now());
    setup.wait_until_issued(3);
    assert!(setup.clock.now() < ends);
    assert_ne!(setup.secured(WWW).unwrap().0, first);
}

/// The time of the next attempt and the end of the certificate that ends first, once an
/// attempt is over.
fn next_and_end(setup: &Setup) -> (u64, u64) {
    let time = |name: &str| setup.status_of("shop")[name].as_u64();
    let now = setup.clock.now();
    eventually("the next attempt has a time", || {
        time("next_attempt_at").is_some_and(|next| next > now)
    });
    (
        time("next_attempt_at").unwrap(),
        time("expires_at").unwrap(),
    )
}

/// A certificate for both names, `left` seconds before its end. Pitu was away until then.
fn close_to_the_end(test: &str, left: u64) -> Setup {
    let setup = Setup::new(test);
    let manager = setup.start();
    setup.wait_for_certificates(1);
    setup.stop(manager);
    let ends = setup.status_of("shop")["expires_at"].as_u64().unwrap();
    setup.forward(ends - left - setup.clock.now());
    setup
}

/// Pitu stopped after a renewal without one name, and before it noted that.
#[test]
fn a_restart_asks_as_early_for_a_name_whose_certificate_ends() {
    let setup = close_to_the_end("used-early", 12 * HOUR);
    // With the order for the other name alone, Pitu waits for its check.
    let next = refused_until(Faults {
        hold: true,
        ..refused(false, None)
    });
    setup.authority.faults(Faults {
        next: Some(Box::new(next)),
        ..refused(false, None)
    });
    let manager = setup.start();
    eventually("the name is asked for", || {
        setup.authority.count("/challenge/2/0") == 1
    });
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    setup.authority.faults(refused(false, None));
    setup.wait_until_issued(2);
    fs::remove_dir(&blocked).unwrap();
    let tried = setup.clock.now();
    let _manager = setup.restart(manager);
    let (next, ends) = next_and_end(&setup);
    assert_eq!(setup.authority.count("/order"), 3);
    let left = ends - tried;
    let expected = left / 4 - 60..=left * 5 / 16 + 60;
    assert!(expected.contains(&(next - tried)), "{}", next - tried);
}

/// A certificate for the other name that is an hour old is no reason to wait. But it is
/// not replaced for that, not even if the issuer wants it to be renewed at once.
#[test]
fn a_new_certificate_does_not_hold_up_a_refused_name() {
    let setup = close_to_the_end("refused-young", 4 * HOUR);
    let now = setup.clock.now();
    setup.authority.state.lock().unwrap().window = Some((now - 60, now - 30));
    setup.authority.faults(refused(false, None));
    let _manager = setup.start();
    setup.wait_until_issued(2);
    let names = || setup.authority.orders(|order| order.names.clone());
    let mut expected = vec![vec![SHOP, WWW], vec![SHOP, WWW], vec![SHOP]];
    for _ in 0..2 {
        let ((next, ends), now) = (next_and_end(&setup), setup.clock.now());
        assert!(next < ends);
        let pause = next - now;
        assert!((HOUR - 60..=HOUR * 5 / 4 + 60).contains(&pause), "{pause}");
        assert_eq!(names(), expected);
        setup.forward(pause);
        expected.push(vec![SHOP, WWW]);
        eventually("the name is asked for", || names().len() >= expected.len());
    }
    let ((next, ends), now) = (next_and_end(&setup), setup.clock.now());
    assert_eq!(names(), expected);
    setup.authority.faults(Faults::default());
    setup.forward(next - now);
    setup.wait_until_issued(3);
    assert!(setup.clock.now() < ends);
}

#[test]
fn an_issuer_that_names_a_time_for_one_name_is_left_alone() {
    let setup = close_to_the_end("limited", 4 * HOUR);
    let limited = || Faults {
        limited: Some(12 * HOUR),
        ..refused(false, None)
    };
    setup.authority.faults(limited());
    let mut manager = setup.start();
    setup.wait_until_issued(2);
    // The first attempt gets a certificate for the other name, and the next one nothing.
    for orders in [3, 4] {
        let tried = setup.clock.now();
        // While the answer is still on its way, a restart has to ask again.
        next_and_end(&setup);
        manager = setup.restart(manager);
        let (next, _) = next_and_end(&setup);
        assert!((tried + 12 * HOUR - 60..).contains(&next), "{orders}");
        setup.reload();
        setup.forward(next - 60 - setup.clock.now());
        setup.pause();
        assert_eq!(setup.authority.count("/order"), orders);
        if orders == 4 {
            setup.authority.faults(Faults::default());
        }
        setup.forward(120);
        eventually("the next attempt", || {
            setup.authority.count("/order") == orders + 1
        });
    }
    setup.wait_until_issued(3);
}

/// The issuer names 12 hours for one name, and then an hour for the order of the other one.
#[test]
fn the_longest_time_that_the_issuer_names_counts() {
    let setup = close_to_the_end("limited-twice", 4 * HOUR);
    let limited = |next| Faults {
        limited: Some(12 * HOUR + 60),
        next: Some(Box::new(next)),
        ..refused(false, None)
    };
    let busy = Faults {
        busy: Some(HOUR),
        ..Faults::default()
    };
    setup.authority.faults(limited(limited(busy)));
    let _manager = setup.start();
    setup.wait_for_line("the certificate was not renewed: Too many orders.");
    assert_eq!(setup.authority.count("/order"), 3);
    let (next, _) = next_and_end(&setup);
    assert!(next > setup.clock.now() + 12 * HOUR, "{next}");
    // The log says the same.
    setup.wait_for_line("Next attempt in 12 hours.");
}

#[test]
fn an_earlier_certificate_that_cannot_be_saved_stops_no_renewal() {
    let setup = Setup::new("unsaved-earlier");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let first = setup.secured(WWW).unwrap().0;
    fs::create_dir(setup.storage.join("earlier/shop.pem")).unwrap();
    setup.authority.faults(refused(false, None));
    setup.forward(4 * DAY + 60);
    setup.wait_until_issued(2);
    setup.wait_for_line(&format!(
        "Site shop: an earlier certificate for {WWW} could not be saved: "
    ));
    assert_ne!(setup.secured(SHOP).unwrap().0, first);
    // Pitu still has it in memory.
    assert_eq!(setup.secured(WWW).unwrap().0, first);
}

#[test]
fn an_unusable_folder_for_earlier_certificates_stops_no_site() {
    for (test, is_file) in [("earlier-file", true), ("earlier-open", false)] {
        let setup = Setup::new(test);
        let earlier = setup.storage.join("earlier");
        fs::create_dir_all(&setup.storage).unwrap();
        fs::set_permissions(&setup.storage, fs::Permissions::from_mode(0o700)).unwrap();
        if is_file {
            fs::write(&earlier, "").unwrap();
        } else {
            fs::create_dir(&earlier).unwrap();
            fs::set_permissions(&earlier, fs::Permissions::from_mode(0o777)).unwrap();
        }
        let _manager = setup.start();
        setup.wait_for_certificates(1);
        let first = setup.secured(WWW).unwrap().0;
        let start = "Earlier certificates cannot be saved: ";
        setup.wait_for_line(start);
        setup.authority.faults(refused(false, None));
        setup.forward(4 * DAY + 60);
        setup.wait_until_issued(2);
        setup.wait_for_line(&format!(
            "an earlier certificate for {WWW} could not be saved: "
        ));
        assert_ne!(setup.secured(SHOP).unwrap().0, first, "{test}");
        assert_eq!(setup.secured(WWW).unwrap().0, first, "{test}");
        // Nothing with a key goes where others can write.
        assert!(!earlier.join("shop.pem").exists(), "{test}");
        // It is said again only after a pause.
        let lines = setup.lines();
        let count = lines.iter().filter(|line| line.starts_with(start)).count();
        assert!(count <= 2, "{test}: {lines:?}");
    }
}

#[test]
fn a_lost_certificate_is_ordered_again_while_an_earlier_one_works() {
    let mut setup = Setup::new("lost-current");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    let first = setup.secured(WWW).unwrap().0;
    setup.authority.faults(refused(false, None));
    setup.forward(4 * DAY + 60);
    setup.wait_until_issued(2);
    setup.stop(manager);
    fs::remove_file(setup.storage.join("sites/shop.pem")).unwrap();
    setup.restart_server();
    // The first one covers both names.
    assert_eq!(setup.secured(SHOP).unwrap().0, first);
    assert_eq!(setup.secured(WWW).unwrap().0, first);
    let _manager = setup.start();
    setup.forward(6 * HOUR);
    setup.wait_until_issued(3);
    assert_ne!(setup.secured(SHOP).unwrap().0, first);
    assert_eq!(setup.secured(WWW).unwrap().0, first);
}

#[test]
fn a_certificate_that_took_over_and_ended_serves_no_name_in_the_status() {
    let mut setup = Setup::new("ended");
    let end = SystemTime::now() + Duration::from_secs(4);
    // `Fri, 25 Dec 2026 10:00:00 GMT`
    let text = httpdate::fmt_http_date(end);
    let months = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = months.find(&text[8..11]).unwrap() / 3 + 1;
    let time = text[17..25].replace(':', "");
    let end_text = format!("{}{month:02}{}{time}Z", &text[12..16], &text[5..7]);
    let (certificate, key) = issue::issue_between(&[SHOP, WWW], ["20200101000000Z", &end_text]);
    let earlier = setup.storage.join("earlier");
    fs::create_dir_all(&earlier).unwrap();
    for folder in [&setup.storage, &earlier] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let file = earlier.join("shop.pem");
    fs::write(&file, key + &certificate).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    setup.restart_server();
    setup.authority.faults(Faults {
        down: true,
        ..Faults::default()
    });
    let _manager = setup.start();
    let both = serde_json::json!([SHOP, WWW]);
    eventually("it serves both names", || {
        setup.status_of("shop")["names"] == both
    });
    let left = end.duration_since(SystemTime::now()).unwrap_or_default();
    std::thread::sleep(left + Duration::from_secs(2));
    setup.forward(HOUR);
    eventually("it serves none", || {
        setup.status_of("shop")["missing"] == both
    });
    assert_eq!(setup.status_of("shop")["names"], serde_json::json!([]));
    assert_eq!(setup.status_of("shop")["state"], "failing");
}

fn refused(silent: bool, busy: Option<u64>) -> Faults {
    Faults {
        names: HashSet::from([WWW.to_owned()]),
        silent,
        busy,
        ..Faults::default()
    }
}

/// Refuse one name, and change with the order after that.
fn refused_until(next: Faults) -> Faults {
    Faults {
        next: Some(Box::new(next)),
        ..refused(false, None)
    }
}

/// Pitu waits for the check of its second order, after an issuer refused one name.
fn waiting_after_a_refusal(test: &str) -> (Setup, pitu::acme::Manager) {
    let setup = Setup::new(test);
    setup.authority.faults(refused_until(Faults {
        hold: true,
        ..refused(false, None)
    }));
    let manager = setup.start();
    eventually("the name is asked for", || {
        setup.authority.count("/challenge/1/0") == 1
    });
    (setup, manager)
}

/// Stop Pitu after an issuer refused one name, while it asks for the second order.
fn stopped_before_the_second_order(test: &str) -> Setup {
    let setup = Setup::new(test);
    setup.authority.faults(refused_until(refused(true, None)));
    let manager = setup.start();
    eventually("the second order is asked for", || {
        setup.authority.count("/order") == 2
    });
    setup.stop(manager);
    setup
}

#[test]
fn a_restart_before_the_second_order_remembers_the_names_too() {
    let setup = stopped_before_the_second_order("before-second");
    setup.authority.faults(refused(false, None));
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [vec![SHOP, WWW], vec![SHOP]]);
    let shop = setup.status_of("shop");
    assert_eq!(shop["missing"], serde_json::json!([WWW]));
    assert_eq!(shop["error"], format!("{WWW}: Nobody?answers."));
}

#[test]
fn another_issuer_is_asked_for_all_names() {
    let setup = stopped_before_the_second_order("other-names");
    let other = authority::Authority::start("other-names-new", &setup.clock);
    other.check_at(setup.proxy.address);
    setup.set_issuer(&other.url, &other.file);
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert_eq!(other.orders(|order| order.names.clone()), [[SHOP, WWW]]);
}

#[test]
fn a_restart_does_not_blame_another_issuer_for_a_refused_name() {
    let setup = stopped_before_the_second_order("other-blamed");
    let other = authority::Authority::start("other-blamed-new", &setup.clock);
    other.check_at(setup.proxy.address);
    other.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    setup.set_issuer(&other.url, &other.file);
    let manager = setup.start();
    eventually("the order of the other issuer", || {
        other.count("/challenge/0/0") + other.count("/challenge/0/1") == 2
    });
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    other.faults(Faults::default());
    eventually("a certificate", || other.count("/cert/0") == 1);
    setup.wait_until_issued(1);
    fs::remove_dir(&blocked).unwrap();
    let _manager = setup.restart(manager);
    let shop = setup.status_of("shop");
    assert_eq!(shop["state"], "valid");
    assert_eq!(shop["error"], serde_json::Value::Null);
}

#[test]
fn another_issuer_does_not_wait_for_refused_names() {
    let setup = Setup::new("other-refused");
    setup.authority.faults(Faults {
        names: HashSet::from([WWW.to_owned()]),
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let other = authority::Authority::start("other-refused-new", &setup.clock);
    other.check_at(setup.proxy.address);
    setup.set_issuer(&other.url, &other.file);
    setup.wait_until_issued(2);
    assert_eq!(other.orders(|order| order.names.clone()), [[SHOP, WWW]]);
}

/// An issuer can let a certificate begin long before it was made.
#[test]
fn a_restart_does_not_renew_a_new_certificate_with_an_old_date() {
    let setup = Setup::new("used-old");
    let now = setup.clock.now();
    let faults = |hold| Faults {
        hold,
        dates: Some([now - 2 * DAY, now - 2 * DAY + LIFETIME]),
        ..Faults::default()
    };
    setup.authority.faults(faults(true));
    setup.authority.state.lock().unwrap().window = Some((now - 60, now - 30));
    let manager = setup.start();
    eventually("the order", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    setup.authority.faults(faults(false));
    eventually("a certificate", || setup.secured(SHOP).is_ok());
    setup.pause();
    setup.stop(manager);
    fs::remove_dir(&blocked).unwrap();
    let _manager = setup.start();
    setup.forward(5 * HOUR);
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 1);
    setup.forward(HOUR + 60);
    eventually("the renewal", || setup.authority.count("/order") == 2);
}

#[test]
fn an_attempt_after_a_failure_asks_for_all_names() {
    let setup = stopped_before_the_second_order("failed-names");
    setup.authority.faults(refused(false, Some(60)));
    let _manager = setup.start();
    setup.wait_for_line("there is no certificate yet: ");
    setup.authority.faults(Faults::default());
    setup.forward(HOUR);
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [[SHOP, WWW], [SHOP, WWW]]);
}

#[test]
fn an_attempt_after_one_without_a_good_name_asks_for_all_names() {
    let setup = Setup::new("no-good-name");
    // The issuer finds the second fault only after the first name is gone.
    setup.authority.faults(refused_until(Faults {
        names: HashSet::from([SHOP.to_owned()]),
        ..Faults::default()
    }));
    let _manager = setup.start();
    setup.wait_for_line("there is no certificate yet: ");
    setup.authority.faults(Faults::default());
    setup.forward(HOUR);
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [vec![SHOP, WWW], vec![SHOP], vec![SHOP, WWW]]);
}

/// Restart at this point of the way to a certificate. The issuer refuses one of two names.
/// Returns how many orders there were then, or nothing if the certificate was there.
fn restart_at(stop: Stop) -> Option<usize> {
    let (name, requests) = match stop {
        Stop::Answered(requests) => ("answered", requests),
        Stop::Unanswered(requests) => ("unanswered", requests),
    };
    let setup = Setup::new(&format!("{name}-{requests}"));
    setup.authority.faults(Faults {
        stop: Some(stop),
        ..refused(false, None)
    });
    let manager = setup.start();
    let state = || setup.authority.state.lock().unwrap();
    eventually("the issuer stops", || state().has_stopped);
    let issued = |line: &String| line.contains(": certificate");
    let is_finished = setup.lines().iter().any(issued);
    setup.stop(manager);
    let mut most = 2;
    let begun;
    {
        let state = state();
        assert_eq!(state.requests.len(), requests);
        begun = state.orders.len();
        // Only the issuer knows of an order whose address was still on its way. A name
        // that is refused after a restart gets a second chance, because the check can
        // have begun while nobody was there to answer.
        let is_order = state.requests.last().is_some_and(|last| last == "/order");
        let unknown = is_order && stop == Stop::Unanswered(requests);
        let first = state.orders.len() == 1;
        let missed = state.orders.last().is_some_and(Order::is_checked_soon);
        most += usize::from(unknown || first || missed);
    }
    setup.authority.faults(refused(false, None));
    let _manager = setup.start();
    eventually("a certificate", || setup.secured(SHOP).is_ok());
    setup.pause();
    let names = setup.authority.orders(|order| order.names.clone());
    assert!(names.len() <= most, "{name} {requests}: {names:?}");
    (!is_finished).then_some(begun)
}

#[test]
fn a_restart_at_any_step_costs_no_order() {
    // Request 25 is the last one. It asks when to renew the certificate.
    let steps = (1..=24).flat_map(|step| [Stop::Answered(step), Stop::Unanswered(step)]);
    let reached = std::thread::scope(|scope| {
        let steps: Vec<_> = steps
            .map(|step| scope.spawn(move || restart_at(step)))
            .collect();
        let steps = steps.into_iter().map(|step| step.join().unwrap());
        steps.collect::<Vec<_>>()
    });
    // The steps go from before the first order to behind the second one.
    for step in [Some(0), Some(1), Some(2), None] {
        assert!(reached.contains(&step), "{reached:?}");
    }
}

/// What the issuer knows about its only account.
fn contact(setup: &Setup) -> Vec<String> {
    let state = setup.authority.state.lock().unwrap();
    assert_eq!(state.accounts.len(), 1);
    let contact = state.accounts[0].1.as_array().into_iter().flatten();
    contact
        .map(|one| one.as_str().unwrap().to_owned())
        .collect()
}

/// Pitu stopped when the issuer had its account and Pitu did not know that yet.
fn stopped_at_the_account(test: &str) -> Setup {
    let setup = Setup::new(test);
    setup.authority.faults(Faults {
        // The directory, a nonce and the account.
        stop: Some(Stop::Unanswered(3)),
        ..Faults::default()
    });
    let manager = setup.start();
    eventually("the issuer stops", || {
        setup.authority.state.lock().unwrap().has_stopped
    });
    setup.stop(manager);
    assert_eq!(setup.authority.count("/account"), 1);
    assert_eq!(contact(&setup), ["mailto:admin@example.com"]);
    setup.authority.faults(Faults::default());
    setup
}

#[test]
fn an_account_that_was_there_gets_the_email_address_of_today() {
    for (test, line, expected) in [
        ("no-email", "", &[][..]),
        (
            "other-email",
            "email = 'new@example.com'",
            &["mailto:new@example.com"],
        ),
    ] {
        let setup = stopped_at_the_account(test);
        setup.set_line("email", line);
        setup.reload();
        let _manager = setup.start();
        setup.wait_for_certificates(1);
        assert_eq!(contact(&setup), expected, "{test}");
        // Pitu knows that now, and says it only once.
        setup.forward(4 * DAY + 60);
        setup.wait_for_certificates(2);
        assert_eq!(setup.authority.count("/account/0"), 1, "{test}");
        assert_eq!(setup.authority.count("/account"), 2, "{test}");
    }
}

#[test]
fn an_email_address_that_the_issuer_did_not_take_is_sent_again() {
    let setup = stopped_at_the_account("kept-email");
    setup.authority.faults(Faults {
        contact: true,
        ..Faults::default()
    });
    setup.set_line("email", "");
    setup.reload();
    let _manager = setup.start();
    // The certificate does not wait for it.
    setup.wait_for_certificates(1);
    setup.wait_for_line("the account keeps its email address: ");
    assert_eq!(contact(&setup), ["mailto:admin@example.com"]);
    setup.authority.faults(Faults::default());
    setup.forward(4 * DAY + 60);
    setup.wait_for_certificates(2);
    assert_eq!(contact(&setup), [""; 0]);
}

#[test]
fn an_address_that_the_issuer_refuses_costs_one_registration_for_all_sites() {
    let setup = stopped_at_the_account("refused-email");
    let before = setup.authority.count("/account");
    setup.authority.faults(Faults {
        contact: true,
        ..Faults::default()
    });
    setup.set_sites(6);
    setup.reload();
    let _manager = setup.start();
    setup.wait_for_certificates(6);
    assert_eq!(setup.authority.count("/account"), before + 1);
}

#[test]
fn an_email_address_that_is_removed_is_removed_at_the_issuer() {
    let setup = Setup::new("removed-email");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    // A job that began before the reload goes on with the earlier address.
    setup.pause();
    assert_eq!(contact(&setup), ["mailto:admin@example.com"]);
    setup.set_line("email", "");
    setup.reload();
    setup.forward(4 * DAY + 60);
    setup.wait_for_certificates(2);
    assert_eq!(contact(&setup), [""; 0]);
}

#[test]
fn another_profile_is_asked_for_all_names() {
    let (setup, manager) = waiting_after_a_refusal("refused-by-profile");
    setup.stop(manager);
    setup.set_line("profile", "");
    setup.reload();
    setup.authority.faults(Faults::default());
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [vec![SHOP, WWW], vec![SHOP], vec![SHOP, WWW]]);
    assert!(setup.secured(WWW).is_ok());
}

#[test]
fn an_order_that_cannot_be_saved_is_not_made() {
    let (setup, manager) = waiting("full-disk");
    setup.stop(manager);
    setup.set_line("profile", "");
    setup.reload();
    setup.authority.faults(Faults::default());
    // Pitu writes the note under this name first.
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    let mut manager = setup.start();
    for _ in 0..3 {
        eventually("a failure", || setup.status_of("shop")["failures"] == 1);
        manager = setup.restart(manager);
    }
    assert_eq!(setup.authority.count("/order"), 1);
    fs::remove_dir(&blocked).unwrap();
    setup.forward(15 * 60);
    setup.wait_for_certificates(1);
    assert_eq!(setup.authority.count("/order"), 2);
    drop(manager);
}

#[test]
fn an_open_order_goes_on_only_with_the_same_profile() {
    let short = "profile = 'shortlived'";
    for (test, before, after, is_old, orders) in [
        (
            "to-short",
            "",
            short,
            false,
            &[None, Some("shortlived")][..],
        ),
        ("to-usual", short, "", false, &[Some("shortlived"), None]),
        ("still-short", short, short, false, &[Some("shortlived")]),
        ("still-usual", "", "", false, &[None]),
        // An earlier version did not save the profile.
        ("from-before", "", short, true, &[None]),
    ] {
        let setup = Setup::new(test);
        // A comment, so that there is a line to change.
        setup.set_line("profile", &format!("{before} # profile"));
        setup.reload();
        setup.authority.faults(Faults {
            hold: true,
            ..Faults::default()
        });
        let manager = setup.start();
        eventually("both names are asked for", || {
            setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
        });
        setup.stop(manager);
        if is_old {
            let mut saved = history(&setup.storage);
            let open = saved["order"].as_object_mut().unwrap();
            open.remove("profile");
            let file = setup.storage.join("sites/shop.json");
            fs::write(file, saved.to_string()).unwrap();
        }
        setup.set_line(&format!("{before} # profile"), after);
        setup.reload();
        setup.authority.faults(Faults::default());
        let _manager = setup.start();
        setup.wait_for_certificates(1);
        let profiles = setup.authority.orders(|order| order.profile.clone());
        let profiles: Vec<_> = profiles.iter().map(Option::as_deref).collect();
        assert_eq!(profiles, orders, "{test}");
        let last = format!("/cert/{}", orders.len() - 1);
        assert_eq!(setup.authority.count(&last), 1, "{test}");
    }
}

#[test]
fn an_order_whose_certificate_is_in_use_is_not_the_next_renewal() {
    let setup = Setup::new("used-order");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    eventually("the second order", || {
        setup.authority.count("/challenge/1/0") + setup.authority.count("/challenge/1/1") == 2
    });
    // Pitu cannot note that this order is finished.
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    setup.authority.faults(Faults::default());
    setup.wait_until_issued(2);
    setup.stop(manager);
    fs::remove_dir(&blocked).unwrap();
    let second = setup.secured(SHOP).unwrap().0;
    let _manager = setup.start();
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 2);
    // The issuer forgets old orders, and Pitu does not need this one.
    setup.authority.faults(Faults {
        lost: Some(1),
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    setup.wait_until_issued(3);
    assert_eq!(setup.authority.count("/order"), 3);
    assert_ne!(setup.secured(SHOP).unwrap().0, second);
}

/// The certificate is in use, and Pitu stopped before it noted that and which name the
/// issuer had refused.
#[test]
fn a_restart_finds_a_finished_order_and_its_refused_names() {
    let (setup, manager) = waiting_after_a_refusal("used-part");
    let blocked = setup.storage.join("sites/.shop.json.new");
    fs::create_dir(&blocked).unwrap();
    setup.authority.faults(refused(false, None));
    setup.wait_until_issued(1);
    fs::remove_dir(&blocked).unwrap();
    let _manager = setup.restart(manager);
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 2);
    let shop = setup.status_of("shop");
    assert_eq!(shop["missing"], serde_json::json!([WWW]));
    assert_eq!(shop["error"], format!("{WWW}: Nobody?answers."));
    // The name works now, and Pitu asks for it again about a day after the last time.
    setup.authority.faults(Faults::default());
    setup.forward(12 * HOUR);
    setup.pause();
    assert_eq!(setup.authority.count("/order"), 2);
    setup.forward(2 * DAY);
    eventually("both names", || setup.secured(WWW).is_ok());
    assert_eq!(setup.authority.count("/order"), 3);
}

/// An issuer that checks a name while Pitu is away, and says so after it is back.
#[test]
fn a_check_that_a_restart_interrupted_costs_no_name() {
    let setup = Setup::new("interrupted");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    setup.forward(4 * DAY + 60);
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/1/0") + setup.authority.count("/challenge/1/1") == 2
    });
    setup.stop(manager);
    setup.authority.faults(refused_until(Faults::default()));
    let _manager = setup.start();
    eventually("the late result", || {
        setup.authority.orders(Order::is_refused)[1]
    });
    eventually("the renewal", || setup.authority.count("/cert/2") == 1);
    setup.pause();
    let names = setup.authority.orders(|order| order.names.clone());
    assert_eq!(names, [[SHOP, WWW]; 3]);
    assert!(setup.secured(WWW).is_ok());
}

#[test]
fn a_new_certificate_with_the_dates_of_the_last_one_is_used() {
    let setup = Setup::new("same-dates");
    let now = setup.clock.now();
    let with = |names: &[&str]| Faults {
        names: names.iter().map(|&name| name.to_owned()).collect(),
        dates: Some([now - 10, now - 10 + LIFETIME]),
        ..Faults::default()
    };
    setup.authority.faults(with(&[WWW]));
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert!(setup.secured(WWW).is_err());
    setup.authority.faults(with(&[]));
    setup.forward(2 * DAY);
    eventually("the third order", || setup.authority.count("/cert/2") == 1);
    eventually("both names", || setup.secured(WWW).is_ok());
}

/// From the end of a reload on, nothing comes from the issuer before it.
#[test]
fn a_reload_in_the_last_moment_stops_the_certificate_too() {
    let reload_late = |number: usize| {
        let setup = Setup::new(&format!("late-{number}"));
        let other = authority::Authority::start(&format!("late-new-{number}"), &setup.clock);
        other.faults(refused(true, None));
        setup.authority.faults(Faults {
            hold: true,
            ..Faults::default()
        });
        let _manager = setup.start();
        eventually("both names are asked for", || {
            setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
        });
        setup.prepare_issuer(&other.url, &other.file);
        let [file, unfinished] =
            ["shop.pem", ".shop.pem.new"].map(|name| setup.storage.join("sites").join(name));
        setup.authority.faults(Faults::default());
        let start = std::time::Instant::now();
        while !unfinished.exists() && !file.exists() {
            assert!(start.elapsed().as_secs() < 20, "no certificate");
            std::thread::yield_now();
        }
        setup.reload();
        let before = fs::read(&file).ok();
        setup.pause();
        // Without the content, because it has a key.
        assert!(fs::read(&file).ok() == before, "another file in {number}");
        assert_eq!(setup.secured(SHOP).is_ok(), before.is_some(), "{number}");
    };
    std::thread::scope(|scope| {
        for number in 0..8 {
            scope.spawn(move || reload_late(number));
        }
    });
}

#[test]
fn a_job_ends_when_a_reload_names_another_issuer() {
    let setup = Setup::new("old-issuer");
    let other = authority::Authority::start("new-issuer", &setup.clock);
    other.check_at(setup.proxy.address);
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let _manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    setup.set_issuer(&other.url, &other.file);
    setup.authority.faults(Faults::default());
    eventually("a certificate", || {
        setup.authority.count("/cert/0") + other.count("/cert/0") > 0
    });
    let asked = [&setup.authority, &other].map(|issuer| issuer.count("/cert/0"));
    assert_eq!(asked, [0, 1], "certificates of the old and the new issuer");
    setup.wait_for_certificates(1);
    assert!(setup.secured_by(&other.client, SHOP).is_ok());
    // Nothing failed.
    assert_eq!(setup.lines().len(), 1, "{:?}", setup.lines());
}

/// Pitu waits for the checks of its first order.
fn waiting(test: &str) -> (Setup, pitu::acme::Manager) {
    let setup = Setup::new(test);
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    (setup, manager)
}

#[test]
fn a_job_goes_on_after_a_reload_that_leaves_it_alone() {
    let (setup, _manager) = waiting("same");
    setup.set_sites(1);
    setup.reload();
    setup.pause();
    // A new job would start with that.
    assert_eq!(setup.authority.count("/dir"), 1);
    setup.authority.faults(Faults::default());
    setup.wait_for_certificates(1);
    assert_eq!(setup.authority.count("/order"), 1);
}

#[test]
fn a_job_ends_when_a_reload_names_another_folder() {
    let (setup, _manager) = waiting("old-folder");
    let new = setup.storage.with_extension("new");
    // Left over from an earlier run of the same test.
    let _ = fs::remove_dir_all(&new);
    setup.set_storage(&new);
    setup.reload();
    setup.authority.faults(Faults::default());
    eventually("a certificate", || setup.secured(SHOP).is_ok());
    setup.pause();
    let has_one = [&setup.storage, &new].map(|folder| folder.join("sites/shop.pem").exists());
    assert_eq!(has_one, [false, true], "in the old and the new folder");
}

/// Another folder for certificates, which does not exist yet.
fn another_folder(setup: &Setup) -> PathBuf {
    let new = setup.storage.with_extension("new");
    // Left over from an earlier run of the same test.
    let _ = fs::remove_dir_all(&new);
    new
}

/// What a folder says about the site.
fn history(folder: &Path) -> serde_json::Value {
    let text = fs::read_to_string(folder.join("sites/shop.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Write a file that only Pitu can read, and its folders.
fn put(folder: &Path, name: &str, text: &str) {
    let file = folder.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for folder in [folder, file.parent().unwrap()] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(&file, text).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Copy what a folder has for the site and its account.
fn copy(from: &Path, to: &Path) {
    for part in ["accounts", "sites"] {
        for file in fs::read_dir(from.join(part)).unwrap() {
            let file = file.unwrap();
            let name = format!("{part}/{}", file.file_name().to_string_lossy());
            put(to, &name, &fs::read_to_string(file.path()).unwrap());
        }
    }
}

#[test]
fn a_folder_without_a_usable_certificate_gets_one_after_a_reload() {
    let dates = ["20200101000000Z", "20200201000000Z"];
    let (certificate, key) = issue::issue_between(&[SHOP, WWW], dates);
    let expired = key + &certificate;
    // All but the first folder have the history of a good certificate.
    for (test, saved) in [
        ("empty-folder", None),
        ("lost-in-folder", None),
        ("broken-in-folder", Some("-----BEGIN PRIVATE KEY-----\n")),
        ("expired-in-folder", Some(expired.as_str())),
    ] {
        let setup = Setup::new(test);
        let _manager = setup.start();
        setup.wait_for_certificates(1);
        // No job runs any more. A reload would stop it, and that looks the same.
        setup.pause();
        let first = setup.secured(SHOP).unwrap().0;
        let new = another_folder(&setup);
        if test != "empty-folder" {
            put(
                &new,
                "sites/shop.json",
                &history(&setup.storage).to_string(),
            );
        }
        if let Some(saved) = saved {
            put(&new, "sites/shop.pem", saved);
        }
        setup.set_storage(&new);
        setup.reload();
        // The visitors do not wait for the new one.
        assert!(setup.secured(SHOP).is_ok());
        setup.wait_until_issued(2);
        let in_folder = fs::read_to_string(new.join("sites/shop.pem")).unwrap();
        assert_ne!(Some(in_folder.as_str()), saved, "{test}");
        assert_ne!(setup.secured(SHOP).unwrap().0, first, "{test}");
        setup.pause();
        assert_eq!(setup.authority.count("/order"), 2, "{test}");
    }
}

#[test]
fn a_copy_from_the_middle_of_an_order_gets_the_certificate_too() {
    let (setup, _manager) = waiting("copied-order");
    let new = another_folder(&setup);
    copy(&setup.storage, &new);
    setup.authority.faults(Faults::default());
    setup.wait_for_certificates(1);
    setup.pause();
    let first = setup.secured(SHOP).unwrap().0;
    // The certificate in use has the key of the open order, but it is not in this folder.
    setup.set_storage(&new);
    setup.reload();
    let saved = new.join("sites/shop.pem");
    eventually("the certificate is in the new folder", || saved.exists());
    setup.pause();
    assert_eq!(setup.secured(SHOP).unwrap().0, first);
    // The issuer gave the same one again.
    assert_eq!(setup.authority.count("/order"), 1);
    assert!(history(&new)["order"].is_null());
}

#[test]
fn a_refused_name_keeps_its_certificate_in_another_folder() {
    let mut setup = Setup::new("fewer-in-folder");
    let manager = setup.start();
    setup.wait_for_certificates(1);
    setup.pause();
    let first = setup.secured(WWW).unwrap().0;
    setup.authority.faults(refused(false, None));
    let new = another_folder(&setup);
    setup.set_storage(&new);
    setup.reload();
    setup.wait_until_issued(2);
    setup.stop(manager);
    let told = |line: &String| line.contains("could not be saved");
    assert!(!setup.lines().iter().any(told), "{:?}", setup.lines());
    setup.restart_server();
    assert_ne!(setup.secured(SHOP).unwrap().0, first);
    assert_eq!(setup.secured(WWW).unwrap().0, first);
}

#[test]
fn a_certificate_that_is_only_in_memory_is_reported() {
    let setup = Setup::new("only-in-memory");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    setup.pause();
    let first = setup.secured(WWW).unwrap().0;
    setup.authority.faults(refused(false, None));
    let new = another_folder(&setup);
    fs::remove_dir_all(&setup.storage).unwrap();
    setup.set_storage(&new);
    setup.reload();
    setup.wait_until_issued(2);
    setup.wait_for_line(&format!(
        "Site shop: an earlier certificate for {WWW} could not be saved: "
    ));
    assert_eq!(setup.secured(WWW).unwrap().0, first);
}

#[test]
fn a_folder_that_could_not_be_opened_leaves_no_history_behind() {
    let setup = Setup::new("closed-folder");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    setup.pause();
    let closed = another_folder(&setup);
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o777)).unwrap();
    setup.set_storage(&closed);
    setup.reload();
    setup.wait_for_line("No site can get a certificate: ");
    // Meanwhile the first folder is lost.
    fs::remove_dir_all(&setup.storage).unwrap();
    setup.set_storage(&setup.storage);
    setup.reload();
    setup.wait_until_issued(2);
    assert!(setup.storage.join("sites/shop.pem").exists());
}

#[test]
fn wrong_times_in_another_folder_are_corrected_while_a_job_ends() {
    let (setup, _manager) = waiting("wrong-times");
    let new = another_folder(&setup);
    let dates = ["20200101000000Z", "20400101000000Z"];
    let (certificate, key) = issue::issue_between(&[SHOP, WWW], dates);
    put(&new, "sites/shop.pem", &(key + &certificate));
    let state = serde_json::json!({
        "wanted": [SHOP, WWW],
        "directory": setup.authority.url,
        "issued_at": u64::MAX,
    });
    put(&new, "sites/shop.json", &state.to_string());
    let before = history(&setup.storage);
    setup.set_storage(&new);
    // The first look at the new folder comes before the end of the job for the old one.
    setup.reload();
    eventually("a time that is not in the future", || {
        history(&new)["issued_at"].as_u64() <= Some(setup.clock.now())
    });
    eventually("the status", || new.join("status.json").exists());
    assert_eq!(history(&setup.storage), before);
    assert_eq!(setup.authority.count("/order"), 1);
}

#[test]
fn each_folder_keeps_its_own_history() {
    let setup = Setup::new("two-folders");
    let first = setup.storage.clone();
    let second = another_folder(&setup);
    let window = setup.clock.now() + 4 * DAY;
    setup.authority.state.lock().unwrap().window = Some((window, window + 60));
    let manager = setup.start();
    setup.wait_for_certificates(1);
    eventually("the first folder knows the window", || {
        history(&first)["renewal"]["window"].is_array()
    });
    setup.stop(manager);
    // A restart, so both folders have a certificate whatever a reload does. Only a minute
    // later, because a reload refuses a certificate that begins in more than five.
    setup.forward(60);
    setup.set_storage(&second);
    setup.reload();
    let _manager = setup.start();
    setup.wait_until_issued(2);
    eventually("the second folder knows the window", || {
        history(&second)["renewal"]["window"].is_array()
    });
    setup.pause();
    let facts = |folder: &Path| {
        let history = history(folder);
        let renewal = &history["renewal"];
        [&history["issued_at"], &renewal["id"], &renewal["at"]].map(Clone::clone)
    };
    let before = [&first, &second].map(|folder| facts(folder));
    assert_ne!(before[0][0], before[1][0], "the times of the two orders");
    let asked = || {
        let state = setup.authority.state.lock().unwrap();
        let about = |path: &&String| path.starts_with("/ari/");
        state.requests.iter().filter(about).count()
    };
    for (round, folder) in [&first, &second, &first].into_iter().enumerate() {
        let asked_before = asked();
        setup.set_storage(folder);
        setup.reload();
        // Now Pitu asks the issuer about the renewal, and saves what it knows.
        setup.forward(2 * HOUR);
        eventually("the issuer is asked about the renewal", || {
            asked() > asked_before
        });
        setup.pause();
        let after = [&first, &second].map(|folder| facts(folder));
        assert_eq!(after, before, "round {round}");
    }
    assert_eq!(setup.authority.count("/order"), 2);
}

#[test]
fn a_reload_with_the_same_folder_orders_nothing() {
    let setup = Setup::new("same-folder");
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    setup.pause();
    let before = history(&setup.storage);
    for _ in 0..3 {
        setup.forward(20 * 60);
        setup.reload();
        setup.pause();
    }
    assert_eq!(setup.authority.count("/order"), 1);
    assert_eq!(history(&setup.storage)["issued_at"], before["issued_at"]);
}

#[test]
fn a_job_ends_when_the_operator_brings_a_certificate() {
    let (setup, _manager) = waiting("brought");
    let client = setup.certificates.issue("shop", &[SHOP, WWW]);
    setup.reload();
    setup.authority.faults(Faults::default());
    // Longer than between two looks at a check.
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(setup.authority.count("/finalize/0"), 0);
    assert!(setup.secured_by(&client, SHOP).is_ok());
}

/// A folder from before keeps its mode. Its names are no secret, and its files are.
#[test]
fn a_folder_that_others_can_list_shows_them_no_file() {
    let setup = Setup::new("listed");
    fs::create_dir(&setup.storage).unwrap();
    fs::set_permissions(&setup.storage, fs::Permissions::from_mode(0o755)).unwrap();
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    assert_eq!(mode(&setup.storage), 0o755);
    for entry in fs::read_dir(&setup.storage).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(mode(&path) & 0o077, 0, "{}", path.display());
    }
}

#[test]
fn a_job_ends_when_a_reload_removes_the_table() {
    let setup = Setup::new("no-table");
    setup.authority.faults(Faults {
        hold: true,
        ..Faults::default()
    });
    let _manager = setup.start();
    eventually("both names are asked for", || {
        setup.authority.count("/challenge/0/0") + setup.authority.count("/challenge/0/1") == 2
    });
    setup.set_config(&setup.sites(1));
    setup.reload();
    let requests = || setup.authority.state.lock().unwrap().requests.len();
    let before = requests();
    std::thread::sleep(std::time::Duration::from_secs(5));
    // One can be on its way. A job that goes on sends one every second.
    let after = requests() - before;
    assert!(after <= 1, "{after} requests after the reload");
    assert_eq!(setup.lines(), [""; 0]);
    // With the table again, the open order goes on.
    setup.authority.faults(Faults::default());
    setup.set_sites(1);
    setup.reload();
    setup.wait_for_certificates(1);
    assert_eq!(setup.authority.count("/order"), 1);
}

#[test]
fn a_refused_name_does_not_hide_an_early_renewal() {
    let setup = Setup::new("early-refused");
    let now = setup.clock.now();
    setup.authority.state.lock().unwrap().window = Some((now + 3 * DAY, now + 3 * DAY + 60));
    setup.authority.faults(Faults {
        names: HashSet::from([WWW.to_owned()]),
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    // The issuer has to revoke the certificate.
    setup.authority.state.lock().unwrap().window = Some((now - 60, now - 30));
    setup.forward(HOUR + 60);
    eventually("the new window is known", || {
        setup.status_of("shop")["renew_at"].as_u64().unwrap() < now
    });
    // Two certificates are at least this far apart.
    let next = setup.status_of("shop")["next_attempt_at"].as_u64().unwrap();
    assert!((now + 6 * HOUR..now + 6 * HOUR + 60).contains(&next));
    setup.forward(5 * HOUR);
    setup.wait_until_issued(2);
}

#[test]
fn a_status_file_that_cannot_be_written_stops_no_order() {
    let setup = Setup::new("status-folder");
    fs::create_dir_all(setup.storage.join("status.json")).unwrap();
    fs::set_permissions(&setup.storage, fs::Permissions::from_mode(0o700)).unwrap();
    let about = |line: &&String| line.contains("status.json");
    let reports = || setup.lines().iter().filter(about).count();
    let manager = setup.start();
    setup.wait_for_line("The status of the certificates cannot be written: ");
    eventually("a certificate", || setup.secured(SHOP).is_ok());
    // Once, and not every time that Pitu looks at the sites.
    assert_eq!(reports(), 1);
    setup.stop(manager);
    // While Pitu runs, it can be about to write this file again.
    assert!(!setup.storage.join(".status.json.new").exists());
    let _manager = setup.start();
    eventually("the second report", || reports() == 2);
    fs::remove_dir(setup.storage.join("status.json")).unwrap();
    setup.forward(60);
    eventually("the status", || setup.status_of("shop")["state"] == "valid");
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
        setup.stop(manager);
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

/// caddyserver/certmagic 420.
#[test]
fn many_sites_without_an_email_address_share_one_account() {
    let setup = Setup::with_sites("many-no-email", 6);
    setup.set_line("email", "");
    setup.reload();
    let _manager = setup.start();
    setup.wait_for_certificates(6);
    assert_eq!(setup.authority.count("/account"), 1);
    assert_eq!(contact(&setup), [""; 0]);
}

/// caddyserver/caddy 6732 has a similar fault.
#[test]
fn a_window_that_ends_before_it_begins_changes_nothing() {
    let setup = Setup::new("backwards");
    let now = setup.clock.now();
    let set = |window| setup.authority.state.lock().unwrap().window = Some(window);
    set((now + 3 * DAY, now + 3 * DAY + 600));
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let renew_at = || setup.status_of("shop")["renew_at"].as_u64().unwrap();
    eventually("the window is known", || {
        (now + 3 * DAY..=now + 3 * DAY + 600).contains(&renew_at())
    });
    let renewal = || history(&setup.storage)["renewal"].clone();
    eventually("the window is saved", || renewal()["window"].is_array());
    let (before, planned) = (renewal(), renew_at());
    for window in [(now + DAY, now + 60), (now + 60, now + 60)] {
        set(window);
        setup.forward(7 * HOUR);
        // Pitu saves the time of its next question when it is through with the answer.
        let asked_at = setup.clock.now();
        eventually("the answer is read", || {
            renewal()["check_at"].as_u64() > Some(asked_at)
        });
        let after = renewal();
        for part in ["id", "at", "window"] {
            assert_eq!(after[part], before[part], "{window:?}");
        }
        assert_eq!(renew_at(), planned, "{window:?}");
        assert_eq!(setup.status_of("shop")["failures"], 0, "{window:?}");
    }
    assert_eq!(setup.authority.count("/order"), 1);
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
