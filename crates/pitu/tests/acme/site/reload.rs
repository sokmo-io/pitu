//! Renewals scheduled before a reload, or already under way.

use std::fs;

use pitu::acme::Manager;

use super::{App, SHOP, Setup, eventually};
use crate::{Faults, history};

fn issued(name: &str) -> (Setup, Manager, Vec<u8>) {
    let setup = Setup::new(name);
    setup.authority.faults(Faults {
        eager: true,
        ..Faults::default()
    });
    let manager = setup.start();
    wait_for_schedule(&setup, 1);
    let first = setup.secured(SHOP).unwrap().0;
    (setup, manager, first)
}

fn renew_at(setup: &Setup) -> u64 {
    setup.status_of("shop")["renew_at"].as_u64().unwrap()
}

fn due(setup: &Setup, at: u64) {
    assert_eq!(setup.authority.count("/order"), 1);
    setup.forward(at - setup.clock.now() + 1);
}

// The first status can reach disk while Pitu is still asking when to renew.
fn wait_for_schedule(setup: &Setup, certificates: usize) {
    setup.wait_for_certificates(certificates);
    let now = setup.clock.now();
    eventually("a renewal schedule", || {
        let saved = history(&setup.storage);
        saved["order"].is_null() && saved["renewal"]["check_at"].as_u64() > Some(now)
    });
}

fn renewed_once(setup: &Setup, manager: Manager, first: &[u8], expected: &str) {
    wait_for_schedule(setup, 2);
    setup.stop(manager);
    assert_eq!(setup.authority.count("/order"), 2);
    assert_eq!(setup.authority.count("/finalize/1"), 1);
    assert_eq!(setup.authority.count("/cert/1"), 1);
    let replaces = setup.authority.orders(|order| order.replaces.clone());
    assert_eq!(replaces, [None, Some("YXV0aG9yaXR5.AQ".into())]);
    let (second, body) = setup.secured(SHOP).unwrap();
    assert_ne!(second, first);
    assert_eq!(body, expected);
}

fn refuse_reload(setup: &Setup) {
    setup.set_line("port", "port = 0");
    fs::write(&setup.config, &*setup.text.borrow()).unwrap();
    let error = setup.proxy.live.reload(&setup.config).unwrap_err();
    assert!(error.to_string().contains("between 1 and 65535"), "{error}");
}

#[test]
fn a_renewal_due_after_a_refused_reload_still_runs() {
    let (setup, manager, first) = issued("renew-after-refusal");
    let at = renew_at(&setup);
    refuse_reload(&setup);
    assert_eq!(renew_at(&setup), at);
    due(&setup, at);
    renewed_once(&setup, manager, &first, "hello");
}

fn during_renewal(name: &str, reload: impl FnOnce(&Setup), expected: &str) {
    let (setup, manager, first) = issued(name);
    setup.authority.state.lock().unwrap().faults.hold = true;
    due(&setup, renew_at(&setup));
    eventually("both challenges of the renewal", || {
        setup.authority.count("/challenge/1/0") == 1 && setup.authority.count("/challenge/1/1") == 1
    });
    reload(&setup);
    let (current, body) = setup.secured(SHOP).unwrap();
    assert_eq!(current, first);
    assert_eq!(body, expected);
    setup.authority.state.lock().unwrap().faults.hold = false;
    renewed_once(&setup, manager, &first, expected);
}

#[test]
fn a_renewal_under_way_at_reload_finishes_once() {
    let next = App::echo("new");
    let change_port = |setup: &Setup| {
        setup.set_line("port", &format!("port = {}", next.port));
        setup.reload();
    };
    during_renewal("renew-during-reload", change_port, "new");
}

#[test]
fn a_renewal_under_way_at_a_refused_reload_finishes_once() {
    during_renewal("renew-during-refusal", refuse_reload, "hello");
}
