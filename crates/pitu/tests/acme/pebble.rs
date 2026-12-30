//! Pebble, the test server of Let's Encrypt. `pebble.sh` builds it and runs
//! this test.

use std::env;
use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde_json::{Value, json};

use crate::issue::{KINDS, issue};
use crate::secure::{Client, connect};
use crate::site::{SHOP, Setup, WWW};
use crate::support::{eventually, free_port};
use crate::{HOUR, LIFETIME};

/// Stops the process when the test ends.
struct Process(Child);

impl Process {
    fn start(name: &str, arguments: &[&str], log: &Path) -> Self {
        let folder = env::var_os("PEBBLE").expect("PEBBLE names the folder with its programs");
        let log = fs::File::create(log).unwrap();
        let child = Command::new(PathBuf::from(folder).join(name))
            .args(arguments)
            .env("PEBBLE_VA_NOSLEEP", "1")
            // Refuse every fifth good nonce.
            .env("PEBBLE_WFE_NONCEREJECT", "20")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn();
        Self(child.unwrap())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Pebble, a server for names that all lead to this machine, and a visitor who
/// trusts the certificates.
struct Pebble {
    _processes: [Process; 2],
    url: String,
    /// Signs the certificate of Pebble itself.
    file: PathBuf,
    visitor: Client,
}

fn trust(certificate: CertificateDer<'static>) -> Client {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    Client {
        roots: Arc::new(roots),
        ..Client::default()
    }
}

impl Pebble {
    /// Check names on this port for plain HTTP.
    fn start(http: u16) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let (der, certificate, key) = issue(&KINDS[0], &["localhost"]);
        let [certificate_file, key_file, config] =
            ["pebble.crt", "pebble.key", "pebble.json"].map(|name| folder.join(name));
        fs::write(&certificate_file, certificate).unwrap();
        fs::write(&key_file, key).unwrap();
        let [port, management, dns, dns_management, unused] = [(); 5].map(|()| free_port());
        let settings = json!({ "pebble": {
            "listenAddress": format!("127.0.0.1:{port}"),
            "managementListenAddress": format!("127.0.0.1:{management}"),
            "certificate": certificate_file,
            "privateKey": key_file,
            "httpPort": http,
            "tlsPort": unused,
            "ocspResponderURL": "",
            "externalAccountBindingRequired": false,
            "domainBlocklist": [],
            "retryAfter": { "authz": 1, "order": 1 },
            "keyAlgorithm": "ecdsa",
            "profiles": {
                "shortlived": { "description": "Six days", "validityPeriod": LIFETIME },
            },
        }});
        fs::write(&config, settings.to_string()).unwrap();
        let dns_address = format!("127.0.0.1:{dns}");
        let names = Process::start(
            "pebble-challtestsrv",
            &[
                "-dnsserver",
                &dns_address,
                "-management",
                &format!("127.0.0.1:{dns_management}"),
                "-defaultIPv4",
                "127.0.0.1",
                "-defaultIPv6",
                "",
                "-http01",
                "",
                "-https01",
                "",
                "-tlsalpn01",
                "",
                "-doh",
                "",
            ],
            &folder.join("pebble-names.log"),
        );
        let arguments = [
            "-strict",
            "-config",
            config.to_str().unwrap(),
            "-dnsserver",
            &dns_address,
        ];
        let server = Process::start("pebble", &arguments, &folder.join("pebble.log"));
        let management = ([127, 0, 0, 1], management).into();
        eventually("Pebble listens", || TcpStream::connect(management).is_ok());
        let mut wire = connect(&trust(der.into()).config(), management, "localhost").unwrap();
        let (code, root) = wire.ask("GET /roots/0 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(code, 200);
        Self {
            _processes: [names, server],
            url: format!("https://localhost:{port}/dir"),
            file: certificate_file,
            visitor: trust(CertificateDer::from_pem_slice(root.as_bytes()).unwrap()),
        }
    }
}

#[test]
#[ignore = "needs Pebble, see pebble.sh"]
fn pebble_issues_and_renews_six_day_certificates() {
    let setup = Setup::new("pebble");
    let pebble = Pebble::start(setup.proxy.address.port());
    let client = pebble.visitor.clone();

    // The visitor checks the whole chain, the name and the dates.
    setup.set_issuer(&pebble.url, &pebble.file);
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let (first, body) = setup.secured_by(&client, SHOP).unwrap();
    assert_eq!(body, "hello");
    assert_eq!(setup.secured_by(&client, WWW).unwrap().0, first);
    let now = setup.clock.now();
    let expires = setup.status_of("shop")["expires_at"].as_u64().unwrap();
    assert!(expires.abs_diff(now + LIFETIME) < 2 * HOUR, "{expires}");

    // Pebble suggests two thirds of the lifetime, with a day on both sides.
    let renewal = || {
        let state = fs::read(setup.storage.join("sites/shop.json")).unwrap();
        let state: Value = serde_json::from_slice(&state).unwrap();
        state["renewal"].clone()
    };
    eventually("the window is known", || renewal()["window"].is_array());
    let renew = renewal()["at"].as_u64().unwrap();
    assert!(
        (now + 71 * HOUR..now + 121 * HOUR).contains(&renew),
        "{renew}"
    );
    eventually("the agent knows it", || {
        setup.status_of("shop")["renew_at"] == renew
    });
    setup.forward(renew - setup.clock.now() - HOUR);
    setup.pause();
    assert!(setup.secured_by(&client, SHOP).unwrap().0 == first);
    setup.forward(HOUR + 60);
    eventually("the certificate is renewed", || {
        setup.secured_by(&client, SHOP).unwrap().0 != first
    });

    let second = setup.secured_by(&client, SHOP).unwrap().0;
    eventually("the next window is known", || {
        // Read once: the old window and the empty time of the new certificate are no answer.
        let renewal = renewal();
        renewal["window"].is_array() && renewal["at"] != renew
    });
    drop(pebble);
    // Pebble uses the real date, so the next renewal is close.
    let now = setup.clock.now();
    let next = renewal()["at"].as_u64().unwrap().max(now + 6 * HOUR);
    setup.forward(next + 60 - now);
    // How many failures it takes depends on how much time is left.
    for failures in 1..=3 {
        eventually("another failure", || {
            setup.status_of("shop")["failures"] == failures
        });
        let shop = setup.status_of("shop");
        if shop["state"] == "failing" {
            break;
        }
        assert!(failures < 3 && shop["state"] == "retrying", "{shop}");
        let next = shop["next_attempt_at"].as_u64().unwrap();
        setup.forward(next + 1 - setup.clock.now());
    }
    setup.wait_for_line("the certificate was not renewed");
    setup.wait_for_line("Please check this site.");
    let expires = setup.status_of("shop")["expires_at"].as_u64().unwrap();
    assert!(expires > setup.clock.now() + 12 * HOUR);
    assert!(setup.secured_by(&client, SHOP).unwrap().0 == second);
    for line in setup.lines() {
        println!("{line}");
    }
}
