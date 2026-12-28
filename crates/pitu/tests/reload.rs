//! Replace the configuration while other threads use it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::files::path::find;
use pitu::live::{ConfigFile, ConfigStatus, Live};
use pitu::routing::{Route, Router};
use tokio::time::sleep;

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
        Some(Route::Proxy(site)) => site.port.unwrap(),
        other => panic!("{host} resolved to {other:?}"),
    }
}

fn file(name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, content).unwrap();
    path
}

#[tokio::test(start_paused = true)]
async fn only_a_successful_reload_acknowledges_an_edit() {
    let path = file("watched.toml", revision(8001));
    let (config, source) = ConfigFile::load(&path, None).unwrap();
    let live = Arc::new(Live::new(config).unwrap().with_config_file(source));
    let minute = Duration::from_secs(60);
    let check = || sleep(minute);
    let task = tokio::spawn(Arc::clone(&live).watch_config(Arc::default()));
    sleep(minute + Duration::from_secs(1)).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Current));

    fs::write(&path, revision(8002)).unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    check().await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Pending));
    fs::write(&path, revision(8001)).unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH + minute)
        .unwrap();
    check().await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Current));

    fs::write(&path, "[[sites]]").unwrap();
    check().await;
    assert!(live.reload(&path).is_err());
    check().await;
    assert!(matches!(
        live.config_status(),
        Some(ConfigStatus::Changed(_))
    ));
    assert_eq!(port(&live.current(), "example.com"), 8001);

    fs::write(&path, revision(8003)).unwrap();
    check().await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Pending));
    live.reload(&path).unwrap();
    assert_eq!(live.config_status(), Some(ConfigStatus::Current));
    sleep(2 * minute).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Current));
    assert_eq!(port(&live.current(), "example.com"), 8003);
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_replacement_with_the_same_size_and_time_and_a_missing_file_are_seen() {
    let path = file("replaced.toml", revision(8001));
    let next = file("replacement.toml", revision(8002));
    let edited = UNIX_EPOCH + Duration::from_secs(86_400);
    for name in [&path, &next] {
        fs::File::open(name).unwrap().set_modified(edited).unwrap();
    }
    let (config, source) = ConfigFile::load(&path, None).unwrap();
    fs::rename(next, &path).unwrap();
    let live = Arc::new(Live::new(config).unwrap().with_config_file(source));
    let task = tokio::spawn(Arc::clone(&live).watch_config(Arc::default()));
    sleep(Duration::from_secs(121)).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Changed(edited)));
    assert_eq!(port(&live.current(), "example.com"), 8001);
    fs::remove_file(&path).unwrap();
    sleep(Duration::from_secs(120)).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Missing));
    fs::write(&path, revision(8001)).unwrap();
    sleep(Duration::from_secs(60)).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Current));
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_failed_check_is_unknown_and_never_changes_the_running_site() {
    let path = file("unreadable.toml", revision(8001));
    let link = path.with_extension("link");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let (config, source) = ConfigFile::load(&link, None).unwrap();
    let live = Arc::new(Live::new(config).unwrap().with_config_file(source));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&link, &link).unwrap();
    let task = tokio::spawn(Arc::clone(&live).watch_config(Arc::default()));
    sleep(Duration::from_secs(121)).await;
    assert_eq!(live.config_status(), Some(ConfigStatus::Unreadable));
    assert_eq!(port(&live.current(), "example.com"), 8001);
    fs::remove_file(link).unwrap();
    task.abort();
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
fn a_reload_keeps_the_port_and_public_folder_of_one_release() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("releases");
    let [one, two] = ["one", "two"].map(|name| root.join(name));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&one).unwrap();
    fs::write(one.join("app.css"), "old").unwrap();
    let config = |public: &Path, shop, blog| {
        format!(
            "[[sites]]\nhost = 'blog.example.com'\nport = {blog}\n\
             [[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = {shop}\npublic = {public:?}\n"
        )
    };
    let live = Live::new(Config::parse(&config(&one, 8001, 8101)).unwrap()).unwrap();
    let check = |shop, css: &str, blog| {
        let current = live.current();
        let Some(Route::Proxy(site)) = current.resolve("shop.example.com") else {
            panic!("missing shop");
        };
        let wanted = find("/app.css", false).unwrap();
        let folder = current
            .folders()
            .of(site)
            .unwrap()
            .holding(&wanted)
            .unwrap();
        let (file, _) = folder.file(&wanted).unwrap().unwrap();
        assert_eq!(std::io::read_to_string(file).unwrap(), css);
        assert_eq!(site.port, Some(shop));
        assert_eq!(port(&current, "blog.example.com"), blog);
    };
    check(8001, "old", 8101);
    let next = file("release.toml", config(&two, 8002, 8102));
    for _ in 0..2 {
        live.reload(&next).unwrap();
        check(8001, "old", 8102);
        let current = live.current();
        let [problem] = current.folders().problems() else {
            panic!("{:?}", current.folders().problems());
        };
        let expected = format!(
            "Site shop: the public folder {two:?} is not used: it does not exist. \
             The site keeps the last release on port 8001."
        );
        assert_eq!(problem.to_string(), expected);
    }
    fs::create_dir(&two).unwrap();
    fs::write(two.join("app.css"), "new").unwrap();
    check(8001, "old", 8102);
    live.reload(&next).unwrap();
    check(8002, "new", 8102);
    assert!(live.current().folders().problems().is_empty());

    live.reload(&file("port.toml", config(&two, 8003, 8102)))
        .unwrap();
    check(8003, "new", 8102);
    live.reload(&file("folder.toml", config(&one, 8003, 8102)))
        .unwrap();
    check(8003, "old", 8102);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_public_folder_cannot_take_back_another_sites_port() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("reassigned");
    fs::create_dir_all(&root).unwrap();
    let config = |public: &Path, shop, other| {
        format!(
            "[[sites]]\nhost = 'shop.example.com'\nport = {shop}\npublic = {public:?}\n\
             [[sites]]\nhost = 'other.example.com'\nport = {other}\n"
        )
    };
    let missing = root.join("missing");
    let next = config(&missing, 8002, 8001);
    let live = Live::new(Config::parse(&config(&root, 8001, 8101)).unwrap()).unwrap();
    live.reload(&file("reassigned.toml", &next)).unwrap();
    let start = Live::new(Config::parse(&next).unwrap()).unwrap();
    for current in [start.current(), live.current()] {
        assert_eq!(port(&current, "shop.example.com"), 8002);
        assert_eq!(port(&current, "other.example.com"), 8001);
        assert!(current.folders().of(&current.config().sites[0]).is_none());
        let problem = current.folders().problems()[0].to_string();
        assert!(
            problem.ends_with("The application gets these requests."),
            "{problem}"
        );
    }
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
fn a_pipe_does_not_hold_up_a_reload() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pipe.toml");
    let _ = fs::remove_file(&path);
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.unwrap().success());
    let live = live(8001);
    let (tell, told) = channel();
    // Nobody writes to the pipe, so this thread can wait forever.
    thread::spawn(move || tell.send(live.reload(&path).is_err()));
    let refused = told.recv_timeout(Duration::from_secs(5));
    assert_eq!(refused, Ok(true), "the reload still waits");
}

/// Call `read` again and again, and meanwhile put another file in the place of `path`,
/// each second time a pipe to which nobody writes. Reading must never wait for it.
fn swap_with_a_pipe(path: &Path, read: impl Fn() + Send + 'static) {
    let [plain, pipe, next] = ["plain", "pipe", "next"].map(|name| path.with_extension(name));
    let _ = fs::remove_file(&pipe);
    fs::copy(path, &plain).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let (stop, stopped) = channel::<()>();
    let (tell, told) = channel();
    thread::spawn(move || {
        while stopped.try_recv() == Err(TryRecvError::Empty) {
            read();
        }
        tell.send(())
    });
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        for file in [&pipe, &plain] {
            let _ = fs::remove_file(&next);
            fs::hard_link(file, &next).unwrap();
            fs::rename(&next, path).unwrap();
        }
    }
    drop(stop);
    let ended = told.recv_timeout(Duration::from_secs(5));
    assert_eq!(ended, Ok(()), "it still waits for the pipe");
}

#[test]
fn a_pipe_that_appears_at_any_time_does_not_hold_up_a_reload() {
    let path = file("swapped.toml", revision(8001));
    let live = live(8001);
    let reloaded = path.clone();
    swap_with_a_pipe(&path, move || {
        let _ = live.reload(&reloaded);
    });
}

#[test]
fn a_pipe_in_place_of_a_certificate_does_not_hold_up_a_reload() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("swapped");
    fs::create_dir_all(&folder).unwrap();
    let certificate = folder.join("example.com.crt");
    // No certificate, because only the reading counts here.
    fs::write(&certificate, "").unwrap();
    let path = file("swapped-certificate.toml", revision(8001));
    let config = Config::load(&path).unwrap();
    let (live, _) = Live::with_certificates(config, Folder::new(folder).unwrap()).unwrap();
    swap_with_a_pipe(&certificate, move || {
        live.reload(&path).unwrap();
    });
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
