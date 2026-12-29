//! One Pitu, its application and its issuer.

mod reload;

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pitu::acme::{Clock, Manager};
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;
use serde_json::Value;

use crate::authority::Authority;
use crate::secure::{Certificates, Client, connect};
use crate::support::{App, PATIENCE, Proxy, eventually, header, status};

pub const SHOP: &str = "shop.example.com";
pub const WWW: &str = "www.shop.example.com";

pub struct Setup {
    pub authority: Authority,
    pub clock: Arc<Clock>,
    pub proxy: Proxy,
    pub app: App,
    /// The folder of the operator.
    pub certificates: Certificates,
    pub storage: PathBuf,
    config: PathBuf,
    text: RefCell<String>,
    lines: Arc<Mutex<Vec<String>>>,
}

/// The visitors live in the same time as Pitu.
#[derive(Debug)]
struct Time(Arc<Clock>);

impl TimeProvider for Time {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::from_secs(
            self.0.now(),
        )))
    }
}

fn table(url: &str, file: &Path, storage: &Path) -> String {
    format!(
        "[acme]\nemail = 'admin@example.com'\nprofile = 'shortlived'\ndirectory = '{}'\n\
         directory_ca = '{}'\nstorage = '{}'\n",
        url,
        file.display(),
        storage.display()
    )
}

/// The shop with two names, and more shops with one.
fn sites(count: usize, port: u16) -> String {
    let shop = format!(
        "[[sites]]\nid = 'shop'\nhost = '{SHOP}'\nredirect_from = ['{WWW}']\nport = {port}\n"
    );
    let others = (1..count)
        .map(|site| format!("[[sites]]\nhost = 'shop{site}.example.com'\nport = {port}\n"));
    std::iter::once(shop).chain(others).collect()
}

impl Setup {
    pub fn new(test: &str) -> Self {
        Self::with_sites(test, 1)
    }

    pub fn with_sites(name: &str, count: usize) -> Self {
        let clock = Arc::new(Clock::default());
        let authority = Authority::start(name, &clock);
        let app = App::echo("hello");
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let storage = folder.join(format!("{name}-storage"));
        // Left over from an earlier run of the same test.
        let _ = fs::remove_dir_all(&storage);
        let certificates = Certificates::new(&format!("acme-{name}"));
        let text = table(&authority.url, &authority.file, &storage) + &sites(count, app.port);
        let proxy = Proxy::secured(&text, certificates.path(), PATIENCE);
        authority.check_at(proxy.address);
        Self {
            authority,
            clock,
            proxy,
            app,
            certificates,
            storage,
            config: folder.join(format!("{name}-acme.toml")),
            text: RefCell::new(text),
            lines: Arc::default(),
        }
    }

    pub fn start(&self) -> Manager {
        let lines = Arc::clone(&self.lines);
        let report = move |line: &str| lines.lock().unwrap().push(line.to_owned());
        let live = Arc::clone(&self.proxy.live);
        Manager::start(live, Arc::clone(&self.clock), report).unwrap()
    }

    /// Stop, and wait until the issuer has done what Pitu had asked for by then.
    pub fn stop(&self, manager: Manager) {
        drop(manager);
        eventually("nothing is on its way to the issuer", || {
            self.authority.state.lock().unwrap().open == 0
        });
    }

    /// Start again, and wait until Pitu has looked at all sites.
    pub fn restart(&self, manager: Manager) -> Manager {
        self.stop(manager);
        let status = self.storage.join("status.json");
        fs::remove_file(&status).unwrap();
        let manager = self.start();
        eventually("a new status", || status.exists());
        manager
    }

    /// Start the whole server again. It knows only what is in its files.
    pub fn restart_server(&mut self) {
        let text = self.text.borrow().clone();
        self.proxy = Proxy::secured(&text, self.certificates.path(), PATIENCE);
        self.authority.check_at(self.proxy.address);
    }

    pub fn sites(&self, count: usize) -> String {
        sites(count, self.app.port)
    }

    /// Change the configuration for the next reload.
    pub fn set_config(&self, text: &str) {
        text.clone_into(&mut self.text.borrow_mut());
    }

    /// Remove a line of the first table, or put another one in its place, for the next reload.
    pub fn set_line(&self, name: &str, line: &str) {
        let text = self.text.borrow().clone();
        let old = text.lines().find(|line| line.starts_with(name)).unwrap();
        self.set_config(&text.replacen(old, line, 1));
    }

    /// Add a name to the first site, for the next reload.
    pub fn add_name(&self, name: &str) {
        let text = self.text.borrow().clone();
        self.set_config(&text.replace(&format!("'{WWW}'"), &format!("'{WWW}', '{name}'")));
    }

    /// Take the second name away from the first site, for the next reload.
    pub fn remove_www(&self) {
        let text = self.text.borrow().replace(&format!("'{WWW}'"), "");
        self.set_config(&text);
    }

    pub fn set_sites(&self, count: usize) {
        let Authority { url, file, .. } = &self.authority;
        self.set_config(&(table(url, file, &self.storage) + &self.sites(count)));
    }

    /// Use another folder from now on.
    pub fn set_storage(&self, storage: &Path) {
        let Authority { url, file, .. } = &self.authority;
        self.set_config(&(table(url, file, storage) + &self.sites(1)));
    }

    /// Use another issuer from now on.
    pub fn set_issuer(&self, url: &str, file: &Path) {
        self.prepare_issuer(url, file);
        self.reload();
    }

    /// Use another issuer from the next reload on.
    pub fn prepare_issuer(&self, url: &str, file: &Path) {
        self.set_config(&(table(url, file, &self.storage) + &self.sites(1)));
    }

    pub fn reload(&self) {
        fs::write(&self.config, &*self.text.borrow()).unwrap();
        self.proxy.live.reload(&self.config).unwrap();
    }

    /// Forget everything that Pitu knows about the issuer.
    pub fn fresh_storage(&self) -> &Path {
        let _ = fs::remove_dir_all(&self.storage);
        &self.storage
    }

    pub fn forward(&self, seconds: u64) {
        self.clock.forward(Duration::from_secs(seconds));
    }

    /// Long enough for something that must not happen.
    #[allow(clippy::unused_self, reason = "it reads like the others")]
    pub fn pause(&self) {
        thread::sleep(Duration::from_millis(700));
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    pub fn wait_for_line(&self, part: &str) {
        let found = || self.lines().iter().any(|line| line.contains(part));
        eventually(&format!("{part} in {:?}", self.lines()), found);
    }

    /// Wait until this many certificates were issued in total.
    pub fn wait_until_issued(&self, count: usize) {
        let issued = |line: &&String| line.contains(": certificate for ");
        eventually(&format!("{count} certificates"), || {
            self.lines().iter().filter(issued).count() >= count
        });
        assert_eq!(self.lines().iter().filter(issued).count(), count);
    }

    /// Wait until this many certificates were issued in total, and none is due.
    pub fn wait_for_certificates(&self, count: usize) {
        self.wait_until_issued(count);
        eventually("the status is up to date", || {
            let status = self.status();
            let sites = status["sites"].as_array().unwrap();
            sites.iter().all(|site| {
                site["failures"] == 0 && site["renew_at"].as_u64() > Some(self.clock.now())
            })
        });
    }

    pub fn status(&self) -> Value {
        let text = fs::read(self.storage.join("status.json")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Value::Null)
    }

    pub fn status_of(&self, id: &str) -> Value {
        let status = self.status();
        let mut sites = status["sites"].as_array().into_iter().flatten();
        sites
            .find(|site| site["id"] == id)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Go through three failures in a row, and check what the agent sees.
    pub fn fail_until_reported(&self) {
        for failures in 1..=3 {
            eventually("another failure", || {
                self.status_of("shop")["failures"] == failures
            });
            let shop = self.status_of("shop");
            let expected = ["retrying", "failing"][usize::from(failures == 3)];
            assert_eq!(shop["state"], expected);
            assert!(shop["error"].as_str().unwrap().starts_with("localhost: "));
            if failures < 3 {
                let next = shop["next_attempt_at"].as_u64().unwrap();
                self.forward(next - self.clock.now() + 1);
            }
        }
    }

    /// The status and the location of an answer over plain HTTP.
    pub fn plain(&self, path: &str) -> (u16, Option<String>) {
        self.plain_of(SHOP, path)
    }

    pub fn plain_of(&self, host: &str, path: &str) -> (u16, Option<String>) {
        let mut wire = self.proxy.connect();
        wire.send(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        let head = wire.head().unwrap();
        (status(&head), header(&head, "location").map(str::to_owned))
    }

    /// The certificate and the body of an answer over HTTPS, as seen by a
    /// client that checks both.
    pub fn secured(&self, host: &str) -> Result<(Vec<u8>, String), String> {
        self.secured_by(&self.authority.client, host)
    }

    pub fn secured_by(&self, client: &Client, host: &str) -> Result<(Vec<u8>, String), String> {
        let mut config = Arc::unwrap_or_clone(client.config());
        config.time_provider = Arc::new(Time(Arc::clone(&self.clock)));
        let address = self.proxy.https.unwrap();
        let mut wire = connect(&Arc::new(config), address, host)?;
        let certificate = wire.session().peer_certificates().unwrap()[0].to_vec();
        let (_, body) = wire.ask(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        Ok((certificate, body))
    }
}

#[test]
fn certs_reports_a_refusal_while_the_server_runs_without_asking_the_issuer() {
    use std::process::Command;

    use crate::authority::Faults;

    let setup = Setup::new("certs-running");
    fs::write(&setup.config, &*setup.text.borrow()).unwrap();
    setup.authority.faults(Faults {
        names: [WWW.to_owned()].into(),
        ..Faults::default()
    });
    let _manager = setup.start();
    setup.wait_for_certificates(1);
    let now = setup.clock.now();
    eventually("Pitu has read the renewal answer", || {
        crate::history(&setup.storage)["renewal"]["check_at"].as_u64() > Some(now)
    });
    let orders = setup.authority.count("/order");
    let directories = setup.authority.count("/dir");
    let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .arg("certs")
        .arg(&setup.config)
        .arg("--certificates")
        .arg(setup.certificates.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let table = String::from_utf8(output.stdout).unwrap();
    assert!(table.contains("retrying"), "{table}");
    assert!(
        table.contains(&format!("{WWW}: Nobody?answers.")),
        "{table}"
    );
    assert!(!table.contains("admin@example.com"));
    assert_eq!(setup.authority.count("/dir"), directories);
    assert_eq!(setup.authority.count("/order"), orders);
}
