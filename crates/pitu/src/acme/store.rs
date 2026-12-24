//! What Pitu keeps between restarts.
//!
//! Every file belongs to Pitu's user only and is replaced in one step, so a
//! crash leaves the old file or the new one. No name of a file comes from the
//! issuer.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject;
use rustls::sign::CertifiedKey;
use serde::{Deserialize, Serialize};

use super::Failure;
use super::encoding::{base64url, new_key, pem};
use crate::certificates;

const ACCOUNTS: &str = "accounts";
const SITES: &str = "sites";
/// The file for the Sokmo agent.
const STATUS: &str = "status.json";
pub(super) const KEY: &str = "PRIVATE KEY";

/// The file with the key and the certificate of a site. They are in one file so
/// that they always belong together.
pub(crate) fn certificate(storage: &Path, id: &str) -> PathBuf {
    storage.join(SITES).join(format!("{id}.pem"))
}

/// The folder of the `storage` setting.
#[derive(Debug, Clone)]
pub(super) struct Store(PathBuf);

/// An account with an issuer.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SavedAccount {
    pub directory: String,
    pub email: Option<String>,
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
}

/// Names that an issuer refused while the certificate for the others is not there yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Refused {
    pub directory: String,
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
    /// The key for the certificate, PKCS #8 in PEM.
    key: String,
}

impl Open {
    pub(super) fn new(url: String, directory: String, names: Vec<String>, key: &[u8]) -> Self {
        Self {
            url,
            directory,
            names,
            key: pem(KEY, key),
        }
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

impl Store {
    /// Create the folders if they do not exist.
    pub(super) fn open(root: &Path) -> Result<Self, Failure> {
        for folder in [root.to_owned(), root.join(ACCOUNTS), root.join(SITES)] {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&folder)
                .map_err(|error| failed(&folder, &error))?;
            let metadata = fs::metadata(&folder).map_err(|error| failed(&folder, &error))?;
            // Whoever can write here can replace a key.
            if metadata.permissions().mode() & 0o022 != 0 {
                let why = "other users can write to this folder. Set the mode to 0700";
                return Err(Failure::new(format!("{}: {why}", folder.display())));
            }
        }
        Ok(Self(root.to_owned()))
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

    /// What is known about a site. Without a usable file, Pitu starts over.
    pub(super) fn state(&self, id: &str) -> State {
        let text = certificates::read(&self.state_file(id), true).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub(super) fn save_state(&self, id: &str, state: &State) -> Result<(), Failure> {
        save(&self.state_file(id), state)
    }

    /// Write a new certificate, beside the one that is there.
    pub(super) fn certificate(&self, id: &str, text: &str) -> Result<Unfinished, Failure> {
        Unfinished::write(certificate(&self.0, id), text.as_bytes())
    }

    pub(super) fn save_status(&self, status: &impl Serialize) -> Result<(), Failure> {
        save(&self.0.join(STATUS), status)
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

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("pitu-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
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
        assert_eq!((old, store.state("shop")), (State::default(), state));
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
        assert_eq!(store.state("shop"), State::default());
        let directory = "https://acme.example.com/directory";
        store.account(directory).unwrap();
        fs::write(store.account_file(directory), "{").unwrap();
        assert!(store.account(directory).is_err());
        assert_eq!(fs::read(store.account_file(directory)).unwrap(), b"{");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Store::open(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
