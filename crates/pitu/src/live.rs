//! The configuration in use, and how a new revision replaces it.

use std::path::Path;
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
    reloading: Mutex<()>,
    open_files: u64,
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
            reloading: Mutex::new(()),
            open_files: u64::MAX,
        })
    }

    /// Check later revisions against the number of files that may be open.
    #[must_use]
    pub fn with_open_files(mut self, open_files: u64) -> Self {
        self.open_files = open_files;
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
        let lowered = config.fit_open_files(self.open_files).map_err(invalid)?;
        let router = Router::owned(config).map_err(invalid)?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(router);
        Ok(lowered)
    }
}
