//! The configuration in use, and how a new revision replaces it.

use std::ops::Deref;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use crate::config::{Config, ConfigError, LoadError};
use crate::routing::Router;

/// Routes for the current revision, shared by every connection.
///
/// A revision is built completely before it is published in one step. A
/// failed reload changes nothing.
#[derive(Debug)]
pub struct Live {
    current: RwLock<Arc<Router<'static>>>,
    /// Changes after `current` does.
    version: AtomicUsize,
    reloading: Mutex<()>,
    open_files: u64,
    cores: usize,
}

impl Live {
    /// Start with a first revision.
    ///
    /// # Errors
    ///
    /// Returns the validation error if the configuration is invalid.
    pub fn new(config: Config) -> Result<Self, ConfigError> {
        Ok(Self {
            current: RwLock::new(Arc::new(Router::owned(config)?)),
            version: AtomicUsize::new(0),
            reloading: Mutex::new(()),
            open_files: u64::MAX,
            cores: 1,
        })
    }

    /// Check later revisions against the number of files that may be open, for
    /// a server on this number of cores.
    #[must_use]
    pub fn with_open_files(mut self, open_files: u64, cores: usize) -> Self {
        self.open_files = open_files;
        self.cores = cores;
        self
    }

    /// The current routes. Keep the result for the whole request, so that a
    /// reload cannot change its site halfway.
    pub fn current(&self) -> Arc<Router<'static>> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replace the configuration with the content of a file.
    ///
    /// Returns the number of connections if the default had to be lowered.
    ///
    /// # Errors
    ///
    /// Returns an error and keeps the current revision if the file cannot be
    /// read, is invalid, changes an address or needs too many open files.
    pub fn reload(&self, path: &Path) -> Result<Option<u32>, LoadError> {
        // Without this, a slow reload could publish an older file last.
        let _reloading = self
            .reloading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let invalid = |error| LoadError::config(path, error);
        let mut config = Config::load(path)?;
        let current = self.current();
        current.config().check_reload(&config).map_err(invalid)?;
        let lowered = config
            .fit_open_files(self.open_files, self.cores)
            .map_err(invalid)?;
        let router = Router::owned(config).map_err(invalid)?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(router);
        self.version.fetch_add(1, Ordering::Release);
        Ok(lowered)
    }
}

/// One revision of the routes. A core that shares it with its own requests only
/// has a count of its own.
#[derive(Debug)]
pub struct Revision(Arc<Router<'static>>);

impl Deref for Revision {
    type Target = Router<'static>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The routes as one core reads them.
///
/// Cores that change one shared count with every request slow each other down.
/// With a view they share only a version, which they read.
#[derive(Debug)]
pub struct View {
    live: Arc<Live>,
    /// Only the core of this view takes this lock, so nobody waits for it.
    seen: Mutex<(usize, Arc<Revision>)>,
}

impl View {
    /// A view for one core.
    pub fn new(live: Arc<Live>) -> Self {
        let seen = Mutex::new(Self::read(&live));
        Self { live, seen }
    }

    /// The version comes first. An older revision never passes for a newer one,
    /// and a reload in between only means that the next request reads again.
    fn read(live: &Live) -> (usize, Arc<Revision>) {
        let version = live.version.load(Ordering::Acquire);
        (version, Arc::new(Revision(live.current())))
    }

    /// The same as [`Live::current`]. A finished reload is always seen.
    pub fn current(&self) -> Arc<Revision> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.0 != self.live.version.load(Ordering::Acquire) {
            *seen = Self::read(&self.live);
        }
        Arc::clone(&seen.1)
    }
}
