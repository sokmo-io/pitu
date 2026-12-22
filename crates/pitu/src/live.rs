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
        })
    }

    /// The current routes. Keep the result for the whole request, so that a
    /// reload cannot change its site halfway.
    pub fn current(&self) -> Arc<Router<'static>> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replace the configuration with the content of a file.
    ///
    /// # Errors
    ///
    /// Returns an error and keeps the current revision if the file cannot be
    /// read or is invalid.
    pub fn reload(&self, path: &Path) -> Result<(), LoadError> {
        // Without this, a slow reload could publish an older file last.
        let _reloading = self
            .reloading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let config = Config::load(path)?;
        let router = Router::owned(config).map_err(|error| LoadError::config(path, error))?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(router);
        Ok(())
    }
}
