//! Errors that tell the operator what to fix and where.

mod unknown;

use std::error::Error;
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use toml::de::DeTable;

use crate::limits::number_range;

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
    message: Message,
    location: Option<Location>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Message {
    /// About a key that looks like a setting.
    UnknownKey(String),
    Other(String),
}

impl ConfigError {
    pub(crate) fn new(mut message: String, location: Option<Location>) -> Self {
        // A quoted key can put terminal controls in the parser's message.
        if message.contains(char::is_control) {
            message = message.replace(char::is_control, "?");
        }
        Self {
            message: Message::Other(message),
            location,
        }
    }

    pub(crate) fn from_toml(input: &str, error: &toml::de::Error) -> Self {
        let location = error.span().and_then(|span| Location::of(input, &span));
        if let Some(message) = value_kind(input, error) {
            return Self::new(message, location);
        }
        if let Some(unknown) = unknown::explain(error.message()) {
            let message = if unknown.is_plain {
                Message::UnknownKey(unknown.message)
            } else {
                Message::Other(unknown.message)
            };
            return Self { message, location };
        }
        Self::new(error.message().replace('\n', ", "), location)
    }

    /// The problem on one line, without its location.
    pub fn message(&self) -> &str {
        match &self.message {
            Message::UnknownKey(text) | Message::Other(text) => text,
        }
    }

    /// The only message that a report for a program may repeat. Every other one can hold a value,
    /// a path or an address.
    pub fn unknown_key_message(&self) -> Option<&str> {
        match &self.message {
            Message::UnknownKey(text) => Some(text),
            Message::Other(_) => None,
        }
    }

    /// Where the problem is. Absent for a configuration assembled in memory.
    pub fn location(&self) -> Option<Location> {
        self.location
    }
}

fn value_kind(input: &str, error: &toml::de::Error) -> Option<String> {
    let span = error.span()?;
    let message = error.message();
    let wrong_kind = matches!(
        message,
        "wanted string or table" | "expected empty array" | "expected empty table"
    ) || message.starts_with("invalid type:")
        || message.starts_with("invalid value: integer ")
        || message.starts_with("invalid length ")
        || message.starts_with("wanted exactly 1 element")
        || message.starts_with("expected table, found ")
        // TOML presents a date as a field with this name. A real key can have it too.
        || (message.starts_with("unknown field `$__toml_private_datetime`")
            && input.get(span.clone())?.parse::<toml::value::Datetime>().is_ok());
    if !wrong_kind {
        return None;
    }
    // The error gives the value's span but not the key. Use the same parser for
    // dotted keys, inline tables and lists that cover more than one line.
    let document = DeTable::parse(input).ok()?;
    in_table("", document.get_ref(), span.start)
}

fn in_table(section: &str, table: &DeTable<'_>, offset: usize) -> Option<String> {
    table.iter().find_map(|(key, value)| {
        let key = key.get_ref().as_ref();
        let child = |name| in_table(name, value.get_ref().as_table()?, offset);
        let entries = |name| {
            value
                .get_ref()
                .as_array()?
                .iter()
                .find_map(|entry| in_table(name, entry.get_ref().as_table()?, offset))
        };
        let nested = match (section, key) {
            ("", "server") => child("[server]"),
            ("", "acme") => child("[acme]"),
            ("", "networks") => child("[networks]"),
            ("", "sites") => entries("[[sites]]"),
            ("[[sites]]" | "[[sites.paths]]", "access") => child("access"),
            ("[[sites]]" | "[[sites.paths]]", "rate") => child("rate"),
            ("[[sites]]", "paths") => entries("[[sites.paths]]"),
            ("[[sites.paths]]", "limits") => child("[sites.paths.limits]"),
            ("[[sites]]", "maintenance") => child("[sites.maintenance]"),
            ("[[sites]]", "response") => child("[sites.response]"),
            ("[[sites]]", "limits") => child("[sites.limits]"),
            ("[[sites]]", "php" | "trusted_proxies") => child(key),
            _ => None,
        };
        if nested.is_some() {
            return nested;
        }
        // For a dotted key like visitor_engine.hyper, the implicit table's
        // span covers only visitor_engine. The error points at hyper's value.
        let covers = value.span().contains(&offset)
            || value
                .get_ref()
                .as_table()
                .is_some_and(|table| table.values().any(|child| child.span().contains(&offset)));
        if !covers {
            return None;
        }
        instruction(section, key)
    })
}

fn instruction(section: &str, key: &str) -> Option<String> {
    if section == "[networks]" {
        return Some(format!(
            "{section}: write {key:?} as a list of addresses or ranges in quotes."
        ));
    }
    let kind = match key {
        "sites" => return Some("write each site in its own [[sites]] table.".into()),
        "server" | "acme" | "networks" => {
            return Some(format!("put these settings under [{key}]."));
        }
        "paths" => return Some("write each path in its own [[sites.paths]] table.".into()),
        "compress" | "sensitive_paths" => "true or false, without quotes",
        "rate" => "a table with requests, per_seconds and burst",
        "access" => "a table with allow or deny",
        "allow" | "deny" => "a list of addresses, ranges or network names in quotes",
        "public" if section == "[[sites.paths]]" => "true, without quotes",
        "block" => "true, without quotes",
        "prefix" | "exact" => "a path in quotes starting with /",
        "maintenance" => "a table, for example maintenance = {}",
        "response" => "a table, for example response = { hsts_seconds = 0 }",
        "immutable" => "a list of path prefixes in quotes",
        "limits" => "a table, for example limits = { body_mib = 64 }",
        "php" => r#"a table, for example php = { socket = "/run/shop.sock" }"#,
        "trusted_proxies" => "a table with from and header",
        "id" | "host" | "email" | "profile" | "directory" => "text in quotes",
        "public" | "storage" | "socket" | "page" | "directory_ca" => "a path in quotes",
        "aliases" | "redirect_from" | "from" => "a list of names in quotes",
        "http" | "https" => "a list of 1 to 16 addresses in quotes, each with a port",
        "visitor_engine" | "application_client" => r#""hyper" or "pitu-http""#,
        "header" => r#""x-forwarded-for" or "cf-connecting-ip""#,
        _ => {
            let range = number_range(key)?;
            let (low, high) = (range.start(), range.end());
            return Some(format!(
                "{section}: write {key} as a whole number from {low} to {high}, without quotes."
            ));
        }
    };
    Some(format!("{section}: write {key} as {kind}."))
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(Location { line, column }) = self.location {
            write!(f, "line {line}, column {column}: ")?;
        }
        f.write_str(self.message())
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
                write!(f, ": {}", error.message())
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
