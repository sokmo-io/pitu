//! Run the steps under a controlled clock, including a clock that moves backwards.

use std::cell::Cell;
use std::fs;
use std::panic::{catch_unwind, resume_unwind};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use http::{Request, header::ACCEPT_ENCODING};

use super::super::{Copies, Outcome, rest};
use super::{Encoding, Site, assets};
use crate::files::path;

#[test]
fn only_a_change_at_least_two_seconds_old_can_start_a_job() {
    let site = assets("clock", 1);
    let revision = site.gateway.view.current();
    let folder = site.folder();
    let wanted = path::find("/0.css", false).unwrap();
    let (_, mut file) = folder.file(&wanted).unwrap().unwrap();
    let copies = Copies::new(|| UNIX_EPOCH + Duration::new(10, 500));
    for (changed, queued) in [
        ((i64::MAX, 0), false),
        ((10, 501), false),
        ((10, 500), false),
        ((8, 501), false),
        ((8, 500), true),
        ((i64::MIN, 0), true),
    ] {
        file.changed = changed;
        copies.find(
            &revision.config().sites[0].id(),
            &folder,
            &wanted,
            file,
            Encoding::Gzip,
        );
        assert_eq!(
            copies.lock().waiting.pop_front().is_some(),
            queued,
            "{changed:?}"
        );
    }
}

#[test]
fn the_age_after_reading_is_measured_at_the_first_read() {
    let site = assets("began", 1);
    site.lookup(0);
    let copies = &site.gateway.copies;
    let job = copies.lock().waiting.pop_front().unwrap();
    let (seconds, nanos) = job.key.file.changed;
    let changed =
        UNIX_EPOCH + Duration::new(seconds.try_into().unwrap(), nanos.try_into().unwrap());
    let ready = changed + Duration::from_secs(2);
    let now = Cell::new(ready - Duration::from_nanos(1));
    let made = job.make(
        &site.gateway.compressors,
        &copies.stopped,
        || now.get(),
        || now.set(ready),
    );
    assert_eq!(now.get(), ready);
    assert!(made.is_none());
    site.lookup(0);
    site.finish();
    assert!(site.lookup(0).is_some());
}

#[tokio::test]
async fn a_storage_file_never_enters_the_queue() {
    let site = Site::new("storage");
    let storage = assets("uploads", 1);
    site.reload(&format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'\nstorage='{}'",
        site.path.display(),
        storage.path.display()
    ));
    let answer = site
        .ask(Request::get("/storage/0.css").header(ACCEPT_ENCODING, "gzip"))
        .await;
    assert_eq!(answer.headers()[http::header::CONTENT_ENCODING], "gzip");
    assert!(site.gateway.copies.lock().waiting.is_empty());
}

#[test]
fn the_active_job_leaves_only_seven_waiting_places() {
    let site = assets("active", 9);
    let copies = &site.gateway.copies;
    for i in 0..8 {
        site.lookup(i);
    }
    let mut waiting = None;
    copies.next(&site.gateway.compressors, |_| {
        site.lookup(8);
        waiting = Some(copies.lock().waiting.len());
    });
    assert_eq!(waiting, Some(7));
    assert!(copies.lock().active.is_none());
    assert!(site.lookup(0).is_some());
    site.lookup(8);
    assert_eq!(copies.lock().waiting.len(), 8);
}

#[test]
fn one_panicking_job_releases_its_place_and_can_be_retried() {
    let site = assets("panic", 2);
    site.lookup(0);
    site.lookup(1);
    let copies = &site.gateway.copies;
    copies.next(&site.gateway.compressors, |_| resume_unwind(Box::new(())));
    assert!(copies.lock().active.is_none());
    assert!(site.lookup(0).is_none());
    site.finish();
    assert!(site.lookup(1).is_some());
    assert!(site.lookup(0).is_some());
}

#[test]
fn a_lookup_waits_for_the_store_and_survives_a_panic() {
    let site = assets("poison", 1);
    let copies = &site.gateway.copies;
    site.lookup(0);
    site.finish();
    thread::scope(|scope| {
        let busy = copies.lock();
        let lookup = scope.spawn(|| site.lookup(0).is_some());
        // Without the wait, the lookup would end now and find nothing.
        thread::sleep(Duration::from_millis(50));
        assert!(!lookup.is_finished());
        drop(busy);
        assert!(lookup.join().unwrap());
    });
    let _ = catch_unwind(|| {
        let _guard = copies.lock();
        resume_unwind(Box::new(()));
    });
    assert!(copies.state.is_poisoned());
    assert!(site.lookup(0).is_some());
}

#[test]
fn the_worker_rests_after_each_step() {
    for (micros, millis) in [(0, 1), (750, 3), (4000, 10)] {
        assert_eq!(
            rest(Duration::from_micros(micros)),
            Duration::from_millis(millis)
        );
    }
    let site = assets("rests", 1);
    site.lookup(0);
    let mut rests = Vec::new();
    site.gateway
        .copies
        .next(&site.gateway.compressors, |delay| rests.push(delay));
    assert_eq!(rests.len(), 100_000_usize.div_ceil(16 * 1024));
    let range = Duration::from_millis(1)..=Duration::from_millis(10);
    assert!(rests.into_iter().all(|delay| range.contains(&delay)));
}

#[test]
fn stopping_blocks_hits_misses_and_a_result_about_to_be_stored() {
    let site = assets("stopping", 2);
    let copies = &site.gateway.copies;
    site.lookup(0);
    site.finish();
    assert!(site.lookup(0).is_some());
    site.lookup(1);
    let last = copies.lock().waiting.pop_front().unwrap();
    // The stop signal precedes clearing the table under the lock.
    copies.stopped.store(true, Ordering::Release);
    assert!(site.lookup(0).is_none());
    assert!(site.lookup(1).is_none());
    assert!(copies.lock().waiting.is_empty());
    site.stop();
    copies.finish(last, Some(Outcome::Plain));
    assert_eq!(copies.lock().store.used.count(), 0);
}

#[test]
fn the_idle_tick_discards_an_older_release_of_the_same_site() {
    let site = assets("release", 1);
    site.lookup(0);
    site.finish();
    let _old = site.gateway.view.current();
    let next = site.path.join("next");
    fs::create_dir(&next).unwrap();
    site.reload(&format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'",
        next.display()
    ));
    assert_eq!(site.folder().real(), next.canonicalize().unwrap());
    site.sweep();
}
