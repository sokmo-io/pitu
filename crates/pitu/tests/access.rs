//! The client and all readings of the path take part in the same decision.

use std::fmt::Write as _;

use http::{Request, Version};
use pitu::acme::Challenges;
use pitu::config::Config;
use pitu::forwarding::Peer;
use pitu::proxy::{Action, Https, decide};
use pitu::routing::Router;

const SITE: &str = "
[networks]
office = ['192.0.2.0/24', '2001:db8::/32']
front = ['203.0.113.1']
[[sites]]
host = 'example.com'
redirect_from = ['www.example.com']
port = 8001
trusted_proxies = {from = ['front'], header = 'x-forwarded-for'}
access = { allow = ['office'], deny = ['192.0.2.3'] }
";

fn status(router: &Router<'_>, peer: &str, request: Request<()>, https: Https<'_>) -> u16 {
    let peer = Peer {
        address: peer.parse().unwrap(),
        names: None,
        port: 80,
    };
    match decide(router, https, &mut request.into_parts().0, &peer).1 {
        Ok(Action::Proxy(_)) => 200,
        Ok(Action::Redirect(..)) => 308,
        Ok(Action::Challenge(answer)) => {
            assert_eq!(&*answer, "proof");
            200
        }
        Err(refusal) => refusal.status().as_u16(),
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
fn every_access_rule_must_accept_the_established_client() {
    let config = Config::parse(&format!(
        "{SITE}
        [[sites.paths]]
        prefix = '/a'
        access.deny = ['192.0.2.2']
        [[sites.paths]]
        exact = '/a/b'
        access.allow = ['192.0.2.0/25','198.51.100.1']
        [[sites.paths]]
        exact = '/a/up'
        public = true
        [[sites.paths]]
        exact = '/index.php/up'
        public = true
        [[sites.paths]]
        prefix = '/private'
        block = true
        [[sites.paths]]
        exact = '/private/up'
        public = true"
    ))
    .unwrap();
    let router = Router::owned(config).unwrap();
    for (peer, stated, path, expected) in [
        ("192.0.2.1", "192.0.2.3", "/a/b", 200),
        ("192.0.2.2", "", "/a/b", 403),
        ("192.0.2.130", "", "/a/b", 403),
        ("192.0.2.130", "", "/a/b/c", 200),
        ("192.0.2.3", "", "/", 403),
        ("192.0.2.3", "", "*", 403),
        ("198.51.100.1", "192.0.2.1", "/a/b", 403),
        ("203.0.113.1", "::ffff:192.0.2.1", "/a/b", 200),
        ("203.0.113.1", "192.0.2.1, 192.0.2.2", "/a/b", 403),
        ("::ffff:192.0.2.3", "", "/", 403),
        ("2001:db8::1", "", "/", 200),
        ("2001:db8::1", "", "/a/b", 403),
        ("192.0.2.2", "", "/A/b", 200),
        ("192.0.2.2", "", "/apple", 200),
        ("192.0.2.2", "", "/a/up?ok", 200),
        ("192.0.2.3", "", "/a/up", 200),
        ("192.0.2.3", "", "/private/up", 404),
        ("192.0.2.3", "", "/index.php/up", 403),
        ("192.0.2.3", "", "/a/%2e/up", 400),
        ("192.0.2.3", "", "/%00", 400),
        ("192.0.2.3", "", "/%", 400),
    ] {
        for version in [Version::HTTP_11, Version::HTTP_2] {
            let request = Request::builder()
                .uri(path)
                .method(if path == "*" { "OPTIONS" } else { "GET" })
                .version(version)
                .header("host", "example.com")
                .header("x-forwarded-for", stated)
                .body(())
                .unwrap();
            assert_eq!(
                status(&router, peer, request, plain(&Challenges::default())),
                expected,
                "{peer} {path}"
            );
        }
    }
}

#[test]
fn site_access_follows_challenges_and_redirects_and_precedes_the_body() {
    let router = Router::owned(Config::parse(SITE).unwrap()).unwrap();
    let challenges = Challenges::default();
    let _waiting = challenges.wait("example.com", "token", "proof").unwrap();
    for (path, host, port, expected) in [
        (
            "/.well-known/acme-challenge/token",
            "example.com",
            Some(443),
            200,
        ),
        (
            "/.well-known/acme-challenge/other",
            "example.com",
            None,
            403,
        ),
        ("/", "example.com", Some(443), 308),
        ("/", "www.example.com", None, 308),
        ("/", "example.com", None, 403),
    ] {
        let request = Request::builder()
            .uri(path)
            .header("host", host)
            .header("content-length", "999999999")
            .body(())
            .unwrap();
        assert_eq!(
            status(
                &router,
                "192.0.2.3",
                request,
                Https {
                    port,
                    ..plain(&challenges)
                }
            ),
            expected,
            "{path}"
        );
    }
}

#[test]
fn no_spelling_or_order_of_entries_opens_a_protected_path() {
    let rules = [
        "prefix = '/a'\naccess.deny = ['192.0.2.1']",
        "exact = '/a/up'\npublic = true",
        "prefix = '/'\naccess.allow = ['0.0.0.0/0']",
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let mut config = SITE.to_owned();
        for i in order {
            writeln!(config, "[[sites.paths]]\n{}", rules[i]).unwrap();
        }
        let router = Router::owned(Config::parse(&config).unwrap()).unwrap();
        for start in [
            "/",
            "//",
            "//host/",
            "/index.php/",
            "//x/index%2ephp/",
            "/index.php",
        ] {
            for a in ["a", "%61"] {
                for slash in ["/", "//", "%2F", "%5c", r"\"] {
                    for end in ["up", "up/", "%75p", "up//", "up/more", "b"] {
                        let path = format!("{start}{a}{slash}{end}");
                        let request = Request::builder()
                            .uri(&path)
                            .header("host", "example.com")
                            .body(())
                            .unwrap();
                        let expected = if path == "/a/up" { 200 } else { 403 };
                        assert_eq!(
                            status(&router, "192.0.2.1", request, plain(&Challenges::default())),
                            expected,
                            "{path} {order:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_failed_reload_preserves_the_last_network_and_a_good_one_replaces_it() {
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("access-reload.toml");
    let live = pitu::live::Live::new(Config::parse(SITE).unwrap()).unwrap();
    for (network, valid, expected) in [("192.0.2.1/24", false, 200), ("192.0.2.2", true, 403)] {
        std::fs::write(&file, SITE.replace("192.0.2.0/24", network)).unwrap();
        assert_eq!(live.reload(&file).is_ok(), valid);
        let request = Request::builder()
            .uri("/")
            .header("host", "example.com")
            .body(())
            .unwrap();
        assert_eq!(
            status(
                &live.current(),
                "192.0.2.1",
                request,
                plain(&Challenges::default())
            ),
            expected
        );
    }
}
