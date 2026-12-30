//! Exercise the limits without opening a file for each slot.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hyper::body::Bytes;

use super::super::{CopyOf, Key, Outcome, Release, Store};
use super::Site;
use crate::compression::Encoding;
use crate::files::answer::Facts;
use crate::files::folder::Folder;

fn key(id: u64) -> Key {
    Key {
        file: Facts {
            length: 100_000,
            modified: None,
            written: (0, 0),
            changed: (0, 0),
            id: (1, id),
        },
        encoding: Encoding::Gzip,
    }
}

fn put(store: &mut Store, folder: &Arc<Folder>, id: u64, length: usize) {
    let release = Release {
        site: "example.com".into(),
        folder: Arc::downgrade(folder),
    };
    let result = if length == 0 {
        Outcome::Plain
    } else {
        Outcome::Encoded(vec![1; length])
    };
    store.put(key(id), release, folder, result);
}

fn present(store: &mut Store, id: u64) -> bool {
    store.get(key(id), Instant::now()).is_some()
}

fn slice(store: &mut Store, id: u64) -> Bytes {
    let Some(CopyOf::Encoded(bytes)) = store.get(key(id), Instant::now()) else {
        panic!("missing copy")
    };
    bytes.slice(..1)
}

#[test]
fn a_folder_keeps_its_copies_when_even_all_evictions_would_fall_short() {
    let folder = Site::new("folder-budget").folder();
    let mut store = Store::default();
    store.room = 8192;
    put(&mut store, &folder, 1, 1024);
    let held = slice(&mut store, 1);
    put(&mut store, &folder, 2, 1024);
    put(&mut store, &folder, 3, 2048);
    assert!(!present(&mut store, 3));
    assert!(present(&mut store, 1));
    assert!(present(&mut store, 2));
    drop(held);
    put(&mut store, &folder, 3, 2048);
    assert!(present(&mut store, 3));
    assert_eq!(store.used.count(), 3072);
}

#[test]
fn a_failed_server_reservation_also_leaves_the_folders_oldest_in_place() {
    let a = Site::new("budget-a").folder();
    let b = Site::new("budget-b").folder();
    let c = Site::new("budget-c").folder();
    let mut store = Store::default();
    store.room = 8192;
    put(&mut store, &a, 1, 1024);
    put(&mut store, &b, 2, 1024);
    put(&mut store, &c, 3, 1024);
    put(&mut store, &c, 4, 1024);
    let held = [2, 3, 4].map(|id| slice(&mut store, id));
    put(&mut store, &a, 5, 2048);
    assert!(!present(&mut store, 5));
    for id in 1..=4 {
        assert!(present(&mut store, id));
    }
    drop(held);
    put(&mut store, &a, 5, 2048);
    assert!(present(&mut store, 5));
    assert!(!present(&mut store, 1));
    assert!(!present(&mut store, 2));
    assert!(present(&mut store, 3));
}

#[test]
fn a_folder_has_512_slots_and_the_server_has_1024() {
    let a = Site::new("slots-a").folder();
    let b = Site::new("slots-b").folder();
    let c = Site::new("slots-c").folder();
    let mut store = Store::default();
    for id in 0..=512 {
        put(&mut store, &a, id, 0);
    }
    assert!(!present(&mut store, 0));
    assert!(present(&mut store, 1));
    for id in 513..=1024 {
        put(&mut store, &b, id, 0);
    }
    assert_eq!(store.used.count(), 1024 * 1024);
    put(&mut store, &c, 1025, 0);
    assert!(!present(&mut store, 2));
    assert!(present(&mut store, 3));
    assert!(present(&mut store, 1025));
    assert_eq!(store.used.count(), 1024 * 1024);
}

#[test]
fn the_last_slice_pays_for_the_rounded_allocation_and_the_entry() {
    let folder = Site::new("rounded").folder();
    let mut store = Store::default();
    put(&mut store, &folder, 1, 1025);
    let held = slice(&mut store, 1);
    let later = Instant::now() + Duration::from_secs(600);
    assert!(store.get(key(1), later).is_none());
    assert_eq!(store.used.count(), 1024 + 2048);
    assert_eq!(folder.compressed.count(), 1024 + 2048);
    drop(held);
    assert_eq!(store.used.count(), 0);
    assert_eq!(folder.compressed.count(), 0);
}
