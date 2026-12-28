//! Compare the file with the last successful load. Only SIGHUP can put it in use.

use std::fs::{self, Metadata};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::digest::{Digest, SHA256, digest};
use tokio::task::spawn_blocking;
use tokio::time::sleep;

use super::{Live, lock};
use crate::config::{Config, LoadError};
use crate::dates;
use crate::failures::Failures;

const MINUTE: Duration = Duration::from_secs(60);

/// What the server read, before it adjusted limits or kept a site's previous port.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: Arc<Path>,
    stamp: Option<Stamp>,
    hash: Digest,
}

impl ConfigFile {
    /// Read the configuration and identify the same bytes for later comparisons.
    ///
    /// # Errors
    ///
    /// Returns the read or validation error of [`Config::load_with_source`].
    pub fn load(path: &Path, open: Option<&[SocketAddr]>) -> Result<(Config, Self), LoadError> {
        let (config, metadata, bytes) = Config::load_with_source(path, open)?;
        let file = Self {
            path: path.into(),
            stamp: Stamp::of(&metadata).ok(),
            hash: digest(&SHA256, &bytes),
        };
        Ok((config, file))
    }

    fn check(
        &self,
        read: impl FnOnce(&Path) -> io::Result<(Metadata, Vec<u8>)>,
    ) -> io::Result<(Stamp, Digest)> {
        let disk = Stamp::of(&fs::metadata(&self.path)?)?;
        if Some(disk) == self.stamp {
            return Ok((disk, self.hash));
        }
        // The size at open may already have changed by the time we read the bytes.
        let (metadata, bytes) = read(&self.path)?;
        Ok((Stamp::of(&metadata)?, digest(&SHA256, &bytes)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    size: u64,
    // A rename can preserve both size and time. A writer can also set the time back.
    file: (u64, u64),
    change: (i64, i64),
}

impl Stamp {
    fn of(metadata: &Metadata) -> io::Result<Self> {
        if !metadata.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            modified: metadata.modified()?,
            size: metadata.len(),
            file: (metadata.dev(), metadata.ino()),
            change: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

/// How the configuration on disk compares with the running server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStatus {
    /// The last successful check found the loaded bytes.
    Current,
    /// A difference has not yet lasted a minute.
    Pending,
    /// A reported edit, with the modification time in the warning.
    Changed(SystemTime),
    /// The name no longer points to a file.
    Missing,
    /// The comparison failed.
    Unreadable,
}

#[derive(Debug)]
pub(super) struct Changes {
    loaded: Digest,
    last: ConfigFile,
    // What the last bytes were, also while the file cannot be read.
    edit: ConfigStatus,
    // The kind of the last failure, and whether it has its line.
    failure: Option<(ConfigStatus, bool)>,
}

impl Changes {
    pub(super) fn new(file: ConfigFile) -> Self {
        Self {
            loaded: file.hash,
            last: file,
            edit: ConfigStatus::Current,
            failure: None,
        }
    }

    fn status(&self) -> ConfigStatus {
        match self.failure {
            Some((failure, true)) => failure,
            _ => self.edit,
        }
    }

    fn observe(&mut self, check: io::Result<(Stamp, Digest)>) -> Option<String> {
        let (stamp, hash) = match check {
            Ok(pair) => pair,
            Err(error) => return self.failed(error.kind()),
        };
        self.failure = None;
        let same = hash.as_ref() == self.last.hash.as_ref();
        self.last.stamp = Some(stamp);
        self.last.hash = hash;

        if hash.as_ref() == self.loaded.as_ref() {
            self.edit = ConfigStatus::Current;
        } else if same && self.edit == ConfigStatus::Pending {
            self.edit = ConfigStatus::Changed(stamp.modified);
            return Some(changed(stamp.modified));
        } else if !same || !matches!(self.edit, ConfigStatus::Changed(_)) {
            self.edit = ConfigStatus::Pending;
        }
        None
    }

    fn failed(&mut self, kind: io::ErrorKind) -> Option<String> {
        use ConfigStatus::{Missing, Unreadable};
        let missing = kind == io::ErrorKind::NotFound;
        let failure = if missing { Missing } else { Unreadable };
        let before = self.failure.replace((failure, false));
        if before.is_none_or(|(kind, _)| kind != failure) {
            return None;
        }
        self.failure = Some((failure, true));
        if before == self.failure {
            return None;
        }
        Some(if missing {
            "Configuration file is missing. Restore the file".into()
        } else {
            "Cannot check the configuration file. Check the file and its permissions".into()
        })
    }
}

fn changed(modified: SystemTime) -> String {
    let time = match modified.duration_since(UNIX_EPOCH) {
        Ok(since) => dates::utc(since.as_secs()),
        Err(before) => format!("{} seconds before 1970", before.duration().as_secs()),
    };
    let pid = std::process::id();
    format!(
        "Configuration changed at {time} but was not reloaded. Check the file and run kill -HUP {pid}"
    )
}

impl Live {
    /// Remember the file used to build the first revision.
    #[must_use]
    pub fn with_config_file(mut self, file: ConfigFile) -> Self {
        self.changes = Mutex::new(Some(Changes::new(file)));
        self
    }

    /// The last comparison or confirmed failure, absent for a configuration built in memory.
    pub fn config_status(&self) -> Option<ConfigStatus> {
        lock(&self.changes).as_ref().map(Changes::status)
    }

    /// Check the file once a minute, without holding up a reload or opening a new revision.
    pub async fn watch_config(self: Arc<Self>, log: Arc<Failures>) {
        loop {
            sleep(MINUTE).await;
            let Some(last) = lock(&self.changes).as_ref().map(|c| c.last.clone()) else {
                // The first reload can bring a file.
                continue;
            };
            // Every load owns a new path, even when its name is unchanged.
            let path = Arc::clone(&last.path);
            let check = spawn_blocking(move || last.check(pitu_config::read_file))
                .await
                .unwrap_or_else(|error| Err(io::Error::other(error)));
            let mut changes = lock(&self.changes);
            let current = changes
                .as_mut()
                .filter(|c| Arc::ptr_eq(&c.last.path, &path));
            if let Some(line) = current.and_then(|c| c.observe(check)) {
                log.say(line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_needs_two_checks_and_has_only_one_line() {
        use ConfigStatus::{Changed, Current, Missing, Pending, Unreadable};
        use io::ErrorKind::{NotFound, PermissionDenied};

        let path = std::env::temp_dir().join(format!("pitu-edits-{}.toml", std::process::id()));
        let original = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        fs::write(&path, original).unwrap();
        let (_, mut file) = ConfigFile::load(&path, None).unwrap();
        // The writer finished between opening the file and reading it.
        file.stamp.as_mut().unwrap().size = u64::MAX;
        let mut changes = Changes::new(file);
        let time = |n| UNIX_EPOCH + Duration::from_secs(n);
        let mut reads = 0;
        for (save, expected_reads, status, warns) in [
            (Ok(None), 1, Current, false),
            (Ok(None), 1, Current, false),
            (Ok(Some("one")), 2, Pending, false),
            (Ok(Some("one")), 3, Changed(time(3)), true),
            (Ok(Some("one")), 4, Changed(time(3)), false),
            (Ok(None), 4, Changed(time(3)), false),
            (Err(NotFound), 4, Changed(time(3)), false),
            (Ok(None), 4, Changed(time(3)), false),
            (Err(PermissionDenied), 4, Changed(time(3)), false),
            (Ok(None), 4, Changed(time(3)), false),
            (Err(PermissionDenied), 4, Changed(time(3)), false),
            (Err(PermissionDenied), 4, Unreadable, true),
            (Ok(None), 4, Changed(time(3)), false),
            (Ok(None), 4, Changed(time(3)), false),
            (Ok(Some("two")), 5, Pending, false),
            (Ok(Some("new")), 6, Pending, false),
            (Err(NotFound), 6, Pending, false),
            (Ok(None), 6, Changed(time(6)), true),
            (Ok(Some(original)), 7, Current, false),
            (Ok(None), 7, Current, false),
            (Err(NotFound), 7, Current, false),
            (Err(NotFound), 7, Missing, true),
            (Err(NotFound), 7, Missing, false),
            (Ok(None), 7, Current, false),
            (Err(NotFound), 7, Current, false),
            (Err(PermissionDenied), 7, Current, false),
            (Err(PermissionDenied), 7, Unreadable, true),
            (Err(PermissionDenied), 7, Unreadable, false),
            (Ok(None), 7, Current, false),
        ] {
            let check = save.map_err(io::Error::from).and_then(|text| {
                if let Some(text) = text {
                    fs::write(&path, text)?;
                    fs::File::open(&path)?.set_modified(time(expected_reads))?;
                }
                changes.last.check(|path| {
                    reads += 1;
                    pitu_config::read_file(path)
                })
            });
            let line = changes.observe(check);
            assert_eq!(reads, expected_reads, "{save:?}");
            assert_eq!(changes.status(), status, "{save:?}");
            assert_eq!(line.is_some(), warns, "{save:?}");
            assert!(line.is_none_or(|line| line.lines().count() == 1));
        }
        fs::remove_file(path).unwrap();
    }
}
