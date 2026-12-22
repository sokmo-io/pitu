//! Replace the configuration while other threads use it.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use pitu::config::Config;
use pitu::live::Live;
use pitu::routing::{Route, Router};

fn revision(port: u16) -> String {
    // Both sites carry the port, so a mixture of two revisions is visible.
    format!(
        "[[sites]]\nhost = 'example.com'\nport = {port}\n\
         [[sites]]\nhost = 'shop.example.com'\nport = {port}\n"
    )
}

fn live(port: u16) -> Live {
    Live::new(Config::parse(&revision(port)).unwrap()).unwrap()
}

fn port(router: &Router<'_>, host: &str) -> u16 {
    match router.resolve(host) {
        Some(Route::Proxy(site)) => site.port,
        other => panic!("{host} resolved to {other:?}"),
    }
}

fn file(name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn a_reload_applies_to_new_requests_only() {
    let live = live(8001);
    let started_before = live.current();
    live.reload(&file("next.toml", revision(8101))).unwrap();
    assert_eq!(port(&started_before, "example.com"), 8001);
    assert_eq!(port(&live.current(), "example.com"), 8101);
}

#[test]
fn a_failed_reload_keeps_the_old_revision_and_says_why() {
    let live = live(8001);
    let truncated = &revision(8101)[..70];
    for (name, content, expected) in [
        ("truncated.toml", truncated.as_bytes(), "truncated.toml:"),
        ("empty.toml", b"", "missing field `sites`"),
        ("binary.toml", b"\xff\xfe", "UTF-8"),
        (
            "invalid.toml",
            b"[[sites]]\nhost = 'a b'\nport = 1",
            "invalid.toml:2:8: Site 1",
        ),
    ] {
        let error = live.reload(&file(name, content)).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert_eq!(port(&live.current(), "example.com"), 8001);
    }
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-such-file.toml");
    assert!(live.reload(&missing).is_err());
    assert_eq!(port(&live.current(), "shop.example.com"), 8001);
}

#[test]
fn readers_never_see_half_a_revision() {
    let live = live(8000);
    let files = [8000, 8001].map(|port| file(&format!("{port}.toml"), revision(port)));
    let broken = file("broken.toml", "[[sites]]");
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let router = live.current();
                    let first = port(&router, "example.com");
                    assert_eq!(first, port(&router, "shop.example.com"));
                }
            });
        }
        for round in 0..500 {
            live.reload(&files[round % 2]).unwrap();
            assert!(live.reload(&broken).is_err());
            let expected = if round % 2 == 0 { 8000 } else { 8001 };
            assert_eq!(port(&live.current(), "example.com"), expected);
        }
        done.store(true, Ordering::Relaxed);
    });
}
