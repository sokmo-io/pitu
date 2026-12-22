//! Errors that tell the operator what to fix and where.

use std::error::Error;
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// A position in a configuration file, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    /// Line number.
    pub line: usize,
    /// Column in characters, not bytes.
    pub column: usize,
}

impl Location {
    /// Find a byte offset in the text it came from.
    pub(crate) fn of(input: &str, span: &Range<usize>) -> Option<Self> {
        let before = input.get(..span.start)?;
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        Some(Self {
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
        })
    }
}

/// Why a configuration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
    location: Option<Location>,
}

impl ConfigError {
    pub(crate) fn new(message: String, location: Option<Location>) -> Self {
        Self { message, location }
    }

    pub(crate) fn from_toml(input: &str, error: &toml::de::Error) -> Self {
        let location = error.span().and_then(|span| Location::of(input, &span));
        Self::new(error.message().replace('\n', ", "), location)
    }

    /// The problem on one line, without its location.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Where the problem is. Absent for a configuration assembled in memory.
    pub fn location(&self) -> Option<Location> {
        self.location
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(Location { line, column }) = self.location {
            write!(f, "line {line}, column {column}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl Error for ConfigError {}

/// Why a configuration file could not be used.
///
/// Displays as `path:line:column: message`, which editors can follow.
#[derive(Debug)]
pub struct LoadError {
    path: PathBuf,
    problem: Problem,
}

#[derive(Debug)]
enum Problem {
    Read(io::Error),
    Config(ConfigError),
}

impl LoadError {
    pub(crate) fn read(path: &Path, error: io::Error) -> Self {
        Self {
            path: path.to_owned(),
            problem: Problem::Read(error),
        }
    }

    /// Name the file that an invalid configuration came from.
    pub fn config(path: &Path, error: ConfigError) -> Self {
        Self {
            path: path.to_owned(),
            problem: Problem::Config(error),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        match &self.problem {
            Problem::Read(error) => write!(f, ": {error}"),
            Problem::Config(error) => {
                if let Some(Location { line, column }) = error.location {
                    write!(f, ":{line}:{column}")?;
                }
                write!(f, ": {}", error.message)
            }
        }
    }
}

impl Error for LoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.problem {
            Problem::Read(error) => Some(error),
            Problem::Config(error) => Some(error),
        }
    }
}
