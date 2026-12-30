//! What Pitu keeps between restarts.
//!
//! Every file belongs to Pitu's user only and is replaced in one step, so a
//! crash leaves the old file or the new one. No name of a file comes from the
//! issuer.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject;
use rustls::sign::CertifiedKey;
use serde::{Deserialize, Serialize};

use super::Failure;
use super::encoding::{base64url, new_key, pem};
use super::schedule::MINUTE;
use crate::certificates::{self, MOST_BYTES, MOST_EARLIER_BYTES};
use crate::config::{Acme, Site};

const ACCOUNTS: &str = "accounts";
const SITES: &str = "sites";
/// Earlier certificates. They have a folder of their own, because every name of a file in
/// the other one can be the id of a site.
const EARLIER: &str = "earlier";
/// The file for the Sokmo agent.
pub(super) const STATUS: &str = "status.json";
pub(super) const KEY: &str = "PRIVATE KEY";

/// The file with the key and the certificate of a site. They are in one file so
/// that they always belong together.
pub(crate) fn certificate(storage: &Path, id: &str) -> PathBuf {
    storage.join(SITES).join(format!("{id}.pem"))
}

/// The file with earlier certificates of a site and their keys, for names that the current
/// one lacks. Most sites have none.
pub(crate) fn earlier(storage: &Path, id: &str) -> PathBuf {
    storage.join(EARLIER).join(format!("{id}.pem"))
}

/// The folder of the `storage` setting.
#[derive(Debug, Clone)]
pub(super) struct Store(PathBuf);

/// An account with an issuer.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SavedAccount {
    pub directory: String,
    pub email: Option<String>,
    /// The issuer can still have another address, because the account was there before Pitu
    /// saved it.
    #[serde(default)]
    pub is_email_open: bool,
    /// PKCS #8 in PEM.
    key: String,
    /// Absent until the issuer confirmed the account.
    pub url: Option<String>,
}

impl SavedAccount {
    pub(super) fn key(&self) -> Result<Vec<u8>, Failure> {
        read_key(&self.key)
    }
}

/// What Pitu knows about one site.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct State {
    /// The names that Pitu wanted at the last attempt.
    pub wanted: Vec<String>,
    /// Names that the issuer refused, so the certificate is without them.
    pub refused: Vec<String>,
    /// The issuer of the certificate, and when Pitu got it.
    pub directory: Option<String>,
    pub issued_at: u64,
    pub renewal: Option<Renewal>,
    pub order: Option<Open>,
    /// What the issuer said during the attempt that this order belongs to.
    pub so_far: Option<Refused>,
    /// Failures in a row, and the reason for the last one.
    pub failures: u32,
    pub error: Option<String>,
    /// The end of the last attempt, or the time when the open order was saved.
    pub last_try: u64,
    /// The next attempt after a failure.
    pub next_try: u64,
    /// The issuer wants to be left alone until then.
    pub wait_until: u64,
    /// Only the copy in memory can still need saving.
    #[serde(skip)]
    pub retry_save_at: Option<u64>,
}

impl State {
    pub(super) fn save_due(&self, now: u64) -> bool {
        // A longer wait means the clock went back since the failed write.
        self.retry_save_at
            .is_some_and(|at| at <= now || at > now + MINUTE)
    }
}

/// Names that an issuer refused while the certificate for the others is not there yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Refused {
    pub directory: String,
    /// The kind of certificate, empty for the usual one. Each can have its own rules.
    pub profile: String,
    pub names: Vec<String>,
    /// One reason for each order that failed.
    pub why: Vec<String>,
}

/// When to renew one certificate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Renewal {
    /// The certificate that this is about.
    pub id: Option<String>,
    pub at: u64,
    pub window: Option<(u64, u64)>,
    /// When to ask the issuer again.
    pub check_at: u64,
}

/// An order that is not finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Open {
    pub url: String,
    pub directory: String,
    pub names: Vec<String>,
    /// The kind of certificate, empty for the usual one. Absent in a file from before Pitu
    /// saved it.
    #[serde(default)]
    profile: Option<String>,
    /// The key for the certificate, PKCS #8 in PEM.
    key: String,
}

impl Open {
    pub(super) fn new(url: String, acme: &Acme, names: Vec<String>, key: &[u8]) -> Self {
        Self {
            url,
            directory: acme.directory.clone(),
            names,
            profile: Some(acme.profile.clone().unwrap_or_default()),
            key: pem(KEY, key),
        }
    }

    /// Whether the certificate will have this profile, as far as anybody knows.
    pub(super) fn has_profile(&self, profile: Option<&str>) -> bool {
        let own = self.profile.as_deref();
        own.is_none_or(|own| own == profile.unwrap_or_default())
    }

    pub(super) fn key(&self) -> Result<Vec<u8>, Failure> {
        read_key(&self.key)
    }

    /// Whether a certificate has the key of this order.
    pub(super) fn is_for(&self, used: &CertifiedKey) -> bool {
        let key = self.key().ok();
        let pair = key
            .and_then(|key| EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &key).ok());
        // Its format begins with the kind of the key and ends with the key itself.
        pair.zip(used.key.public_key())
            .is_some_and(|(pair, public)| public.ends_with(pair.public_key().as_ref()))
    }
}

fn read_key(text: &str) -> Result<Vec<u8>, Failure> {
    PrivatePkcs8KeyDer::from_pem_slice(text.as_bytes())
        .map(|key| key.secret_pkcs8_der().to_vec())
        .map_err(|_| Failure::new("A saved key cannot be read"))
}

fn failed(path: &Path, error: &io::Error) -> Failure {
    Failure::new(format!("{}: {error}", path.display()))
}

/// Create a folder if it does not exist, and check who can write to it.
fn prepare(folder: &Path) -> Result<(), Failure> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(|error| failed(folder, &error))?;
    let metadata = fs::metadata(folder).map_err(|error| failed(folder, &error))?;
    // Whoever can write here can replace a key.
    if metadata.permissions().mode() & 0o022 != 0 {
        let why = "other users can write to this folder. Set the mode to 0700";
        return Err(Failure::new(format!("{}: {why}", folder.display())));
    }
    Ok(())
}

impl Store {
    /// Create the folders if they do not exist.
    pub(super) fn open(root: &Path) -> Result<Self, Failure> {
        for folder in [root, &root.join(ACCOUNTS), &root.join(SITES)] {
            prepare(folder)?;
        }
        Ok(Self(root.to_owned()))
    }

    /// Create the folder for earlier certificates. Nothing but saving those needs it.
    pub(super) fn prepare_earlier(&self) -> Result<(), Failure> {
        prepare(&self.0.join(EARLIER))
    }

    /// The name is a hash, because the address of a directory is no file name.
    fn account_file(&self, directory: &str) -> PathBuf {
        let hash = digest(&SHA256, directory.as_bytes());
        let name = base64url(hash.as_ref());
        self.0.join(ACCOUNTS).join(format!("{name}.json"))
    }

    /// The account for a directory. A new one is saved before anyone hears of
    /// it, so a crash cannot leave an account whose key is lost.
    pub(super) fn account(&self, directory: &str) -> Result<SavedAccount, Failure> {
        let path = self.account_file(directory);
        match fs::exists(&path) {
            Ok(false) => {
                let key = new_key().map_err(|_| Failure::new("A key could not be made"))?;
                let account = SavedAccount {
                    directory: directory.to_owned(),
                    email: None,
                    is_email_open: false,
                    key: pem(KEY, &key),
                    url: None,
                };
                self.save_account(&account)?;
                Ok(account)
            }
            // Never replace an account that is there but cannot be read.
            Ok(true) => {
                let broken = || Failure::new(format!("{}: cannot be used", path.display()));
                let text = certificates::read(&path, true).map_err(|_| broken())?;
                serde_json::from_slice(&text).map_err(|_| broken())
            }
            Err(error) => Err(failed(&path, &error)),
        }
    }

    pub(super) fn save_account(&self, account: &SavedAccount) -> Result<(), Failure> {
        save(&self.account_file(&account.directory), account)
    }

    fn state_file(&self, id: &str) -> PathBuf {
        self.0.join(SITES).join(format!("{id}.json"))
    }

    /// Whether the certificate in use is the one in this folder. A site can also use one from
    /// memory, because this folder has none or none that is any good.
    pub(super) fn has(&self, id: &str, used: &CertifiedKey) -> bool {
        certificates::is_saved(&certificate(&self.0, id), used)
    }

    /// What is known about a site and the certificate that it uses. Without a usable file,
    /// Pitu starts over.
    pub(super) fn state(&self, id: &str, used: Option<&CertifiedKey>) -> State {
        let text = certificates::read(&self.state_file(id), true).unwrap_or_default();
        let mut state: State = serde_json::from_slice(&text).unwrap_or_default();
        if !used.is_some_and(|used| self.has(id, used)) {
            // What the file says is about another one, and this folder needs its own.
            state.directory = None;
        }
        state
    }

    pub(super) fn save_state(&self, id: &str, state: &State) -> Result<(), Failure> {
        save(&self.state_file(id), state)
    }

    /// After a job or a clock correction, saving need not wait for another order.
    pub(super) fn save_or_retry(
        &self,
        id: &str,
        state: &mut State,
        now: u64,
    ) -> Result<(), Failure> {
        let saved = self.save_state(id, state);
        state.retry_save_at = saved.is_err().then_some(now + MINUTE);
        saved
    }

    /// Write a new certificate, beside the one that is there.
    pub(super) fn certificate(&self, id: &str, text: &str) -> Result<Unfinished, Failure> {
        Unfinished::write(certificate(&self.0, id), text.as_bytes())
    }

    /// Give a new certificate its own name. What the site still needs from earlier ones is
    /// saved first, so a crash in between loses nothing. After a change of the folder it can
    /// be in one of those `before`. If that fails, the new one gets its place all the same,
    /// and the result says why.
    pub(super) fn place(
        &self,
        file: Unfinished,
        site: &Site,
        text: &str,
        now: u64,
        before: &[PathBuf],
        used: &[Arc<CertifiedKey>],
    ) -> Result<Option<String>, Failure> {
        let id = site.id();
        let earlier_of = |folder: &Path| earlier(folder, &id);
        let (path, others) = (certificate(&self.0, &id), earlier_of(&self.0));
        let read = |path: &Path, most| {
            let text = certificates::read_saved(path, most);
            text.map_err(|_| Failure::new(format!("{}: cannot be used", path.display())))
        };
        let current = read(&path, MOST_BYTES);
        let earlier = self.prepare_earlier();
        let earlier = earlier.and_then(|()| read(&others, MOST_EARLIER_BYTES));
        let text_of = |read: &Result<Option<Vec<u8>>, Failure>| {
            let text = read.as_ref().ok().cloned().flatten();
            text.unwrap_or_default()
        };
        let (old, saved) = (text_of(&current), text_of(&earlier));
        let mut others_too = saved.clone();
        for folder in before {
            let files = [
                read(&certificate(folder, &id), MOST_BYTES),
                read(&earlier_of(folder), MOST_EARLIER_BYTES),
            ];
            others_too.extend(files.iter().flat_map(text_of));
        }
        let new = text.as_bytes();
        let kept = certificates::worth_keeping(&old, &others_too, new, used, site, now);
        // Never replace a file that is there but cannot be read.
        let is_saved = earlier.and_then(|_| {
            if kept.before == saved {
                Ok(())
            } else {
                replace(&others, &kept.before)
            }
        });
        file.finish()?;
        if is_saved.is_ok() && kept.after != kept.before {
            // A key that nobody needs should not stay. The next certificate tries again.
            let _ = replace(&others, &kept.after);
        }
        let (names, why) = match (is_saved, current) {
            (Err(failure), _) => (kept.missing, failure.why),
            (_, Err(failure)) => (kept.unsaved, failure.why),
            _ => (kept.lost, "it is only in memory".to_owned()),
        };
        let names = Some(names.join(", ")).filter(|names| !names.is_empty());
        Ok(names
            .map(|names| format!("an earlier certificate for {names} could not be saved: {why}")))
    }

    pub(super) fn save_status(&self, status: &impl Serialize) -> Result<(), Failure> {
        save(&self.0.join(STATUS), status)
    }
}

/// Replace a file, or remove it if nothing is left for it.
fn replace(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if !bytes.is_empty() {
        return Unfinished::write(path.to_owned(), bytes)?.finish();
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed(path, &error)),
        _ => Ok(()),
    }
}

fn save(path: &Path, value: &impl Serialize) -> Result<(), Failure> {
    let text = serde_json::to_vec_pretty(value)
        .map_err(|_| Failure::new(format!("{}: cannot be written", path.display())))?;
    Unfinished::write(path.to_owned(), &text)?.finish()
}

/// A file under another name, so that nobody ever sees a part of it. It is removed again
/// if it does not get its own name.
#[derive(Debug)]
pub(super) struct Unfinished {
    path: PathBuf,
    /// Absent after it has its own name.
    new: Option<PathBuf>,
}

impl Unfinished {
    fn write(path: PathBuf, bytes: &[u8]) -> Result<Self, Failure> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let new = path.with_file_name(format!(".{name}.new"));
        // Left over from a crash. A new file is the only one whose mode is sure.
        match fs::remove_file(&new) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(failed(&path, &error));
            }
            _ => {}
        }
        let write = || {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&new)?;
            file.write_all(bytes)?;
            file.sync_all()
        };
        let written = write().map_err(|error| failed(&path, &error));
        let file = Self {
            path,
            new: Some(new),
        };
        written.map(|()| file)
    }

    /// Replace the file that is there.
    pub(super) fn finish(mut self) -> Result<(), Failure> {
        let mut rename = || {
            if let Some(new) = &self.new {
                fs::rename(new, &self.path)?;
            }
            self.new = None;
            // The new name has to survive a power cut too.
            let folder = self.path.parent();
            folder.map_or(Ok(()), |folder| File::open(folder)?.sync_all())
        };
        let renamed = rename();
        renamed.map_err(|error| failed(&self.path, &error))
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(new) = &self.new {
            // The next file with this name tries it again.
            let _ = fs::remove_file(new);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::super::order::issue;
    use super::*;
    use crate::config::Config;

    const NOW: u64 = 1_800_000_000;

    /// A certificate with its key, as Pitu saves it, and `more` bytes that say nothing.
    fn text(names: &[&str], more: usize) -> String {
        let dates = ["20260101000000Z", "20400101000000Z"];
        let (certificate, key) = issue::issue_between(names, dates);
        key + &certificate + &"-\n".repeat(more / 2)
    }

    /// A site with the names a, b and c.
    fn site() -> Site {
        let names = "host = 'a.example.com'\naliases = ['b.example.com', 'c.example.com']";
        let text = format!("[[sites]]\nid = 'shop'\n{names}\nport = 8002\n");
        Config::parse(&text).unwrap().sites[0].clone()
    }

    fn put(path: &Path, mode: u32, text: &str) {
        prepare(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn folder(name: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("pitu-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn reads_files_kept_across_updates() {
        // For each release, save the same example with fresh test keys in tests/fixtures/<version>
        // and add a call here. Leave the earlier files unchanged.
        check_kept_files("0.0.2");
    }

    fn check_kept_files(version: &str) {
        use crate::acme::client::Account;
        use crate::live::ConfigFile;
        use crate::tls::Certificates;

        let saved = Path::new("tests/fixtures").join(version);
        let (mut config, _) = ConfigFile::load(&saved.join("pitu.toml"), None).unwrap();
        let root = folder(version);
        config.acme.as_mut().unwrap().storage = root.join("acme");
        let acme = config.acme.as_ref().unwrap();
        for part in ["accounts", "sites"] {
            for file in fs::read_dir(saved.join("acme").join(part)).unwrap() {
                let file = file.unwrap();
                let text = fs::read_to_string(file.path()).unwrap();
                put(
                    &acme.storage.join(part).join(file.file_name()),
                    0o600,
                    &text,
                );
            }
        }
        let store = Store::open(&acme.storage).unwrap();
        let account = store.account(&acme.directory).unwrap();
        assert_eq!(
            account.url.as_deref(),
            Some("https://example.com/account/1")
        );
        Account::new(&account.key().unwrap(), account.url).unwrap();

        let folder = certificates::Folder::new(root.join("certs")).unwrap();
        let id = config.sites[0].id();
        let (certs, problems) = folder.refresh(&config, &Certificates::default(), &id, NOW);
        assert!(problems.is_empty(), "{problems:?}");
        let used = certs.find("example.com").unwrap();
        let state = store.state(&id, Some(used.key()));
        assert_eq!(state.directory.as_ref(), Some(&acme.directory));
        assert_eq!(state.wanted, ["example.com"]);
        assert_eq!(state.renewal.unwrap().at, NOW);
        let order = state.order.unwrap();
        assert_eq!(order.url, "https://example.com/order/2");
        assert_eq!(order.directory, acme.directory);
        assert_eq!(order.names, state.wanted);
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &order.key().unwrap()).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_and_folders_are_private_and_replaced_in_one_step() {
        let root = folder("private");
        let store = Store::open(&root).unwrap();
        let directory = "https://acme.example.com/../../directory";
        let first = store.account(directory).unwrap();
        assert_eq!(store.account(directory).unwrap().key, first.key);
        let state = State {
            failures: 3,
            ..State::default()
        };
        // An open file keeps the old content, so it was not written in place.
        store.save_state("shop", &State::default()).unwrap();
        let old = File::open(store.state_file("shop")).unwrap();
        fs::write(root.join("sites/.shop.json.new"), "half").unwrap();
        store.save_state("shop", &state).unwrap();
        let old: State = serde_json::from_reader(old).unwrap();
        assert_eq!((old, store.state("shop", None)), (State::default(), state));
        store.certificate("shop", "x").unwrap().finish().unwrap();

        assert_eq!(mode(&root), 0o700);
        for name in [ACCOUNTS, SITES] {
            assert_eq!(mode(&root.join(name)), 0o700);
            for file in fs::read_dir(root.join(name)).unwrap() {
                let file = file.unwrap().path();
                assert_eq!(mode(&file), 0o600, "{}", file.display());
                assert!(!file.to_string_lossy().ends_with(".new"));
            }
        }
        assert_eq!(fs::read_dir(root.join(ACCOUNTS)).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_replaced_leaves_nothing_behind() {
        let root = folder("unfinished");
        let store = Store::open(&root).unwrap();
        fs::create_dir(store.state_file("shop")).unwrap();
        assert!(store.save_state("shop", &State::default()).is_err());
        assert_eq!(fs::read_dir(root.join(SITES)).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_broken_state_starts_over_and_a_broken_account_stays() {
        let root = folder("broken");
        let store = Store::open(&root).unwrap();
        fs::write(store.state_file("shop"), "{").unwrap();
        assert_eq!(store.state("shop", None), State::default());
        let directory = "https://acme.example.com/directory";
        store.account(directory).unwrap();
        fs::write(store.account_file(directory), "{").unwrap();
        assert!(store.account(directory).is_err());
        assert_eq!(fs::read(store.account_file(directory)).unwrap(), b"{");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Store::open(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crash_between_two_files_loses_no_certificate() {
        let root = folder("crash");
        let store = Store::open(&root).unwrap();
        let [a, b] = ["a.example.com", "b.example.com"].map(|name| text(&[name], 0));
        put(&certificate(&root, "shop"), 0o600, &a);
        let others = earlier(&root, "shop");
        put(&others, 0o600, &b);
        // The issuer takes the other name now.
        let new = text(&["b.example.com"], 0);
        let file = store.certificate("shop", &new).unwrap();
        // It ends before the new certificate has its name.
        fs::remove_file(root.join("sites/.shop.pem.new")).unwrap();
        assert!(store.place(file, &site(), &new, NOW, &[], &[]).is_err());
        assert_eq!(fs::read_to_string(certificate(&root, "shop")).unwrap(), a);
        let saved = fs::read_to_string(&others).unwrap();
        assert!(
            saved.contains(&b),
            "it is needed until the new one is there"
        );
        assert!(saved.contains(&a), "it is needed from then on");
        // The next attempt ends well, and nothing useless stays.
        let file = store.certificate("shop", &new).unwrap();
        store.place(file, &site(), &new, NOW, &[], &[]).unwrap();
        assert_eq!(fs::read_to_string(certificate(&root, "shop")).unwrap(), new);
        assert_eq!(fs::read_to_string(&others).unwrap(), a);
        assert_eq!(mode(&others), 0o600);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crash_keeps_the_one_that_works_while_the_current_one_has_expired() {
        let root = folder("crash-expired");
        let store = Store::open(&root).unwrap();
        let dates = ["20250101000000Z", "20260101000000Z"];
        let (certificate_text, key) = issue::issue_between(&["a.example.com"], dates);
        let current = key + &certificate_text;
        put(&certificate(&root, "shop"), 0o600, &current);
        let working = text(&["a.example.com", "b.example.com"], 0);
        let others = earlier(&root, "shop");
        put(&others, 0o600, &working);
        // Only one name is left, and the issuer takes it.
        let names = "[[sites]]\nid = 'shop'\nhost = 'a.example.com'\nport = 8002\n";
        let site = Config::parse(names).unwrap().sites[0].clone();
        let new = text(&["a.example.com"], 0);
        let file = store.certificate("shop", &new).unwrap();
        fs::remove_file(root.join("sites/.shop.pem.new")).unwrap();
        assert!(store.place(file, &site, &new, NOW, &[], &[]).is_err());
        assert_eq!(fs::read_to_string(&others).unwrap(), working);
        let file = store.certificate("shop", &new).unwrap();
        store.place(file, &site, &new, NOW, &[], &[]).unwrap();
        assert!(!others.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crash_with_eight_earlier_certificates_loses_none() {
        let root = folder("crash-eight");
        let store = Store::open(&root).unwrap();
        let names: Vec<_> = (0..9).map(|at| format!("n{at}.example.com")).collect();
        let (host, aliases) = (&names[0], names[1..].join("', '"));
        let config = format!("[[sites]]\nhost = '{host}'\naliases = ['{aliases}']\nport = 1\n");
        let site = Config::parse(&config).unwrap().sites[0].clone();
        let id = site.id();
        let texts: Vec<_> = names.iter().map(|name| text(&[name], 0)).collect();
        put(&certificate(&root, &id), 0o600, &texts[0]);
        let others = earlier(&root, &id);
        put(&others, 0o600, &texts[1..].concat());
        // The last name gets the new one, so the first one needs an earlier one now.
        let new = text(&[&names[8]], 0);
        let file = store.certificate(&id, &new).unwrap();
        fs::remove_file(root.join(format!("sites/.{id}.pem.new"))).unwrap();
        assert!(store.place(file, &site, &new, NOW, &[], &[]).is_err());
        let saved = fs::read_to_string(&others).unwrap();
        for (name, text) in names.iter().zip(&texts) {
            assert!(saved.contains(text), "{name}");
        }
        let file = store.certificate(&id, &new).unwrap();
        store.place(file, &site, &new, NOW, &[], &[]).unwrap();
        let saved = fs::read_to_string(&others).unwrap();
        for (at, text) in texts.iter().enumerate() {
            assert_eq!(saved.contains(text), at < 8, "{at}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_certificate_is_placed_whatever_is_with_the_earlier_ones() {
        let root = folder("bad-earlier");
        let store = Store::open(&root).unwrap();
        let old = text(&["a.example.com", "b.example.com"], 0);
        let other = text(&["c.example.com"], 0);
        let others = earlier(&root, "shop");
        for is_folder in [true, false] {
            put(&certificate(&root, "shop"), 0o600, &old);
            if is_folder {
                fs::create_dir_all(&others).unwrap();
            } else {
                fs::remove_dir(&others).unwrap();
                // It is there, but Pitu does not read it.
                put(&others, 0o644, &other);
            }
            let new = text(&["a.example.com"], 0);
            let file = store.certificate("shop", &new).unwrap();
            let placed = store.place(file, &site(), &new, NOW, &[], &[]);
            let told = placed.unwrap();
            assert!(told.is_some());
            assert_eq!(fs::read_to_string(certificate(&root, "shop")).unwrap(), new);
        }
        // What cannot be read is not replaced.
        assert_eq!(fs::read_to_string(&others).unwrap(), other);
        // The same for the current one, which the new one replaces.
        fs::remove_file(&others).unwrap();
        put(&certificate(&root, "shop"), 0o644, &old);
        let new = text(&["a.example.com"], 0);
        let file = store.certificate("shop", &new).unwrap();
        let told = store.place(file, &site(), &new, NOW, &[], &[]).unwrap();
        assert!(told.is_some());
        assert!(!others.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_is_saved_of_earlier_certificates_can_be_read_again() {
        let root = folder("large-earlier");
        let store = Store::open(&root).unwrap();
        let a = text(&["a.example.com"], 250 << 10);
        put(&certificate(&root, "shop"), 0o600, &a);
        let others = earlier(&root, "shop");
        // Pitu wrote no such file. Together with the current one it would be too large.
        put(&others, 0o600, &text(&["b.example.com"], 2200 << 10));
        let new = text(&["c.example.com"], 0);
        let file = store.certificate("shop", &new).unwrap();
        store.place(file, &site(), &new, NOW, &[], &[]).unwrap();
        assert_eq!(fs::read_to_string(&others).unwrap(), a);
        fs::remove_dir_all(root).unwrap();
    }
}
