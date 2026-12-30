use std::fmt::Write;
use std::fs;
use std::os::unix::fs::symlink;

use http::{Request, header};
use http_body_util::BodyExt;

use super::*;
use crate::server::gateway::tests::gateway_at;

const FONT: &str = "/build/assets/face-BkX3f9aZ.woff2";

async fn reads(gateway: &Gateway) -> usize {
    gateway
        .disk
        .begin(|| READS.replace(0))
        .unwrap()
        .await
        .unwrap()
}

async fn get(gateway: &Arc<Gateway>, index: usize, name: &str) -> Option<Bytes> {
    let parts = Request::get(name)
        .header(header::ACCEPT_ENCODING, "gzip, zstd")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let revision = gateway.view.current();
    let site = &revision.config().sites[index];
    let response = gateway.file(&revision, site, &parts, false, false).await?;
    assert_eq!(response.status(), 200);
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    Some(response.into_body().collect().await.unwrap().to_bytes())
}

#[tokio::test]
async fn a_kept_font_belongs_to_one_open_release() {
    let path = std::env::temp_dir().join(format!("pitu-font-switch-{}", std::process::id()));
    let current = path.join("current");
    let config = path.join("pitu.toml");
    let old = vec![1; 200 * 1024];
    let new = vec![2; old.len()];
    for (release, body) in [("one", &old), ("two", &new)] {
        let public = path.join(release);
        fs::create_dir_all(public.join("build/assets")).unwrap();
        fs::write(public.join(&FONT[1..]), body).unwrap();
    }
    symlink("one", &current).unwrap();
    let text = "[[sites]]\nhost='example.com'\nport=8001\n";
    fs::write(&config, format!("{text}public='{}'", current.display())).unwrap();
    let gateway = Arc::new(gateway_at("", 8001).0);
    gateway.view.live().reload(&config).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), old);
    assert!(reads(&gateway).await > 0);

    symlink("two", path.join("next")).unwrap();
    fs::rename(path.join("next"), &current).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), old);
    assert_eq!(
        reads(&gateway).await,
        0,
        "the second request read the font again"
    );

    gateway.view.live().reload(&config).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), new);
    assert!(reads(&gateway).await > 0);
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), new);
    assert_eq!(reads(&gateway).await, 0);
    fs::remove_file(current.join(&FONT[1..])).unwrap();
    assert!(get(&gateway, 0, FONT).await.is_none());
    fs::write(current.join(&FONT[1..]), &new).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), new);
    reads(&gateway).await;

    // Even under the same open folder, replacing a file invalidates the saved facts.
    fs::write(path.join("replacement"), &old).unwrap();
    fs::rename(path.join("replacement"), current.join(&FONT[1..])).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), old);
    assert!(reads(&gateway).await > 0);

    fs::write(
        &config,
        format!(
            "{text}public='{}'\nresponse.immutable=[]",
            current.display()
        ),
    )
    .unwrap();
    gateway.view.live().reload(&config).unwrap();
    assert_eq!(get(&gateway, 0, FONT).await.unwrap(), old);
    assert!(reads(&gateway).await > 0);
    fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn both_sites_and_bytes_with_visitors_share_two_mib() {
    let path = std::env::temp_dir().join(format!("pitu-font-budget-{}", std::process::id()));
    let mut text = String::new();
    for site in ["one", "two"] {
        let public = path.join(site);
        fs::create_dir_all(public.join("build/assets")).unwrap();
        for i in 0..6 {
            let name = format!("build/assets/{i}-BkX3f9aZ.png");
            fs::write(public.join(name), vec![i; 256 * 1024]).unwrap();
        }
        writeln!(
            text,
            "[[sites]]\nhost='{site}.example.com'\nport=8001\npublic='{}'",
            public.display()
        )
        .unwrap();
    }
    let config = path.join("pitu.toml");
    fs::write(&config, text).unwrap();
    let gateway = Arc::new(gateway_at("", 8001).0);
    gateway.view.live().reload(&config).unwrap();
    let mut held = Vec::new();
    for i in 0..12 {
        let name = format!("/build/assets/{}-BkX3f9aZ.png", i / 2);
        let bytes = get(&gateway, i % 2, &name).await.unwrap();
        assert_eq!(bytes.len(), 256 * 1024);
        held.push(bytes.slice(..1));
        reads(&gateway).await;
        drop(get(&gateway, i % 2, &name).await.unwrap());
        if i < 2 {
            assert_eq!(reads(&gateway).await, 0);
        } else if i >= 8 {
            assert!(reads(&gateway).await > 0);
        }
    }
    drop(held);
    for _ in 0..2 {
        reads(&gateway).await;
        drop(
            get(&gateway, 0, "/build/assets/0-BkX3f9aZ.png")
                .await
                .unwrap(),
        );
    }
    assert_eq!(reads(&gateway).await, 0);
    fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn only_hashed_public_build_files_that_need_more_than_one_part_are_kept() {
    let path = std::env::temp_dir().join(format!("pitu-font-names-{}", std::process::id()));
    fs::create_dir_all(path.join("build/assets")).unwrap();
    let config = path.join("pitu.toml");
    let text = "[[sites]]\nhost='example.com'\nport=8001\n";
    fs::write(
        &config,
        format!(
            "{text}public='{0}'\nstorage='{0}'\nresponse.immutable=['/build/assets','/storage']",
            path.display()
        ),
    )
    .unwrap();
    let gateway = Arc::new(gateway_at("", 8001).0);
    gateway.view.live().reload(&config).unwrap();
    for (name, length, kept) in [
        ("face.woff2", 100_000, false),
        ("face-calendar.woff2", 100_000, false),
        ("face-1234567.woff2", 100_000, false),
        ("face-12345678.woff2", ANSWER_BUFFER, false),
        ("face-12345678.woff2", 256 * 1024 + 1, false),
        ("face-12345678.woff2", 100_000, true),
        ("face.12345678.png", 100_000, true),
    ] {
        fs::write(path.join("build/assets").join(name), vec![3; length]).unwrap();
        for prefix in ["", "/storage"] {
            let url = format!("{prefix}/build/assets/{name}");
            assert_eq!(get(&gateway, 0, &url).await.unwrap().len(), length);
            reads(&gateway).await;
            assert_eq!(get(&gateway, 0, &url).await.unwrap().len(), length);
            assert_eq!(
                reads(&gateway).await == 0,
                kept && prefix.is_empty(),
                "{url}"
            );
        }
    }
    for name in [
        "../face-12345678.png",
        "%2fface-12345678.png",
        "face-12345678.php.png",
    ] {
        assert!(
            get(&gateway, 0, &format!("/build/assets/{name}"))
                .await
                .is_none()
        );
    }
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn a_whole_build_is_always_an_unconditional_public_get() {
    use http::{HeaderMap, Method};
    let prefixes = ["/build/assets".to_owned(), "/storage".to_owned()];
    for path in [
        FONT,
        "/%62uild/assets/a.12345678.png",
        "/other/a.12345678.png",
        "/storage/face-BkX3f9aZ.woff2",
        "/storage/build/assets/face-BkX3f9aZ.woff2",
    ] {
        let wanted = files::path::find(path, true).unwrap();
        for method in [Method::GET, Method::HEAD] {
            let allows = |headers| Question::new(&method, &headers).whole_build(&wanted, &prefixes);
            let public = path == FONT || path.starts_with("/%62");
            assert_eq!(allows(HeaderMap::new()), public && method == Method::GET);
            for name in [
                header::IF_MATCH,
                header::IF_NONE_MATCH,
                header::IF_RANGE,
                header::RANGE,
                header::IF_MODIFIED_SINCE,
                header::IF_UNMODIFIED_SINCE,
            ] {
                let mut headers = HeaderMap::new();
                headers.append(&name, "invalid".parse().unwrap());
                headers.append(&name, "x".repeat(16_384).parse().unwrap());
                assert!(!allows(headers));
            }
        }
    }
}
