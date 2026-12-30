//! A spelling cannot escape a block, an address rule or a stricter limit.

use std::sync::LazyLock;

use pitu::config::{Config, paths::normal, paths::readings};

static RULES: LazyLock<Config> = LazyLock::new(|| {
    Config::parse(
        "
        [[sites]]
        host = 'example.com'
        port = 8001
        paths = [{prefix = '/a', block = true}]
        [[sites]]
        host = 'exact.example.com'
        port = 8001
        paths = [{exact = '/a', block = true}]
        [[sites]]
        host = 'routes.example.com'
        port = 8001
        maintenance = {}
        [[sites.paths]]
        exact = '/a/b'
        limits.body_mib = 4
        [[sites.paths]]
        prefix = '/a'
        rate = {requests=10, per_seconds=60, burst=5}
        access.deny = ['192.0.2.1']
        port = 8002
        limits.body_mib = 2
        [[sites.paths]]
        prefix = '/'
        limits.connect_seconds = 1
        [[sites.paths]]
        exact = '/a/up'
        public = true
    ",
    )
    .unwrap()
});

// The only way to reach the application on this site is the exact health check.
fn check_maintenance(input: &[u8]) {
    use pitu::acme::Challenges;
    use pitu::forwarding::Peer;
    use pitu::proxy::{Action, Https, decide};
    use pitu::routing::Router;

    static ROUTER: LazyLock<Router<'static>> = LazyLock::new(|| Router::new(&RULES).unwrap());
    let Ok(request) = http::Request::get(input)
        .header("host", "routes.example.com")
        .body(())
    else {
        return;
    };
    let mut parts = request.into_parts().0;
    if parts.uri.authority().is_some() {
        return;
    }
    let peer = Peer {
        address: [192, 0, 2, 1].into(),
        port: 80,
        names: None,
    };
    let https = Https {
        port: None,
        covers: &|_| false,
        challenges: &Challenges::default(),
    };
    let public = parts.uri.path() == "/a/up";
    let result = decide(&ROUTER, https, &mut parts, &peer).1;
    assert_eq!(matches!(result, Ok(Action::Proxy(_))), public);
}

pub fn check_path(input: &[u8]) {
    check_maintenance(input);
    let all = readings(input);
    assert_eq!(all.as_ref().map(|all| &all[0]), normal(input).as_ref());
    if let Some(readings) = &all {
        let site = &RULES.sites[2];
        assert_eq!(site.is_public_path(input, readings), input == b"/a/up");
        let protected = readings
            .iter()
            .any(|path| path.as_ref() == b"/a" || path.starts_with(b"/a/"));
        assert_eq!(
            site.permits(&RULES, [192, 0, 2, 1].into(), input, readings),
            !protected || input == b"/a/up"
        );
        let rates = site
            .paths
            .iter()
            .filter(|rule| rule.rate().is_some() && rule.matches_any(readings));
        assert_eq!(rates.count(), usize::from(protected));
        let (port, limits) = site.settings_for_readings(readings).unwrap();
        let resolved: Vec<_> = readings.iter().map(|path| site.settings(path)).collect();
        assert_eq!(port, resolved[0].0);
        for (key, value, _) in limits.numbers() {
            let lowest = resolved
                .iter()
                .flat_map(|(_, limits)| limits.numbers())
                .filter_map(|(name, number, _)| (name == key).then_some(number))
                .min();
            assert_eq!(Some(value), lowest);
        }
    }
    for path in all.iter().flatten() {
        assert!(path.starts_with(b"/") && path.len() <= input.len());
        assert!(!path.contains(&b'\\') && !path.windows(2).any(|pair| pair == b"//"));
    }
    if let Some(path) = normal(input) {
        assert!(path.len() <= input.len());
        assert!(path.starts_with(b"/"));
        assert!(!path.contains(&0) && !path.contains(&b'\\'));
        if path != &b"/"[..] {
            for part in path[1..].split(|&b| b == b'/') {
                assert!(!matches!(part, b"" | b"." | b".."));
            }
        }
        let prefix = &RULES.sites[0].paths[0];
        let exact = &RULES.sites[1].paths[0];
        assert_eq!(
            prefix.blocks(&path),
            path == &b"/a"[..] || path.starts_with(b"/a/")
        );
        assert_eq!(exact.blocks(&path), path == &b"/a"[..]);

        let (port, limits) = RULES.sites[2].settings(&path);
        let under_a = path[1..].split(|&byte| byte == b'/').next() == Some(&b"a"[..]);
        assert_eq!(port, Some(if under_a { 8002 } else { 8001 }));
        let body = if path == &b"/a/b"[..] {
            4
        } else if under_a {
            2
        } else {
            64
        };
        assert_eq!(limits.body_mib, body);
        assert_eq!(limits.connect_seconds, 1);
    }

    // Start with decoded bytes, including literal percent signs. Quoting them all
    // must give exactly the same names, or the same refusal for a forbidden name.
    let mut escaped = vec![b'/'];
    let hex = b"0123456789ABCDEF";
    for &byte in input {
        escaped.extend([
            b'%',
            hex[usize::from(byte >> 4)],
            hex[usize::from(byte & 15)],
        ]);
    }
    let parts = input
        .split(|b| matches!(b, b'/' | b'\\'))
        .filter(|part| !part.is_empty());
    let actual = normal(&escaped);
    if input.contains(&0) || parts.clone().any(|part| matches!(part, b"." | b"..")) {
        assert!(actual.is_none());
    } else {
        let path = actual.unwrap();
        assert!(path.starts_with(b"/"));
        assert!(
            path[1..]
                .split(|&b| b == b'/')
                .filter(|part| !part.is_empty())
                .eq(parts)
        );
    }
}
