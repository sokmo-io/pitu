//! Drive the worker one job at a time here. The tests in `response_tests` use its real thread.

mod budget;
mod siblings;
mod worker;

use std::fmt::Write;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_ENCODING, CONTENT_LENGTH, ETAG, IF_NONE_MATCH, RANGE,
    VARY,
};
use http::{Request, Response, Version};
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes};

use super::super::tests::{decode, generated};
use crate::compression::Encoding;
use crate::config::Config;
use crate::live::{Live, View};
use crate::server::{Answer, Gateway, gateway::tests::gateway_at};

struct Site {
    gateway: Arc<Gateway>,
    path: PathBuf,
}

impl Site {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pitu-copies-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let text = format!(
            "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'",
            path.display()
        );
        let (mut gateway, ..) = gateway_at("", 8001);
        gateway.view = View::new(Arc::new(Live::new(Config::parse(&text).unwrap()).unwrap()));
        Self {
            gateway: Arc::new(gateway),
            path,
        }
    }

    fn folder(&self) -> Arc<super::Folder> {
        let revision = self.gateway.view.current();
        let folders = revision.folders().of(&revision.config().sites[0]).unwrap();
        let wanted = crate::files::path::find("/0.css", false).unwrap();
        Arc::clone(folders.holding(&wanted).unwrap())
    }

    fn lookup(&self, index: usize) -> Option<super::CopyOf> {
        let revision = self.gateway.view.current();
        let wanted = crate::files::path::find(&format!("/{index}.css"), false).unwrap();
        let folder = self.folder();
        let (_, file) = folder.file(&wanted).unwrap().unwrap();
        self.gateway.copies.find(
            &revision.config().sites[0].id(),
            &folder,
            &wanted,
            file,
            Encoding::Gzip,
        )
    }

    fn reload(&self, text: &str) {
        let config = self.path.join("pitu.toml");
        fs::write(&config, text).unwrap();
        self.gateway.view.live().reload(&config).unwrap();
    }

    async fn ask(&self, request: http::request::Builder) -> Response<Answer> {
        self.try_ask(request).await.unwrap()
    }

    async fn try_ask(&self, request: http::request::Builder) -> Option<Response<Answer>> {
        let parts = request.body(()).unwrap().into_parts().0;
        let revision = self.gateway.view.current();
        self.gateway
            .file(
                &revision,
                &revision.config().sites[0],
                &parts,
                false,
                parts.version == Version::HTTP_2,
            )
            .await
    }

    async fn get(&self, encoding: Encoding) -> Response<Answer> {
        self.ask(Request::get("/file.css").header(ACCEPT_ENCODING, encoding.name()))
            .await
    }

    // Each test gateway has its own single disk thread.
    async fn reads(&self) -> usize {
        self.gateway
            .disk
            .begin(|| crate::server::files::READS.replace(0))
            .unwrap()
            .await
            .unwrap()
    }

    fn finish(&self) {
        let copies = &self.gateway.copies;
        for _ in 0..super::QUEUE {
            if copies.lock().waiting.is_empty() {
                return;
            }
            copies.next(&self.gateway.compressors, |_| {});
        }
        assert!(copies.lock().waiting.is_empty());
    }

    fn room_for_two(&self) {
        // Each gzip copy needs between 128 and 256 bytes plus its charge.
        self.gateway.copies.lock().store.room = 4 * (1024 + 256);
    }

    fn during(&self, change: impl FnOnce()) {
        let mut change = Some(change);
        let mut steps = 0;
        let copies = &self.gateway.copies;
        copies.next(&self.gateway.compressors, |_| {
            steps += 1;
            if let Some(change) = change.take() {
                change();
            }
        });
        assert!(change.is_none());
        if copies.stopped.load(std::sync::atomic::Ordering::Acquire) {
            assert_eq!(steps, 1);
            assert!(copies.lock().waiting.is_empty());
        }
        assert_eq!(copies.lock().store.used.count(), 0);
    }

    fn sweep(&self) {
        let copies = &self.gateway.copies;
        assert!(copies.lock().store.used.count() > 0);
        crate::server::idle_tick(
            tokio::time::Instant::now(),
            self.gateway.view.live(),
            copies,
            &self.gateway.pools,
        );
        assert_eq!(copies.lock().store.used.count(), 0);
    }

    fn stop(&self) {
        drop(super::Worker(Arc::clone(&self.gateway.copies)));
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

async fn bytes(answer: Response<Answer>) -> Bytes {
    answer.into_body().collect().await.unwrap().to_bytes()
}

#[tokio::test]
async fn a_warm_gzip_answer_does_not_read_the_original() {
    let site = Site::new("reads");
    let original = vec![7; 100_000];
    fs::write(site.path.join("file.css"), &original).unwrap();
    drop(site.get(Encoding::Gzip).await);
    assert_eq!(site.reads().await, 1);
    site.finish();
    let warm = site.get(Encoding::Gzip).await;
    assert_eq!(warm.headers()[CONTENT_ENCODING], "gzip");
    assert!(warm.headers().contains_key(CONTENT_LENGTH));
    assert_eq!(
        decode(Encoding::Gzip, &bytes(warm).await, original.len(), true),
        original
    );
    assert_eq!(site.reads().await, 0);
}

#[tokio::test]
async fn a_kept_copy_still_needs_a_readable_public_file() {
    use std::os::unix::fs::PermissionsExt;

    let site = assets("open", 1);
    let path = site.path.join("0.css");
    drop(asset(&site, 0).await);
    site.finish();
    assert!(asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
    let ask = || site.try_ask(Request::get("/0.css").header(ACCEPT_ENCODING, "gzip"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // The administrator may still open it.
    if fs::File::open(&path).is_err() {
        assert!(ask().await.is_none());
    }
    fs::remove_file(path).unwrap();
    assert!(ask().await.is_none());
}

#[tokio::test]
async fn turning_compression_off_bypasses_a_kept_copy() {
    let site = assets("disabled", 1);
    drop(asset(&site, 0).await);
    site.finish();
    assert!(site.lookup(0).is_some());
    site.reload(&format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'\nresponse.compress=false",
        site.path.display()
    ));
    let plain = asset(&site, 0).await;
    assert!(!plain.headers().contains_key(CONTENT_ENCODING));
    assert!(!plain.headers().contains_key(VARY));
    assert_eq!(bytes(plain).await, vec![1; 100_000]);
}

#[tokio::test]
async fn many_visitors_share_one_copy_per_coding() {
    let site = Site::new("share");
    let original = b"body {color: red}".repeat(10000);
    fs::write(site.path.join("file.css"), &original).unwrap();
    for coding in Encoding::ALL {
        let first = site.get(coding).await;
        assert!(!first.headers().contains_key(CONTENT_LENGTH));
        let tag = first.headers()[ETAG].clone();
        assert_eq!(
            decode(coding, &bytes(first).await, original.len(), true),
            original
        );
        site.finish();
        assert!(site.reads().await > 0);
        let mut previous = Bytes::new();
        for version in [Version::HTTP_11, Version::HTTP_2].repeat(10) {
            let answer = site
                .ask(
                    Request::get("/file.css?v=1")
                        .version(version)
                        .header(ACCEPT_ENCODING, coding.name()),
                )
                .await;
            assert_eq!(answer.headers()[ETAG], tag);
            assert_eq!(answer.headers()[CONTENT_ENCODING], coding.name());
            assert!(!answer.headers().contains_key(ACCEPT_RANGES));
            assert!(
                answer.headers().contains_key(CONTENT_LENGTH),
                "still streamed"
            );
            let length = answer.headers()[CONTENT_LENGTH].clone();
            let exact = answer.body().size_hint().exact();
            let body = bytes(answer).await;
            assert_eq!(length, body.len().to_string());
            assert_eq!(exact, Some(body.len() as u64));
            assert_eq!(decode(coding, &body, original.len(), true), original);
            if !previous.is_empty() {
                assert_eq!(previous.as_ptr(), body.as_ptr());
            }
            previous = body;
        }
        assert_eq!(site.reads().await, 0, "{coding:?}");
    }
}

#[tokio::test]
async fn a_future_file_time_is_not_a_validator() {
    use http::header::{IF_MODIFIED_SINCE, LAST_MODIFIED};
    use std::time::{Duration, SystemTime};

    let site = assets("future-date", 1);
    let future = SystemTime::now() + Duration::from_secs(86_400);
    fs::File::options()
        .write(true)
        .open(site.path.join("0.css"))
        .unwrap()
        .set_modified(future)
        .unwrap();
    let request = Request::get("/0.css").header(IF_MODIFIED_SINCE, httpdate::fmt_http_date(future));
    let answer = site.ask(request).await;
    assert_eq!(answer.status(), 200);
    assert!(!answer.headers().contains_key(LAST_MODIFIED));
    assert!(answer.headers().contains_key(ETAG));
}

#[tokio::test]
async fn a_refusal_of_identity_does_not_force_a_coding() {
    let site = assets("identity", 1);
    for accept in ["identity;q=0", "*;q=0", "identity;q=0, gzip;q=0"] {
        let answer = site
            .ask(Request::get("/0.css").header(ACCEPT_ENCODING, accept))
            .await;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()[VARY], "Accept-Encoding");
        assert!(!answer.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(bytes(answer).await, vec![1; 100_000]);
    }
}

#[tokio::test]
async fn a_ready_copy_keeps_head_conditions_and_ranges_separate() {
    let site = Site::new("conditions");
    fs::write(site.path.join("file.css"), vec![7; 100_000]).unwrap();
    for coding in Encoding::ALL {
        let tag = site.get(coding).await.headers()[ETAG].clone();
        site.finish();
        assert!(
            site.get(coding)
                .await
                .headers()
                .contains_key(CONTENT_LENGTH),
            "no ready form"
        );
        let list = format!("\"other\", {}", tag.to_str().unwrap());
        for (request, status) in [
            (Request::head("/file.css"), 200),
            (Request::get("/file.css").header(IF_NONE_MATCH, list), 304),
        ] {
            let answer = site
                .ask(request.header(ACCEPT_ENCODING, coding.name()))
                .await;
            assert_eq!(answer.status(), status);
            assert_eq!(answer.headers()[ETAG], tag);
            assert_eq!(answer.headers()[VARY], "Accept-Encoding");
            assert!(!answer.headers().contains_key(CONTENT_ENCODING));
            assert!(!answer.headers().contains_key(CONTENT_LENGTH));
            assert!(bytes(answer).await.is_empty());
        }
        let range = site
            .ask(
                Request::get("/file.css")
                    .header(RANGE, "bytes=1-999")
                    .header(ACCEPT_ENCODING, coding.name()),
            )
            .await;
        assert_eq!(range.status(), 206);
        assert!(!range.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(bytes(range).await, vec![7; 999]);
    }
}

#[tokio::test]
async fn incompressible_files_stay_plain() {
    let site = Site::new("noise");
    let original = generated(100_000);
    fs::write(site.path.join("file.css"), &original).unwrap();
    for coding in Encoding::ALL {
        drop(site.get(coding).await);
        site.finish();
        for _ in 0..2 {
            let answer = site.get(coding).await;
            assert!(
                !answer.headers().contains_key(CONTENT_ENCODING),
                "tried again"
            );
            assert_eq!(bytes(answer).await, original);
        }
    }
}

async fn asset(site: &Site, index: usize) -> Response<Answer> {
    site.ask(Request::get(format!("/{index}.css")).header(ACCEPT_ENCODING, "gzip"))
        .await
}

fn assets(name: &str, count: usize) -> Site {
    let site = Site::new(name);
    for i in 0..count {
        fs::write(site.path.join(format!("{i}.css")), vec![1; 100_000]).unwrap();
    }
    site
}

#[tokio::test]
async fn the_queue_has_eight_places_including_the_active_file_and_no_duplicates() {
    let site = assets("queue", 9);
    for i in 0..9 {
        for _ in 0..3 {
            assert!(!asset(&site, i).await.headers().contains_key(CONTENT_LENGTH));
        }
    }
    site.finish();
    for i in 0..9 {
        assert_eq!(
            asset(&site, i).await.headers().contains_key(CONTENT_LENGTH),
            i < 8
        );
    }
}

#[tokio::test]
async fn a_replacement_during_the_read_is_discarded() {
    let site = assets("replace", 1);
    let path = site.path.join("0.css");
    let next = site.path.join("new");
    fs::write(&next, vec![2; 100_000]).unwrap();
    let old = asset(&site, 0).await.headers()[ETAG].clone();
    site.during(|| fs::rename(next, &path).unwrap());
    let first = asset(&site, 0).await;
    assert_ne!(first.headers()[ETAG], old);
    assert!(!first.headers().contains_key(CONTENT_LENGTH));
    site.finish();
    let new = asset(&site, 0).await;
    assert!(new.headers().contains_key(CONTENT_LENGTH));
    assert_eq!(
        decode(Encoding::Gzip, &bytes(new).await, 100_000, true),
        vec![2; 100_000]
    );
}

#[tokio::test]
async fn the_least_recently_used_copy_goes_first() {
    let site = assets("lru", 3);
    site.room_for_two();
    drop(asset(&site, 0).await);
    drop(asset(&site, 1).await);
    site.finish();
    assert!(asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
    drop(asset(&site, 2).await);
    site.finish();
    for i in [0, 2, 1] {
        assert_eq!(
            asset(&site, i).await.headers().contains_key(CONTENT_LENGTH),
            i != 1
        );
    }
}

#[tokio::test]
async fn a_slow_reader_still_counts_after_eviction() {
    let site = assets("held", 3);
    site.room_for_two();
    drop(asset(&site, 0).await);
    site.finish();
    let answer = asset(&site, 0).await;
    assert!(answer.headers().contains_key(CONTENT_LENGTH));
    let slow = bytes(answer).await;
    drop(asset(&site, 1).await);
    drop(asset(&site, 2).await);
    site.finish();
    assert!(!asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
    assert!(!asset(&site, 1).await.headers().contains_key(CONTENT_LENGTH));
    assert!(asset(&site, 2).await.headers().contains_key(CONTENT_LENGTH));
    assert_eq!(
        decode(Encoding::Gzip, &slow, 100_000, true),
        vec![1; 100_000]
    );
    drop(slow);
    site.finish();
    assert!(asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
    assert!(asset(&site, 1).await.headers().contains_key(CONTENT_LENGTH));
}

#[tokio::test]
async fn reload_releases_a_removed_site() {
    let site = assets("removed", 2);
    drop(asset(&site, 0).await);
    site.finish();
    assert!(asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
    let _in_flight = site.gateway.view.current();
    drop(asset(&site, 1).await);
    assert_eq!(site.gateway.copies.lock().waiting.len(), 1);
    site.reload("[[sites]]\nhost='other.example.com'\nport=8002");
    site.sweep();
    assert!(site.gateway.copies.lock().waiting.is_empty());
}

#[tokio::test]
async fn shutdown_interrupts_a_file_and_discards_the_queue() {
    let site = assets("stop", 2);
    drop(asset(&site, 0).await);
    drop(asset(&site, 1).await);
    let mut interrupted = false;
    site.during(|| {
        interrupted = true;
        site.stop();
    });
    assert!(interrupted, "no background reader");
    assert!(!asset(&site, 0).await.headers().contains_key(CONTENT_LENGTH));
}

#[tokio::test]
async fn a_replacement_before_work_begins_is_never_saved_under_the_old_key() {
    let site = assets("before", 1);
    drop(asset(&site, 0).await);
    let next = site.path.join("new");
    fs::write(&next, vec![2; 100_000]).unwrap();
    fs::rename(next, site.path.join("0.css")).unwrap();
    site.finish();
    assert!(site.gateway.copies.lock().active.is_none());
    assert_eq!(site.gateway.copies.lock().store.used.count(), 0);
    drop(asset(&site, 0).await);
    site.finish();
    let ready = asset(&site, 0).await;
    assert!(ready.headers().contains_key(CONTENT_LENGTH));
    fs::write(site.path.join("0.css"), vec![3; 100_001]).unwrap();
    let replacement = asset(&site, 0).await;
    assert_ne!(replacement.headers()[ETAG], ready.headers()[ETAG]);
    assert_eq!(
        decode(Encoding::Gzip, &bytes(replacement).await, 100_001, true),
        vec![3; 100_001]
    );
}

#[tokio::test]
async fn idle_copies_and_plain_decisions_expire_without_another_visit() {
    let site = assets("idle", 1);
    fs::write(site.path.join("file.css"), generated(100_000)).unwrap();
    drop(asset(&site, 0).await);
    drop(site.get(Encoding::Zstd).await);
    site.finish();
    let mut state = site.gateway.copies.lock();
    assert!(state.store.used.count() > 2048);
    state.store.sweep(
        std::time::Instant::now() + std::time::Duration::from_secs(600),
        site.gateway.view.current().folders(),
    );
    assert_eq!(state.store.used.count(), 0);
}

#[tokio::test]
async fn a_pending_file_never_delays_visitors_or_starts_twice() {
    let site = assets("pending", 1);
    drop(asset(&site, 0).await);
    let copies = &site.gateway.copies;
    let mut visits = 0;
    copies.next(&site.gateway.compressors, |_| {
        assert!(site.lookup(0).is_none());
        assert!(copies.lock().waiting.is_empty());
        visits += 1;
    });
    assert!(visits > 1);
    let busy: Vec<_> = (0..64)
        .map(|_| site.gateway.compressors.take(0, Encoding::Gzip).unwrap())
        .collect();
    let answer = asset(&site, 0).await;
    assert!(answer.headers().contains_key(CONTENT_LENGTH));
    assert_eq!(answer.headers()[CONTENT_ENCODING], "gzip");
    drop(busy);
}

#[tokio::test]
async fn only_eligible_public_files_up_to_one_mib_enter_the_queue() {
    let site = Site::new("eligible");
    for (length, accept, expected) in [
        (0, "gzip", false),
        (511, "gzip", false),
        (512, "gzip", true),
        (1 << 20, "zstd", true),
        ((1 << 20) + 1, "zstd", false),
        (600, "gzip;Q=0", false),
        (600, "gzip;q=1.01", false),
        (1024, "*, gzip;Q=0, zstd;q=0", false),
    ] {
        fs::write(site.path.join("file.css"), vec![0; length]).unwrap();
        drop(
            site.ask(Request::get("/file.css").header(ACCEPT_ENCODING, accept))
                .await,
        );
        assert_eq!(
            site.gateway.copies.lock().waiting.len(),
            usize::from(expected)
        );
        site.finish();
    }
}

#[tokio::test]
async fn sites_and_codings_share_one_budget_and_no_site_takes_it_all() {
    let a = assets("first", 4);
    let mut b = assets("second", 2);
    let mut c = assets("third", 1);
    let copies = &a.gateway.copies;
    for other in [&mut b, &mut c] {
        Arc::get_mut(&mut other.gateway).unwrap().copies = Arc::clone(copies);
    }
    let limit = 4 * (1024 + 256);
    copies.lock().store.room = limit;
    for other in [&b, &a] {
        for i in 0..2 {
            drop(asset(other, i).await);
        }
        other.finish();
    }
    for i in 2..4 {
        drop(asset(&a, i).await);
        a.finish();
        assert!(copies.lock().store.used.count() <= limit);
    }
    for i in 0..2 {
        assert!(asset(&b, i).await.headers().contains_key(CONTENT_LENGTH));
    }
    let third = || c.ask(Request::get("/0.css").header(ACCEPT_ENCODING, "zstd"));
    drop(third().await);
    c.finish();
    assert!(copies.lock().store.used.count() <= limit);
    assert!(third().await.headers().contains_key(CONTENT_LENGTH));
    assert!(!asset(&a, 2).await.headers().contains_key(CONTENT_LENGTH));
    assert!(asset(&a, 3).await.headers().contains_key(CONTENT_LENGTH));
}

fn gzip_six(input: &[u8]) -> Vec<u8> {
    use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, Status};

    let mut gzip = Deflate::new_with_config(DeflateConfig {
        level: 6,
        window_bits: 15 + 16,
        ..DeflateConfig::default()
    });
    let mut bytes = vec![0; input.len()];
    let status = gzip
        .compress(input, &mut bytes, DeflateFlush::Finish)
        .unwrap();
    assert_eq!(status, Status::StreamEnd);
    bytes.truncate(usize::try_from(gzip.total_out()).unwrap());
    bytes
}

#[tokio::test]
async fn different_gzip_bytes_with_one_weak_tag_decode_to_the_same_file() {
    let site = Site::new("level");
    let mut text = String::new();
    for n in 0..5000 {
        writeln!(text, "p:nth-child({n}) {{ color: red }}").unwrap();
    }
    fs::write(site.path.join("file.css"), &text).unwrap();
    let cold = site.get(Encoding::Gzip).await;
    let tag = cold.headers()[ETAG].clone();
    assert!(tag.as_bytes().starts_with(b"W/"));
    let streamed = bytes(cold).await;
    site.finish();
    let warm = site.get(Encoding::Gzip).await;
    assert_eq!(warm.headers()[ETAG], tag);
    let stored = bytes(warm).await;
    assert!(stored != streamed);
    assert!(
        stored == gzip_six(text.as_bytes()),
        "file gzip level changed"
    );
    for content in [stored, streamed] {
        assert_eq!(
            decode(Encoding::Gzip, &content, text.len(), true),
            text.as_bytes()
        );
    }
}

#[tokio::test]
async fn a_small_saving_is_remembered_but_a_large_one_round_trips_in_parts() {
    let site = Site::new("threshold");
    let noise = generated(96_000);
    for coding in Encoding::ALL {
        for length in [100_000, 196_000] {
            let mut input = noise.to_vec();
            input.resize(length, 0);
            fs::write(site.path.join("file.css"), &input).unwrap();
            let cold = site.get(coding).await;
            let sent = bytes(cold).await;
            assert!(sent.len() < length);
            site.finish();
            let mut warm = site.get(coding).await;
            if length == 100_000 {
                assert!(sent.len() * 10 > length * 9);
                assert!(!warm.headers().contains_key(CONTENT_ENCODING));
                assert_eq!(bytes(warm).await, input);
            } else {
                assert_eq!(warm.headers()[CONTENT_ENCODING], coding.name());
                let Answer::Compressed(body) = warm.body_mut() else {
                    panic!()
                };
                body.limit_parts(101);
                let mut received = Vec::new();
                while let Some(part) = body.frame().await {
                    let data = part.unwrap().into_data().unwrap();
                    assert!((1..=101).contains(&data.len()));
                    received.extend_from_slice(&data);
                }
                assert!(body.is_end_stream());
                assert!(received.len() * 10 <= length * 9);
                assert_eq!(decode(coding, &received, length, true), input);
            }
            assert!(site.gateway.copies.lock().waiting.is_empty());
        }
    }
}
