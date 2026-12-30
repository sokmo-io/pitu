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

const DEFAULT_SITE: &str = "[[sites]]\nhost='example.com'\nport=8001\n";

fn visit(router: &Router<'_>, path: &str) -> u16 {
    let request = Request::builder()
        .uri(path)
        .header("host", "example.com")
        .body(())
        .unwrap();
    status(router, "192.0.2.3", request, plain(&Challenges::default()))
}

fn check_public(file: &str, path: &str, other: &str, expected: u16, advice: &str) {
    let input = format!(
        "{DEFAULT_SITE}access.deny = ['192.0.2.3']\n\
         [[sites.paths]]\nexact = '{path}'\npublic = true\n{other}"
    );
    let router = Router::owned(Config::parse(&input).unwrap()).unwrap();
    let status = visit(&router, path);
    assert_eq!(status, expected, "{input}");
    check_advice(file, &input, status, advice);
}

fn check_advice(file: &str, input: &str, status: u16, advice: &str) {
    let folder = env!("CARGO_TARGET_TMPDIR");
    let file = format!("{folder}/{file}.toml");
    std::fs::write(&file, input).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pitu"))
        .args(["--check", &file, "--certificates", folder])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    let lines: Vec<_> = said
        .lines()
        .filter(|line| line.contains(": advice:"))
        .collect();
    // On this site the denied visitor reaches the application exactly when the exception works.
    if status == 200 {
        assert!(lines.is_empty(), "{input}\n{said}");
    } else {
        assert_eq!(lines, [format!("{file}:7:10: advice: {advice}")], "{input}");
    }
}

#[test]
fn public_advice_follows_the_spelling_a_client_can_send() {
    // Normal form already excludes NUL, %, ?, # and backslash.
    // Exact path in TOML, request target, result for a denied visitor.
    for (exact, target, expected) in [
        // Browsers and curl can send these unchanged. Pitu accepts them.
        ("/a-b", "/a-b", 200),
        ("/cafe/A0._~", "/cafe/A0._~", 200),
        ("/!$&'()*+,;=:@[]", "/!$&'()*+,;=:@[]", 200),
        ("/a|b", "/a|b", 200),
        // Browsers escape these, but curl with globbing off sends them as they are.
        ("/a^b", "/a^b", 200),
        (r#"/a\"b"#, r#"/a"b"#, 200),
        ("/a{b}", "/a{b}", 200),
        // Neither curl nor Pitu accepts raw spaces, ASCII controls or DEL.
        // Browsers drop tabs and line breaks and escape the others.
        ("/a b", "/a%20b", 403),
        (r"/a\t\r\nb", "/ab", 403),
        (r"/a\u0001b", "/a%01b", 403),
        (r"/a\u007Fb", "/a%7Fb", 403),
        // Browsers escape these. Pitu rejects the raw spelling curl can send.
        ("/a<b", "/a%3Cb", 403),
        ("/a>b", "/a%3Eb", 403),
        ("/a`b", "/a%60b", 403),
        // Pitu can read raw UTF-8, but ordinary browser and curl URLs use escapes.
        ("/café", "/caf%C3%A9", 403),
        ("/茶", "/%E8%8C%B6", 403),
    ] {
        let input = format!(
            "{DEFAULT_SITE}access.deny = ['192.0.2.3']\n\
             [[sites.paths]]\nexact = \"{exact}\"\npublic = true"
        );
        let router = Router::owned(Config::parse(&input).unwrap()).unwrap();
        let status = visit(&router, target);
        assert_eq!(status, expected, "{input}");
        if !exact.is_ascii() {
            assert_eq!(visit(&router, exact), 200);
        }
        check_advice(
            "public-spelling",
            &input,
            status,
            "A browser sends this path with percent signs, as in %20 for a space, so public = true has no effect. \
             Use a short path such as /up.",
        );
    }
}

#[test]
fn public_advice_for_a_block_follows_the_whole_path() {
    for (selector, status) in [
        ("prefix = '/other'", 200),
        ("prefix = '/priv'", 200),
        ("exact = '/private'", 200),
        ("prefix = '/private'", 404),
        ("prefix = '/'", 404),
    ] {
        let block = format!("[[sites.paths]]\n{selector}\nblock = true");
        check_public(
            "public-block",
            "/private/up",
            &block,
            status,
            "A block covers this path or another reading of it, so Pitu answers 404 even with public = true. \
             Choose a path outside the block.",
        );
    }
}

#[test]
fn public_advice_for_a_sensitive_path_follows_the_request() {
    for (path, other, status) in [
        ("/health.php", "", 404),
        ("/index.php", "", 404),
        (
            "/health.php",
            "[[sites]]\nhost = 'other.example.com'\nport = 8002\nsensitive_paths = false",
            404,
        ),
        ("/health.phps", "", 200),
    ] {
        check_public(
            "public-sensitive",
            path,
            other,
            status,
            "This path or another reading of it is a sensitive path, so Pitu answers 404 even with public = true. \
             Choose another path.",
        );
    }
}

#[test]
fn public_advice_for_different_readings_follows_the_request() {
    for (path, status) in [
        ("/up", 200),
        ("/app/index.php/up", 200),
        ("/INDEX.PHP/up", 200),
        ("/index.php/up", 403),
        ("/index.phpup", 403),
    ] {
        check_public(
            "public-readings",
            path,
            "",
            status,
            "Pitu also reads this path as \"/up\", so the access rules still apply despite public = true. \
             Choose a path with only one reading.",
        );
    }
}

#[test]
fn sensitive_paths_apply_to_every_reading() {
    for extra in ["", "[[sites.paths]]\nexact='/elsewhere'\nblock=true"] {
        let router =
            Router::owned(Config::parse(&format!("{DEFAULT_SITE}{extra}")).unwrap()).unwrap();
        for path in [
            "/.env",
            "/a/.Env.",
            "/one/.ENV.local/two",
            "/.git/config",
            "/a/.sVn",
            "/.hg",
            "/a/.DS_Store/file",
            "/storage/logs",
            "/Storage/Logs/file.txt",
            "/composer.json",
            "/COMPOSER.LOCK/",
            "/vendor/foo.PhP",
            "/index.php",
            "/index.php/.env",
            "//host/.env",
            "/%2eenv",
            "/%2egit%5cHEAD",
            "//host/index%2ephp/composer.lock",
            "//host%2fcomposer.lock",
            "/%5Chost/%69ndex.php/COMPOSER.json",
            "/INDEX.PHPstorage%2flogs",
            "/index.php.env",
            r"//x\y/composer.json",
            r"/\x\storage/logs",
            "/foo%2EPHp//?q=1",
            "/sTorAge%5c//lOgs%2Fa",
            "/%ff/.hg",
            "/a/.env?x",
            // A Git host can have these. Its site needs the switch.
            "/user/shop/src/main/.env.example",
            "/user/shop/src/main/index.php",
        ] {
            assert_eq!(visit(&router, path), 404, "{path} {extra}");
        }
        for path in [
            "/environment",
            "/.environment",
            "/git",
            "/composer.json.txt",
            "/storage/logs-old",
            "/vendor",
            "/vendor/package/app.js",
            "/.well-known/",
            "/.well-known/acme-challenge/other",
            "/.env-old",
            "/.github",
            "/.svn2",
            "/.hgtags",
            "/.DS_Store2",
            "/x/storage/logs",
            "/composer.json/a",
            "/x/composer.lock",
            "/file.php.txt",
            "/file.php/more",
            "/index.php/health",
            "/%252eenv",
            "/?next=/.env",
            "/user/shop.git/info/refs",
            "/api/files/composer.json",
            "/storage/photos/logs",
        ] {
            assert_eq!(visit(&router, path), 200, "{path} {extra}");
        }
    }
}

#[test]
fn sensitive_paths_on_a_site_without_strict_path_checks() {
    let router = Router::owned(Config::parse(DEFAULT_SITE).unwrap()).unwrap();
    let strict = Router::owned(Config::parse(SITE).unwrap()).unwrap();
    let deep = "/x/..".repeat(12_000);
    assert_eq!(visit(&router, &format!("{deep}/composer.lock")), 404);
    assert_eq!(visit(&router, &format!("{deep}/composer.lock.txt")), 200);
    for (path, code) in [
        ("/a/../b", 200),
        ("/%zz", 200),
        ("/%00", 200),
        ("/./vendor", 200),
        ("/%2e%2e/x", 200),
        ("/a/../composer.json", 404),
        ("/./storage/logs/log", 404),
        ("/.env/../a", 404),
        ("/a/%2e%2E%5cSTORAGE/foo/../logs", 404),
        ("/%zz/%2eenv", 404),
        ("/%00/.gIt", 404),
        ("/.env%00.txt", 404),
        ("/f.php%00x", 404),
        ("/%ff%/a%5c.hg", 404),
        ("/%zz/file.php", 404),
        ("//host/../composer.lock", 404),
        ("//host/index.php/./composer.lock", 404),
        ("/storage/logs/%", 404),
        ("/%2fhost/./composer.json", 404),
        ("/a/%zz/../../storage/logs", 404),
        ("/%zz%2f.env", 404),
        ("/.e%00nv", 404),
        // Applications resolve these in different orders.
        ("/a%5Cb/../composer.json", 404),
        ("/a%2Fb/../composer.json", 404),
        ("/storage//../logs/laravel.log", 404),
        ("/storage/%5C/../logs/laravel.log", 404),
        ("/a%2Fb/../index.phpcomposer.lock", 404),
        ("/x.php/a/%2e%2e", 404),
        ("/logs/../storage", 200),
        ("/storage/../logs-old", 200),
        ("/composer/../json", 200),
    ] {
        assert_eq!(visit(&router, path), code, "{path}");
        assert_eq!(visit(&strict, path), 400, "{path}");
    }
}

#[test]
fn sensitive_paths_precede_access_and_public_but_follow_redirects() {
    let config = format!("{SITE}[[sites.paths]]\nexact='/.env'\npublic=true\nport=8002");
    let router = Router::owned(Config::parse(&config).unwrap()).unwrap();
    let challenges = Challenges::default();
    for (host, port, path, expected) in [
        ("example.com", None, "/.env", 404),
        ("example.com", None, "/composer.json", 404),
        ("example.com", Some(443), "/.git", 308),
        ("www.example.com", None, "/.env", 308),
        ("example.com", None, "/other", 403),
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
fn sensitive_paths_distinguish_php_sites_and_respect_the_site_switch() {
    let php = DEFAULT_SITE.replace(
        "port=8001",
        "public='/srv/public'\nphp.socket='/run/example.sock'",
    );
    let router = Router::owned(
        Config::parse(&format!("{php}[[sites.paths]]\nprefix='/app'\nport=8002")).unwrap(),
    )
    .unwrap();
    for path in ["/index.php", "/app/file.PHP", "/vendor/a%2ephp"] {
        assert_eq!(visit(&router, path), 200, "{path}");
    }
    assert_eq!(visit(&router, "/index.php/composer.lock"), 404);
    for site in [DEFAULT_SITE, &php] {
        let router = Router::owned(
            Config::parse(&format!(
                "{site}sensitive_paths=false\n[[sites.paths]]\nexact='/.hg'\nblock=true"
            ))
            .unwrap(),
        )
        .unwrap();
        for path in ["/.env", "/storage/logs", "/composer.lock", "/a.php"] {
            assert_eq!(visit(&router, path), 200, "{path}");
        }
        assert_eq!(visit(&router, "/.hg"), 404);
    }
}

#[test]
fn maintenance_follows_checks_and_protection_but_precedes_body_size() {
    let config = format!(
        "{SITE}
        [sites.maintenance]
        [[sites.paths]]
        prefix='/private'
        block=true
        [[sites.paths]]
        exact='/up'
        public=true
        [[sites]]
        host='other.example.com'
        port=8002"
    );
    let router = Router::owned(Config::parse(&config).unwrap()).unwrap();
    let challenges = Challenges::default();
    let _waiting = challenges.wait("example.com", "token", "proof").unwrap();
    let host = "example.com";
    let allowed = "192.0.2.1";
    let denied = "192.0.2.3";
    for (peer, name, path, port, length, expected) in [
        (allowed, host, "/", None, "999999999", 503),
        (allowed, host, "/", None, "bad", 400),
        (allowed, host, "/%00", Some(443), "0", 400),
        (
            denied,
            host,
            "/.well-known/acme-challenge/token",
            Some(443),
            "0",
            200,
        ),
        (
            allowed,
            host,
            "/.well-known/acme-challenge/other",
            None,
            "0",
            503,
        ),
        (denied, "www.example.com", "/private", None, "0", 308),
        (denied, host, "/private", Some(443), "0", 308),
        (denied, host, "/private/item", None, "0", 404),
        (denied, host, "/.env", None, "0", 404),
        (denied, host, "/", None, "0", 403),
        ("198.51.100.1", host, "/", None, "0", 403),
        (denied, host, "/up?probe", None, "0", 200),
        (allowed, host, "/up", None, "999999999", 413),
        (allowed, host, "/%75p", None, "0", 503),
        (allowed, host, "/up/", None, "0", 503),
        (allowed, host, "//host/up", None, "0", 503),
        (allowed, host, "/index.php/up", None, "0", 503),
        (allowed, "other.example.com", "/", None, "0", 200),
    ] {
        for version in [Version::HTTP_11, Version::HTTP_2] {
            let request = Request::builder()
                .version(version)
                .uri(path)
                .header("host", name)
                .header("content-length", length)
                .body(())
                .unwrap();
            assert_eq!(
                status(
                    &router,
                    peer,
                    request,
                    Https {
                        port,
                        ..plain(&challenges)
                    }
                ),
                expected,
                "{peer} {name} {path}"
            );
        }
    }
}

#[test]
fn maintenance_reloads_leave_existing_revisions_and_other_sites_alone() {
    use pitu::live::Live;
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("maintenance-reload.toml");
    let open = format!("{SITE}\n[[sites]]\nhost='other.example.com'\nport=8002\n");
    let closed = open.replace("port=8002", "port=8002\n[sites.maintenance]");
    let live = Live::new(Config::parse(&open).unwrap()).unwrap();
    let old = live.current();
    let ask = |router: &Router<'_>, host: &str| {
        let request = Request::builder()
            .uri("/")
            .header("host", host)
            .body(())
            .unwrap();
        status(router, "192.0.2.1", request, plain(&Challenges::default()))
    };
    let host = "other.example.com";
    std::fs::write(&file, closed).unwrap();
    live.reload(&file).unwrap();
    let during = live.current();
    assert_eq!(ask(&old, host), 200);
    assert_eq!(ask(&during, host), 503);
    assert_eq!(ask(&during, "example.com"), 200);
    let restarted = Live::new(Config::load(&file).unwrap()).unwrap();
    assert_eq!(ask(&restarted.current(), host), 503);
    std::fs::write(&file, open).unwrap();
    live.reload(&file).unwrap();
    assert_eq!(ask(&during, host), 503);
    assert_eq!(ask(&live.current(), host), 200);
}
