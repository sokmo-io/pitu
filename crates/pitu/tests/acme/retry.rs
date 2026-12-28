//! Retrying an order after a clock correction or a full disk.

use std::fs;

use super::{DAY, Faults, HOUR, Setup, eventually, history};

#[test]
fn the_first_pause_survives_a_clock_correction_and_a_restart() {
    for (name, restart, busy) in [
        ("pause", false, None),
        ("pause-restart", true, None),
        ("pause-busy", false, Some(HOUR)),
        ("pause-busy-restart", true, Some(HOUR)),
    ] {
        let setup = Setup::new(name);
        setup.authority.faults(Faults {
            down: busy.is_none(),
            busy,
            ..Faults::default()
        });
        setup.forward(DAY);
        let manager = setup.start();
        eventually("the first failure", || {
            setup.status_of("shop")["failures"] == 1
        });
        let saved = history(&setup.storage);
        let failed = saved["last_try"].as_u64().unwrap();
        let pause = saved["next_try"].as_u64().unwrap() - failed;
        let manager = if restart {
            setup.stop(manager);
            None
        } else {
            Some(manager)
        };
        setup.authority.faults(Faults::default());
        // One minute passed and the clock lost the extra day.
        setup.forward(60_u64.wrapping_sub(DAY));
        let _manager = manager.unwrap_or_else(|| setup.start());
        eventually("the corrected time is saved", || {
            history(&setup.storage)["last_try"].as_u64().unwrap() <= setup.clock.now()
        });
        let next = history(&setup.storage)["next_try"].as_u64().unwrap();
        if let Some(wait) = busy {
            assert!(next >= failed + wait);
        } else {
            assert!(next <= setup.clock.now() + pause);
        }
        setup.forward(next.saturating_sub(setup.clock.now()));
        setup.wait_for_certificates(1);
    }
}

#[test]
fn an_order_is_saved_when_there_is_room_again() {
    let setup = Setup::new("retry-save");
    let blocked = setup.storage.join("sites/.shop.json.new");
    setup.authority.faults(Faults {
        block_save: Some(blocked.clone()),
        ..Faults::default()
    });
    let manager = setup.start();
    // The job has tried both when it got the order and when it ended.
    eventually("the first failure", || {
        setup.status_of("shop")["failures"] == 1
    });
    assert!(history(&setup.storage)["order"].is_null());
    fs::remove_dir(blocked).unwrap();
    setup.forward(60);
    eventually("the open order is saved", || {
        history(&setup.storage)["order"]["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("/order/0"))
    });
    let _manager = setup.restart(manager);
    setup.forward(15 * 60);
    setup.wait_for_certificates(1);
    assert_eq!(setup.authority.count("/order"), 1);
}
