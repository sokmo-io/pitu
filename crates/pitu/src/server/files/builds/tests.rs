use std::cell::Cell;
use std::fmt::Write;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::super::READS;
use super::*;
use crate::config::Config;
use crate::files::path::find;
use crate::live::Live;
use crate::server::{IDLE_CHECK, Listeners, Server};

const LARGE: usize = MOST;
const SMALL: usize = 100_000;

thread_local! {
    static NOW: Cell<SystemTime> = const { Cell::new(UNIX_EPOCH) };
}

/// Public folders on the disk, one for each letter.
struct Place {
    path: PathBuf,
    live: Arc<Live>,
    builds: Builds,
}

impl Place {
    fn new(test: &str, sites: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pitu-builds-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let config = Config::parse("[[sites]]\nhost='none.example.com'\nport=8001").unwrap();
        let place = Self {
            path,
            live: Arc::new(Live::new(config).unwrap()),
            // Newly written fixtures can be kept without waiting for the disk clock.
            builds: Builds::new(|| SystemTime::now() + Duration::from_secs(10)),
        };
        place.open(sites);
        place
    }

    fn open(&self, sites: &str) {
        let mut text = String::new();
        for site in sites.chars() {
            let public = self.path.join(site.to_string());
            fs::create_dir_all(&public).unwrap();
            let public = public.display();
            writeln!(
                text,
                "[[sites]]\nhost='{site}.example.com'\nport=8001\npublic='{public}'"
            )
            .unwrap();
        }
        let config = self.path.join("pitu.toml");
        fs::write(&config, text).unwrap();
        self.live.reload(&config).unwrap();
    }

    fn folder(&self, index: usize) -> Arc<Folder> {
        let revision = self.live.current();
        let folders = revision.folders().of(&revision.config().sites[index]);
        let wanted = find("/a.png", false).unwrap();
        Arc::clone(folders.unwrap().holding(&wanted).unwrap())
    }

    fn write(&self, name: &str, byte: u8, size: usize) {
        fs::write(self.path.join(name), vec![byte; size]).unwrap();
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn source(folder: &Folder, name: &str) -> (Wanted, Source) {
    let wanted = find(&format!("/{name}"), false).unwrap();
    let (file, facts) = folder.file(&wanted).unwrap().unwrap();
    let source = Source {
        file,
        facts,
        _place: Arc::new(Gauge::default()).take(1).unwrap(),
    };
    (wanted, source)
}

fn get(builds: &Builds, folder: &Arc<Folder>, name: &str) -> Option<Bytes> {
    let (wanted, mut source) = source(folder, name);
    builds.read(folder, &wanted, &mut source).unwrap()
}

/// Whether the bytes come from memory.
fn is_kept(builds: &Builds, folder: &Arc<Folder>, name: &str) -> bool {
    let before = READS.get();
    get(builds, folder, name).is_some() && READS.get() == before
}

fn names(builds: &Builds) -> Vec<String> {
    let name = |entry: &Entry| String::from_utf8(entry.name.name().to_vec()).unwrap();
    builds.lock().iter().map(name).collect()
}

#[test]
fn a_file_is_kept_only_two_seconds_after_its_last_change() {
    let place = Place::new("settled", "a");
    place.write("a/font.woff2", 1, SMALL);
    let folder = place.folder(0);
    let builds = Builds::new(|| NOW.get());
    let (seconds, nanoseconds) = source(&folder, "font.woff2").1.facts.changed;
    let changed = UNIX_EPOCH
        + Duration::new(
            u64::try_from(seconds).unwrap(),
            u32::try_from(nanoseconds).unwrap(),
        );
    let limit = changed + Duration::from_secs(2);
    for now in [
        changed - Duration::from_secs(1),
        changed,
        limit - Duration::from_micros(1),
    ] {
        NOW.set(now);
        assert!(get(&builds, &folder, "font.woff2").is_none());
    }
    NOW.set(limit);
    assert_eq!(get(&builds, &folder, "font.woff2").unwrap(), vec![1; SMALL]);
    assert!(is_kept(&builds, &folder, "font.woff2"));
}

/// Somebody writes into the file between the first look and the end, with and without a copy.
#[test]
fn a_change_before_the_end_gives_no_old_bytes_and_no_old_facts() {
    let place = Place::new("change", "a");
    let folder = place.folder(0);
    for has_copy in [false, true] {
        place.write("a/font.woff2", 1, SMALL);
        if has_copy {
            assert!(get(&place.builds, &folder, "font.woff2").is_some());
        }
        let (wanted, mut source) = source(&folder, "font.woff2");
        let before = source.facts;
        place.write("a/font.woff2", 2, SMALL);
        // The clock of a disk makes steps, and both writes can fall into one.
        source.facts.changed.0 -= i64::from(!has_copy);
        let now = facts(&source.file.metadata().unwrap());
        if has_copy && now == before {
            // This disk cannot tell them apart, and the two seconds are there for that.
            continue;
        }
        let read = place.builds.read(&folder, &wanted, &mut source).unwrap();
        assert!(read.is_none(), "{has_copy}");
        assert_eq!(source.facts, now, "{has_copy}");
        assert_eq!(
            get(&place.builds, &folder, "font.woff2").unwrap(),
            vec![2; SMALL]
        );
    }
}

#[test]
fn a_type_that_can_be_compressed_is_left_to_the_compressed_copies() {
    let place = Place::new("types", "a");
    let folder = place.folder(0);
    for (name, expected) in [
        ("a.js", false),
        ("a.css", false),
        ("a.svg", false),
        ("a.ttf", false),
        ("a.png", true),
        ("a.woff2", true),
    ] {
        place.write(&format!("a/{name}"), 1, SMALL);
        assert_eq!(
            get(&place.builds, &folder, name).is_some(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn nothing_goes_when_the_room_would_still_be_too_short() {
    let place = Place::new("plan", "abcd");
    let folders = [0, 1, 2, 3].map(|index| place.folder(index));
    let builds = &place.builds;
    let mut held = Vec::new();
    for (index, site) in ["a", "b"].into_iter().enumerate() {
        for name in ["1.png", "2.png", "3.png"] {
            place.write(&format!("{site}/{name}"), 1, LARGE);
            held.push(get(builds, &folders[index], name).unwrap().slice(..1));
        }
    }
    for name in ["free.png", "used.png"] {
        place.write(&format!("c/{name}"), 2, SMALL);
    }
    get(builds, &folders[2], "free.png").unwrap();
    let last = get(builds, &folders[2], "used.png").unwrap().slice(..1);
    assert_eq!(builds.used.count(), ROOM);
    place.write("d/new.png", 3, LARGE);
    let before = names(builds);
    assert!(get(builds, &folders[3], "new.png").is_none());
    assert_eq!(names(builds), before);

    // With the other small one there is enough, and the files in use stay.
    drop(last);
    assert!(get(builds, &folders[3], "new.png").is_some());
    assert_eq!(
        names(builds),
        [
            "1.png", "2.png", "3.png", "1.png", "2.png", "3.png", "new.png"
        ]
    );

    // A copy without an entry counts for as long as a visitor has a slice of it.
    drop(folders);
    place.open("cd");
    builds.sweep();
    let folder = place.folder(0);
    assert_eq!(builds.used.count(), ROOM);
    assert!(get(builds, &folder, "free.png").is_some());
    held.truncate(1);
    assert_eq!(builds.used.count(), LARGE + SMALL.next_power_of_two());
}

#[test]
fn one_folder_has_at_most_half_and_the_least_used_file_goes() {
    let place = Place::new("half", "ab");
    let (own, other) = (place.folder(0), place.folder(1));
    let builds = &place.builds;
    place.write("b/other.png", 1, LARGE);
    get(builds, &other, "other.png").unwrap();
    for name in ["1.png", "2.png", "3.png", "4.png", "5.png"] {
        place.write(&format!("a/{name}"), 1, LARGE);
    }
    for name in ["1.png", "2.png", "3.png"] {
        get(builds, &own, name).unwrap();
    }
    assert!(is_kept(builds, &own, "1.png"));
    let held = get(builds, &own, "4.png").unwrap();
    assert_eq!(names(builds), ["other.png", "3.png", "1.png", "4.png"]);
    // Visitors have all of its own files, and there would be room if others gave it.
    let more = ["1.png", "3.png"].map(|name| get(builds, &own, name).unwrap());
    assert!(get(builds, &own, "5.png").is_none());
    assert_eq!(builds.lock().len(), 4);
    drop((held, more));
    assert!(get(builds, &own, "5.png").is_some());
    assert!(is_kept(builds, &other, "other.png"));
}

#[test]
fn one_visitor_reads_a_file_and_the_others_do_not_wait_for_it() {
    let place = Place::new("one", "a");
    let folder = place.folder(0);
    let builds = &place.builds;
    place.write("a/font.woff2", 1, LARGE);
    let (wanted, source) = source(&folder, "font.woff2");
    let start = || match builds.start(&folder, &wanted, source.facts, LARGE) {
        Start::Read(mark, charge) => (mark, charge),
        _ => panic!("somebody else reads it"),
    };
    for panics in [false, true] {
        let reading = start();
        let before = READS.get();
        for _ in 0..8 {
            assert!(get(builds, &folder, "font.woff2").is_none());
        }
        assert_eq!((READS.get(), builds.used.count()), (before, LARGE));
        if panics {
            let work = AssertUnwindSafe(|| {
                let _reading = reading;
                resume_unwind(Box::new(()));
            });
            assert!(catch_unwind(work).is_err());
        } else {
            drop(reading);
        }
        assert_eq!((names(builds).len(), builds.used.count()), (0, 0));
    }
    assert!(get(builds, &folder, "font.woff2").is_some());
    assert!(is_kept(builds, &folder, "font.woff2"));
}

/// While somebody reads, the list is free for everyone else.
#[test]
fn nobody_waits_for_the_disk_of_another_file() {
    let place = Place::new("lock", "a");
    let folder = place.folder(0);
    place.write("a/font.woff2", 1, LARGE);
    let (wanted, source) = source(&folder, "font.woff2");
    let reading = place.builds.start(&folder, &wanted, source.facts, LARGE);
    assert!(matches!(reading, Start::Read(..)));
    assert!(place.builds.entries.try_lock().is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_server_keeps_files_and_forgets_those_of_closed_folders() {
    let place = Place::new("server", "a");
    place.write("a/font.woff2", 1, SMALL);
    let server = Server::new(Arc::clone(&place.live), 1);
    let builds = Arc::clone(&server.builds);
    let folder = place.folder(0);
    // By the real clock, because this is about the one that a server has.
    let end = Instant::now() + Duration::from_secs(60);
    while get(&builds, &folder, "font.woff2").is_none() {
        assert!(Instant::now() < end, "a server never keeps a file");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let stopped = async {
        let _ = stopped.await;
    };
    let serving = server.serve(Listeners::default(), stopped, Duration::ZERO);
    let looking = async {
        tokio::time::sleep(IDLE_CHECK / 2).await;
        assert!(is_kept(&builds, &folder, "font.woff2"));
        drop(folder);
        place.open("b");
        tokio::time::sleep(IDLE_CHECK).await;
        assert_eq!((names(&builds).len(), builds.used.count()), (0, 0));
        stop.send(()).unwrap();
    };
    let (busy, ()) = tokio::join!(serving, looking);
    assert_eq!(busy.unwrap(), 0);
}
