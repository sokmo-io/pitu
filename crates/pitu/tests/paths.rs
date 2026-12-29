//! All visitor engines ask the same question before looking for a file or an application.

use http::{Request, Version};
use pitu::acme::Challenges;
use pitu::config::Config;
use pitu::forwarding::Peer;
use pitu::proxy::{Action, Https, decide};
use pitu::routing::Router;

const SITE: &str =
    "[[sites]]\nhost = 'example.com'\nredirect_from = ['www.example.com']\nport = 8001\n";
const RULES: &str = "
[[sites.paths]]
exact = '/app/deeper'
block = true
[[sites.paths]]
prefix = '/app'
block = true
[[sites.paths]]
exact = '/one'
block = true
";

fn router(rules: &str) -> Router<'static> {
    Router::owned(Config::parse(&format!("{SITE}{rules}")).unwrap()).unwrap()
}

fn answer(router: &Router<'_>, request: Request<()>, https: Https<'_>) -> u16 {
    let peer = Peer {
        address: [192, 0, 2, 1].into(),
        names: None,
        port: 80,
    };
    let mut parts = request.into_parts().0;
    let uri = parts.uri.clone();
    let result = decide(router, https, &mut parts, &peer).1;
    assert_eq!(parts.uri, uri);
    match result {
        Ok(Action::Proxy(_)) => 200,
        Ok(Action::Redirect(_, target)) => {
            assert!(
                target
                    .as_bytes()
                    .ends_with(uri.path_and_query().unwrap().as_str().as_bytes())
            );
            308
        }
        Ok(Action::Challenge(value)) => {
            assert_eq!(&*value, "answer");
            200
        }
        Err(reason) => reason.status().as_u16(),
    }
}

fn plain(challenges: &Challenges) -> Https<'_> {
    Https {
        port: None,
        covers: &|_| true,
        challenges,
    }
}

#[test]
fn paths_are_case_sensitive_and_stop_at_segment_boundaries() {
    let router = router(RULES);
    let challenges = Challenges::default();
    let https = plain(&challenges);
    for (target, expected) in [
        ("/app", 404),
        ("//app///", 404),
        ("/app/deeper/more", 404),
        ("/%61pp%2Fchat?next=/other", 404),
        ("/app%5cchat", 404),
        (r"/app\chat", 404),
        ("/apple", 200),
        ("/App", 200),
        ("/one/", 404),
        ("/one/item", 200),
        ("/%2561pp", 200),
        ("/one%252f", 200),
        ("/one%3Fmore", 200),
        ("/o%6ee?bad=%", 404),
        ("/un%2Fchanged//?path=/app&x=%00", 200),
        ("/app/..", 400),
        ("/app/%2e", 400),
        ("/%00", 400),
        ("/%", 400),
    ] {
        for version in [Version::HTTP_11, Version::HTTP_2] {
            let request = Request::builder()
                .uri(target)
                .version(version)
                .header("host", "example.com")
                .body(())
                .unwrap();
            assert_eq!(answer(&router, request, https), expected, "{target}");
        }
    }
}

#[test]
fn paths_apply_before_body_size_and_upgrades() {
    let router = router(RULES);
    for method in [
        "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "OTHER",
    ] {
        let request = Request::builder()
            .method(method)
            .uri("/app")
            .header("host", "example.com")
            .header("content-length", "999999999")
            .body(())
            .unwrap();
        assert_eq!(answer(&router, request, plain(&Challenges::default())), 404);
    }
    let request = Request::builder()
        .uri("/app/chat")
        .header("host", "example.com")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .body(())
        .unwrap();
    assert_eq!(answer(&router, request, plain(&Challenges::default())), 404);
}

#[test]
fn paths_are_checked_before_redirects_but_blocked_after_challenges_and_redirects() {
    let router = router("[[sites.paths]]\nprefix = '/'\nblock = true");
    let challenges = Challenges::default();
    let _token = challenges.wait("example.com", "token", "answer").unwrap();
    for (host, path, port, expected) in [
        (
            "example.com",
            "/.well-known/acme-challenge/token",
            Some(443),
            200,
        ),
        (
            "example.com",
            "/.well-known/acme-challenge/other",
            None,
            404,
        ),
        ("example.com", "/", None, 404),
        ("example.com", "/%61//?b", Some(443), 308),
        ("www.example.com", "/a", None, 308),
        ("example.com", "/bad%", Some(443), 400),
        ("www.example.com", "/..", None, 400),
    ] {
        let request = Request::builder()
            .uri(path)
            .header("host", host)
            .body(())
            .unwrap();
        let https = Https {
            port,
            ..plain(&challenges)
        };
        assert_eq!(answer(&router, request, https), expected, "{path}");
    }
}

#[test]
fn without_paths_odd_spellings_still_reach_the_application() {
    let router = router("");
    for path in ["/%", "/%00", "/./", "/%2E./", "/a//b?next=/app"] {
        let request = Request::builder()
            .uri(path)
            .header("host", "example.com")
            .body(())
            .unwrap();
        assert_eq!(answer(&router, request, plain(&Challenges::default())), 200);
    }
}
