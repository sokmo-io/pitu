//! The address parameters as they reach PHP, including the FastCGI lengths.

use super::*;
use crate::authority::Authority;
use crate::config::Config;
use crate::forwarding::Peer;

fn request(server: &str, client: Client) -> Asking {
    let ends = Ends {
        server: server.parse().unwrap(),
        client: 12345,
    };
    Asking {
        parts: Request::new(()).into_parts().0,
        caller: Box::new(Caller {
            version: Version::HTTP_11,
            client,
            ends,
            program: None,
        }),
        length: 0,
        settings: Settings::default(),
    }
}

async fn check(asking: &Asking, server: &str, visitor: &str, direct: bool) {
    let mut bytes = Vec::new();
    let mut exchange = pitu_http::fastcgi::Exchange::new(
        io::Cursor::new(&mut bytes),
        params(asking, Path::new("/public")).unwrap(),
        false,
        Bytes::new(),
        None::<Full<Bytes>>,
        0,
        asking.settings,
    )
    .unwrap();
    poll_fn(|cx| exchange.poll_upload(cx)).await.unwrap();
    drop(exchange);

    let mut expected = Vec::new();
    let mut add = |name: &str, value: &str| {
        expected.push(u8::try_from(name.len()).unwrap());
        expected.push(u8::try_from(value.len()).unwrap());
        expected.extend_from_slice(name.as_bytes());
        expected.extend_from_slice(value.as_bytes());
    };
    add("SERVER_ADDR", server);
    add("SERVER_PORT", "80");
    add("REMOTE_ADDR", visitor);
    if direct {
        add("REMOTE_PORT", "12345");
    }
    add("GATEWAY_INTERFACE", "CGI/1.1");
    assert!(bytes.windows(expected.len()).any(|part| part == expected));
}

#[tokio::test]
async fn php_gets_canonical_addresses() {
    let full = "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";
    for (server, visitor, local, remote) in [
        ("192.0.2.1", "198.51.100.2", "192.0.2.1", "198.51.100.2"),
        (full, "2001:0db8:0:0::2", full, "2001:db8::2"),
        (
            "::ffff:192.0.2.1",
            "::ffff:198.51.100.2",
            "192.0.2.1",
            "198.51.100.2",
        ),
    ] {
        let client = Client::direct(&Peer {
            address: visitor.parse().unwrap(),
            port: 80,
            names: None,
        });
        check(&request(server, client), local, remote, true).await;
    }
}

#[tokio::test]
async fn one_proxy_can_name_two_visitors() {
    let config = Config::parse(
        "[networks]\nfront = ['192.0.2.1']\n[[sites]]\nhost = 'example.com'\nport = 1\n\
         trusted_proxies = { from = ['front'], header = 'x-forwarded-for' }",
    )
    .unwrap();
    let host = Authority::parse("example.com").unwrap();
    let peer = Peer {
        address: "192.0.2.1".parse().unwrap(),
        port: 80,
        names: None,
    };
    for visitor in ["2001:db8::1", "198.51.100.2"] {
        let mut headers = http::HeaderMap::new();
        headers.insert("x-forwarded-for", visitor.parse().unwrap());
        let client = Client::of(&config, &config.sites[0], &host, &headers, &peer);
        check(&request("192.0.2.3", client), "192.0.2.3", visitor, false).await;
    }
}
