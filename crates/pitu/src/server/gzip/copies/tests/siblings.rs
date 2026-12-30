//! Files supplied by the build, on the same disk thread as the original.

use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    ETAG, IF_MATCH, IF_NONE_MATCH, IF_RANGE, LAST_MODIFIED, RANGE, VARY,
};
use http::{Request, Version};

use super::super::Copies;
use super::{Site, assets, bytes};
use crate::files::folder::OPENS;

async fn opens(site: &Site) -> usize {
    site.gateway
        .disk
        .begin(|| OPENS.replace(0))
        .unwrap()
        .await
        .unwrap()
}

#[tokio::test]
async fn only_the_first_miss_costs_an_open_per_accepted_coding() {
    let site = Site::new("misses");
    let path = "/build/assets/app-BkX3f9aZ.css";
    fs::create_dir_all(site.path.join("build/assets")).unwrap();
    let file = site.path.join(&path[1..]);
    fs::write(&file, [1; 512]).unwrap();
    for (name, count) in [("/", 0), ("/missing.css", 1), (path, 6), (path, 3)] {
        let answer = site
            .try_ask(Request::get(name).header(ACCEPT_ENCODING, "*"))
            .await;
        assert_eq!(answer.is_some(), name == path);
        assert_eq!(opens(&site).await, count, "{name}");
    }
    fs::write(file, [2; 513]).unwrap();
    for (accept, count) in [("br", 4), ("*", 5), ("*", 3)] {
        site.ask(Request::get(path).header(ACCEPT_ENCODING, accept))
            .await;
        assert_eq!(opens(&site).await, count, "{accept}");
    }
}

#[tokio::test]
async fn weights_then_files_on_disk_then_kept_copies() {
    let site = assets("order", 1);
    site.lookup(0);
    site.finish();
    assert!(site.lookup(0).is_some());
    for name in ["zst", "br", "gz"] {
        fs::write(site.path.join(format!("0.css.{name}")), name).unwrap();
    }
    for (lines, coding, data) in [
        (&["*"][..], "zstd", "zst"),
        (&["br", "gzip"], "br", "br"),
        (&["gzip", "zstd;q=0.99, br;q=0.9"], "gzip", "gz"),
        (&["gzip;q=0.7, zstd;q=0.8", "BR"], "br", "br"),
        (&["*, br;q=0, zstd;q=0"], "gzip", "gz"),
        (&["br, x-gzip", "Br;q=0"], "gzip", "gz"),
    ] {
        let mut request = Request::get("/0.css");
        for line in lines {
            request = request.header(ACCEPT_ENCODING, *line);
        }
        let answer = site.ask(request).await;
        assert_eq!(answer.headers()[CONTENT_ENCODING], coding, "{lines:?}");
        assert_eq!(bytes(answer).await, data, "{lines:?}");
    }
    assert!(site.gateway.copies.lock().waiting.is_empty());
    fs::remove_file(site.path.join("0.css.gz")).unwrap();
    for (accept, coding) in [("gzip, br;q=0.9", "gzip"), ("gzip, br", "br")] {
        let answer = site
            .ask(Request::get("/0.css").header(ACCEPT_ENCODING, accept))
            .await;
        assert_eq!(answer.headers()[CONTENT_ENCODING], coding);
    }
}

#[tokio::test]
async fn the_original_decides_conditions_and_ranges_even_for_brotli() {
    let site = assets("conditions-br", 1);
    let path = "/0.css";
    let data = vec![2; 70_000];
    fs::write(site.path.join("0.css.br"), &data).unwrap();
    let plain = site.ask(Request::get(path)).await;
    let strong = plain.headers()[ETAG].to_str().unwrap();
    let weak = format!("W/{strong}");
    let modified = &plain.headers()[LAST_MODIFIED];
    assert_eq!(plain.headers()[VARY], "Accept-Encoding");
    let ask = |builder: http::request::Builder| site.ask(builder.header(ACCEPT_ENCODING, "br"));
    let answer = ask(Request::get(path).version(Version::HTTP_2)).await;
    let fields = answer.headers();
    assert_eq!(fields[ETAG], weak);
    assert_eq!(fields[LAST_MODIFIED], modified);
    assert_eq!(fields[VARY], "Accept-Encoding");
    assert_eq!(fields[CONTENT_TYPE], "text/css; charset=utf-8");
    assert_eq!(fields[CONTENT_ENCODING], "br");
    assert_eq!(fields[CONTENT_LENGTH], "70000");
    assert!(!fields.contains_key(ACCEPT_RANGES));
    assert_eq!(bytes(answer).await, data);
    assert_eq!(opens(&site).await, 3);
    for (builder, status) in [
        (Request::head(path), 200),
        (Request::get(path).header(IF_NONE_MATCH, &weak), 304),
        (Request::get(path).header(IF_NONE_MATCH, strong), 304),
    ] {
        let answer = ask(builder).await;
        assert_eq!(answer.status(), status);
        assert_eq!(answer.headers()[ETAG], weak);
        assert_eq!(answer.headers()[LAST_MODIFIED], modified);
        assert_eq!(answer.headers()[VARY], "Accept-Encoding");
        assert!(!answer.headers().contains_key(CONTENT_ENCODING));
        assert!(!answer.headers().contains_key(CONTENT_LENGTH));
        assert!(bytes(answer).await.is_empty());
        assert_eq!(opens(&site).await, 1);
    }
    // Even ignored Range and If-Range fields rule out the Brotli copy.
    for builder in [
        Request::head(path).header(RANGE, "bytes=0-1"),
        Request::get(path).header(RANGE, "items=0-1"),
        Request::get(path).header(IF_RANGE, strong),
    ] {
        let answer = ask(builder).await;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()[ETAG], strong);
        assert_eq!(answer.headers()[CONTENT_LENGTH], "100000");
        assert!(!answer.headers().contains_key(CONTENT_ENCODING));
        assert!(!answer.headers().contains_key(CONTENT_RANGE));
        assert_eq!(opens(&site).await, 1);
    }
    let range = ask(Request::get(path).header(RANGE, "bytes=69999-70002")).await;
    assert_eq!(range.status(), 206);
    assert_eq!(range.headers()[CONTENT_RANGE], "bytes 69999-70002/100000");
    assert_eq!(range.headers()[ETAG], strong);
    assert_eq!(bytes(range).await, [1; 4].as_slice());
    for builder in [
        Request::get(path)
            .header(RANGE, "bytes=1-")
            .header(IF_RANGE, weak),
        Request::get(path).header(IF_MATCH, strong),
    ] {
        let answer = ask(builder).await;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()[ETAG], strong);
        assert_eq!(bytes(answer).await, vec![1; 100_000]);
    }
    assert_eq!(opens(&site).await, 3);
}

#[tokio::test]
async fn only_a_smaller_nonempty_plain_file_at_least_as_new_counts() {
    let site = assets("unsafe", 6);
    let outside = assets("outside", 1);
    fs::write(outside.path.join("0.css"), "outside").unwrap();
    symlink(outside.path.join("0.css"), site.path.join("0.css.br")).unwrap();
    fs::create_dir(site.path.join("1.css.br")).unwrap();
    fs::write(site.path.join("2.css.br"), []).unwrap();
    fs::write(site.path.join("3.css.br"), vec![2; 100_000]).unwrap();
    fs::write(site.path.join("4.css.br"), vec![2; 100_001]).unwrap();
    let old = site.path.join("5.css.br");
    fs::write(&old, "old").unwrap();
    let time = UNIX_EPOCH + Duration::new(1000, 500);
    fs::File::open(&old).unwrap().set_modified(time).unwrap();
    let original = site.path.join("5.css");
    fs::File::open(&original)
        .unwrap()
        .set_modified(time + Duration::from_nanos(1))
        .unwrap();
    for index in 0..6 {
        let answer = site
            .ask(Request::get(format!("/{index}.css")).header(ACCEPT_ENCODING, "br"))
            .await;
        assert!(!answer.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(bytes(answer).await, vec![1; 100_000]);
        assert_eq!(opens(&site).await, 2);
    }
    fs::File::open(original)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let answer = site
        .ask(Request::get("/5.css").header(ACCEPT_ENCODING, "br"))
        .await;
    assert_eq!(bytes(answer).await, "old");
}

/// As brotli 1.0, zstd on a Mac and the gzip of Apple leave it.
#[tokio::test]
async fn a_copy_with_the_time_of_the_original_cut_short_counts() {
    let site = assets("cut-time", 1);
    let copy = site.path.join("0.css.br");
    fs::write(&copy, "copy").unwrap();
    let set = |path: &std::path::Path, nanos| {
        let time = UNIX_EPOCH + Duration::new(1000, nanos);
        fs::File::open(path).unwrap().set_modified(time).unwrap();
    };
    set(&site.path.join("0.css"), 987_654_321);
    for (nanos, counts) in [
        (987_654_321, true),
        (987_654_000, true),
        (987_000_000, true),
        (0, true),
        (987_653_000, false),
        (900_000_000, false),
        (1, false),
    ] {
        set(&copy, nanos);
        let revision = site.gateway.view.current();
        site.gateway.copies.sweep(revision.folders());
        let answer = site
            .ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"))
            .await;
        let is_copy = answer.headers().contains_key(CONTENT_ENCODING);
        assert_eq!(is_copy, counts, "{nanos}");
    }
}

/// A program that writes the copy beside a running site has not finished it yet.
#[tokio::test]
async fn a_copy_that_was_just_written_waits_for_two_seconds() {
    let mut site = assets("unsettled", 1);
    fs::write(site.path.join("0.css.br"), "the first half").unwrap();
    let ask = || Request::get("/0.css").header(ACCEPT_ENCODING, "br");
    // By this clock the last change was a moment ago, by the usual one of the tests long ago.
    let early = Copies::new(|| UNIX_EPOCH);
    let usual = std::mem::replace(&mut Arc::get_mut(&mut site.gateway).unwrap().copies, early);
    let answer = site.ask(ask()).await;
    assert!(!answer.headers().contains_key(CONTENT_ENCODING));
    assert_eq!(bytes(answer).await, vec![1; 100_000]);
    Arc::get_mut(&mut site.gateway).unwrap().copies = usual;
    let answer = site.ask(ask()).await;
    assert_eq!(bytes(answer).await, "the first half");
}

#[tokio::test]
async fn a_refusal_cannot_be_undone_by_another_field_or_a_wildcard() {
    let site = assets("refusal", 1);
    fs::write(site.path.join("0.css.br"), "brotli").unwrap();
    for accept in [
        "",
        "identity",
        "br;q=.4",
        "br;q=1.001",
        &"a".repeat(1025),
        "br;q=0",
    ] {
        for other in ["*", "Br", "identity"] {
            let request = Request::get("/0.css")
                .header(ACCEPT_ENCODING, other)
                .header(ACCEPT_ENCODING, accept)
                .header(ACCEPT_ENCODING, "br;q=0, gzip;q=0, zstd;q=0");
            let answer = site.ask(request).await;
            assert_eq!(bytes(answer).await, vec![1; 100_000]);
            assert_eq!(opens(&site).await, 1);
        }
    }
    let answer = site
        .ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"))
        .await;
    assert_eq!(bytes(answer).await, "brotli");
}

#[tokio::test]
async fn only_eligible_public_originals_lead_to_a_sibling() {
    let site = assets("eligible-br", 1);
    let uploads = assets("ineligible", 1);
    for folder in [&site, &uploads] {
        fs::write(folder.path.join("0.css.br"), "encoded").unwrap();
        fs::write(folder.path.join("0.css.gz"), "encoded").unwrap();
    }
    for (name, size) in [("short.css", 511), ("image.jpg", 1024)] {
        fs::write(site.path.join(name), vec![1; size]).unwrap();
        fs::write(site.path.join(format!("{name}.br")), "encoded").unwrap();
    }
    let config = format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'\nstorage='{}'\n",
        site.path.display(),
        uploads.path.display()
    );
    site.reload(&config);
    let get = |path: &'static str| site.ask(Request::get(path).header(ACCEPT_ENCODING, "br"));
    for path in ["/storage/0.css", "/short.css", "/image.jpg", "/0.css.br"] {
        let answer = get(path).await;
        assert!(!answer.headers().contains_key(CONTENT_ENCODING));
        if path == "/0.css.br" {
            assert_eq!(answer.headers()[CONTENT_TYPE], "application/x-brotli");
            assert_eq!(bytes(answer).await, "encoded");
        }
        assert_eq!(opens(&site).await, 1);
    }
    // No copy beside an upload counts, and a visitor who only takes br gets its strong tag.
    let upload = get("/storage/0.css").await;
    assert!(upload.headers()[ETAG].as_bytes().starts_with(b"\""));
    opens(&site).await;
    drop(
        site.ask(Request::get("/storage/0.css").header(ACCEPT_ENCODING, "gzip"))
            .await,
    );
    assert_eq!(opens(&site).await, 1);
    assert_eq!(bytes(get("/0.css").await).await, "encoded");
    site.reload(&(config + "response.compress=false"));
    let answer = get("/0.css").await;
    assert!(!answer.headers().contains_key(VARY));
    assert_eq!(bytes(answer).await, vec![1; 100_000]);
}

#[tokio::test]
async fn a_new_release_never_sends_the_previous_sibling() {
    let site = assets("old", 1);
    let next = assets("new", 1);
    fs::write(site.path.join("0.css.br"), "previous").unwrap();
    let get = || site.ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"));
    assert_eq!(bytes(get().await).await, "previous");
    site.reload(&format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'",
        next.path.display()
    ));
    assert_eq!(bytes(get().await).await, vec![1; 100_000]);
}

#[tokio::test]
async fn a_miss_ends_at_the_next_sweep_and_never_holds_a_file_place() {
    let site = assets("sweep-br", 1);
    let get = || site.ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"));
    drop(get().await);
    fs::write(site.path.join("0.css.br"), "added").unwrap();
    assert_eq!(bytes(get().await).await, vec![1; 100_000]);
    site.gateway
        .copies
        .sweep(site.gateway.view.current().folders());
    let files = &site.gateway.load.files;
    assert_eq!(files.count(), 0);
    let limit = site.gateway.view.current().server().connections();
    let held = files.hold(usize::try_from(limit).unwrap() - 1);
    assert_eq!(bytes(get().await).await, vec![1; 100_000]);
    drop(held);
    // Connections to applications share this room.
    let held = site
        .gateway
        .load
        .upstreams
        .hold(usize::try_from(limit).unwrap() - 1);
    assert_eq!(bytes(get().await).await, vec![1; 100_000]);
    drop(held);
    assert_eq!(bytes(get().await).await, "added");
    assert_eq!(files.count(), 0);
}

#[tokio::test]
async fn a_changed_sibling_cannot_finish_a_download() {
    let site = assets("cut-br", 1);
    let path = site.path.join("0.css.br");
    fs::write(&path, vec![2; 80_000]).unwrap();
    let answer = site
        .ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"))
        .await;
    assert_eq!(site.gateway.load.files.count(), 1);
    fs::write(path, "changed").unwrap();
    assert!(
        http_body_util::BodyExt::collect(answer.into_body())
            .await
            .is_err()
    );
    assert_eq!(site.gateway.load.files.count(), 0);
}

/// The same file on the disk under two names, and then in two releases.
#[tokio::test]
async fn a_miss_belongs_to_its_name_and_its_release() {
    let site = assets("miss-name", 1);
    let next = Site::new("miss-release");
    let original = site.path.join("0.css");
    fs::hard_link(&original, site.path.join("alias.css")).unwrap();
    fs::hard_link(&original, next.path.join("0.css")).unwrap();
    fs::write(site.path.join("alias.css.br"), "alias").unwrap();
    fs::write(next.path.join("0.css.br"), "next").unwrap();
    let ask = |name: &'static str| site.ask(Request::get(name).header(ACCEPT_ENCODING, "br"));
    assert_eq!(bytes(ask("/0.css").await).await, vec![1; 100_000]);
    assert_eq!(bytes(ask("/alias.css").await).await, "alias");
    site.reload(&format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'",
        next.path.display()
    ));
    assert_eq!(bytes(ask("/0.css").await).await, "next");
}

#[tokio::test]
async fn a_missing_kind_does_not_hide_another_one() {
    let site = assets("miss-kinds", 3);
    for (index, name) in ["zst", "br", "gz"].into_iter().enumerate() {
        fs::write(site.path.join(format!("{index}.css.{name}")), name).unwrap();
        for _ in 0..2 {
            let request = Request::get(format!("/{index}.css")).header(ACCEPT_ENCODING, "*");
            assert_eq!(bytes(site.ask(request).await).await, name);
        }
    }
}

#[tokio::test]
async fn three_hundred_files_without_copies_cost_nothing_more_the_second_time() {
    let site = Site::new("miss-many");
    for index in 0..300 {
        fs::write(site.path.join(format!("{index}.css")), [1; 512]).unwrap();
    }
    for count in [4 * 300, 300, 300] {
        for index in 0..300 {
            let request = Request::get(format!("/{index}.css"));
            drop(site.ask(request.header(ACCEPT_ENCODING, "*")).await);
        }
        assert_eq!(opens(&site).await, count);
    }
}

#[tokio::test]
async fn the_table_of_misses_is_bounded_and_keeps_its_room() {
    let site = assets("miss-limit", 2);
    let copies = &site.gateway.copies;
    copies.lock().misses.extend((0..1023).map(|key| (key, 0)));
    for (path, accept, count) in [
        ("/0.css", "br", 2),
        ("/1.css", "br", 2),
        ("/0.css", "br", 1),
        ("/1.css", "br", 2),
        // One that is in the full table can still learn about the other kinds.
        ("/0.css", "*", 3),
        ("/0.css", "*", 1),
    ] {
        drop(
            site.ask(Request::get(path).header(ACCEPT_ENCODING, accept))
                .await,
        );
        assert_eq!(opens(&site).await, count, "{path} {accept}");
    }
    let room = copies.lock().misses.capacity();
    copies.sweep(site.gateway.view.current().folders());
    let state = copies.lock();
    assert_eq!((state.misses.len(), state.misses.capacity()), (0, room));
}

/// It cannot become usable without a change, and then waits for the next sweep like a new one.
#[tokio::test]
async fn a_rejected_copy_is_looked_at_once_until_the_next_sweep() {
    let site = assets("rejected", 1);
    let copy = site.path.join("0.css.br");
    fs::write(&copy, vec![2; 100_000]).unwrap();
    let ask = || site.ask(Request::get("/0.css").header(ACCEPT_ENCODING, "br"));
    for count in [2, 1] {
        assert_eq!(bytes(ask().await).await, vec![1; 100_000]);
        assert_eq!(opens(&site).await, count);
    }
    fs::write(&copy, "smaller").unwrap();
    assert_eq!(bytes(ask().await).await, vec![1; 100_000]);
    let folders = site.gateway.view.current();
    site.gateway.copies.sweep(folders.folders());
    assert_eq!(bytes(ask().await).await, "smaller");
}
