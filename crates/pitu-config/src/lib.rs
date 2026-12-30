//! The TOML schema shared by Pitu and the Sokmo agent.
//!
//! Use [`Config::load`] for files, [`Config::parse`] for text and
//! [`Config::validate`] for configurations assembled in memory. A configuration
//! describes the entire server.

mod access;
mod acme;
mod check;
mod error;
mod limits;
mod maintenance;
mod names;
mod networks;
pub mod paths;
pub mod questions;
mod rate;
mod response;
mod rules;
mod spelling;

#[cfg(test)]
#[path = "../tests/schema/mod.rs"]
mod schema;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml::de::DeTable;

use limits::{conflict, optional_number, out_of_range, port, takes_in};

pub use access::{Access, Source};
pub use acme::Acme;
pub use check::{Locations, SiteLocations};
pub use error::{ConfigError, LoadError, Location};
pub use limits::{ApplicationClient, FileShortage, Limits, Server, VisitorEngine};
pub use maintenance::Maintenance;
pub use networks::{Network, ProxyHeader, TrustedProxies, counted, is_near};
pub use rate::Rate;
pub use response::Response;
pub use rules::PathRule;
pub use spelling::one_edit;

/// Far more than a configuration needs. This only keeps a wrong file out of memory.
const MOST_MIB: u64 = 16;

/// One complete configuration revision.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Settings that apply before Pitu knows the site of a request.
    #[serde(default)]
    pub server: Server,
    /// Automatic certificates. Without it, Pitu asks nobody for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme: Option<Acme>,
    /// Names for lists of addresses. Sites refer to them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub networks: BTreeMap<String, Vec<Network>>,
    /// Sites to serve. Add at least one `[[sites]]` table.
    pub sites: Vec<Site>,
}

/// A Laravel site served by one application on IPv4 loopback, or by PHP-FPM.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    /// Stable name for logs and counters. Defaults to the host in lower case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Primary DNS name and destination of the redirects.
    pub host: String,
    /// Additional DNS names that serve the same site directly.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// DNS names that redirect to the primary name.
    #[serde(default)]
    pub redirect_from: Vec<String>,
    /// TCP port of the application on 127.0.0.1. Choose either `port` or `php`.
    #[serde(
        default,
        deserialize_with = "port",
        skip_serializing_if = "Option::is_none"
    )]
    pub port: Option<u16>,
    /// PHP-FPM runs `index.php` in the folder named by `public`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<Php>,
    /// The folder whose files Pitu serves itself. Without it, Pitu serves no
    /// files of this site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<PathBuf>,
    /// Folder for uploads under `/storage`. Requires `public`. A link in that folder
    /// would let the site change which files Pitu serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<PathBuf>,
    /// How much and how long a request may take.
    #[serde(default)]
    pub limits: Limits,
    /// Whoever may state the address of a visitor. Without it, nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxies: Option<TrustedProxies>,
    /// Answer 404 for sensitive paths such as /.env. The default is true.
    #[serde(default = "protect_sensitive_paths")]
    pub sensitive_paths: bool,
    /// Client address rules for the whole site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
    /// Request rate for each client of this site.
    #[serde(
        default,
        deserialize_with = "crate::rate::table",
        skip_serializing_if = "Option::is_none"
    )]
    pub rate: Option<Rate>,
    /// Paths with their own access rules, blocks, application ports or limits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathRule>,
    /// Headers and compression for answers from this site.
    #[serde(default)]
    pub response: Response,
    /// Send 503 until this table is removed.
    #[serde(
        default,
        deserialize_with = "maintenance::table",
        skip_serializing_if = "Option::is_none"
    )]
    pub maintenance: Option<Maintenance>,
}

/// Where PHP-FPM listens for a site.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Php {
    /// The whole path of its Unix socket. There is no TCP, because whoever reaches PHP-FPM
    /// can run code as the site.
    pub socket: PathBuf,
    /// How many processes the pool has at most. With it, the requests above that number wait in
    /// Pitu, and visitors take turns. Without it, all of them go to PHP-FPM at once.
    #[serde(
        default,
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub processes: Option<u32>,
}

/// The most [`processes`](Php::processes) of one pool.
const MOST_PROCESSES: u32 = 1_000;

fn protect_sensitive_paths() -> bool {
    true
}

impl Site {
    /// The `id`, or the host in lower case when the file sets none.
    pub fn id(&self) -> Cow<'_, str> {
        match &self.id {
            Some(id) => Cow::Borrowed(id),
            None => Cow::Owned(self.host.to_ascii_lowercase()),
        }
    }

    /// Whether this is its [`id`](Self::id), without making a copy.
    pub fn has_id(&self, id: &str) -> bool {
        if let Some(own) = &self.id {
            return own == id;
        }
        let host = self.host.bytes().map(|byte| byte.to_ascii_lowercase());
        host.eq(id.bytes())
    }

    /// Why no request could reach an application, if that is so.
    fn upstream_problem(&self) -> Option<(Field, &'static str)> {
        match (self.port, &self.php) {
            (None, None) => Some((
                Field::Whole,
                "add the port of the application, or php with the socket of PHP-FPM.",
            )),
            (Some(_), Some(_)) => Some((
                Field::Php,
                "use either port or php. PHP-FPM takes the place of an application.",
            )),
            (Some(0), None) => Some((Field::Port, "choose a port between 1 and 65535.")),
            (None, Some(php)) if !whole_path(&php.socket) => Some((
                Field::Socket,
                "socket must be the whole path of a Unix socket, from / on and without \"..\".",
            )),
            (None, Some(php)) if php.socket.as_os_str().len() > MAX_SOCKET => Some((
                Field::Socket,
                "the path of the socket is too long for the system. Use at most 107 characters.",
            )),
            (None, Some(_)) if self.public.is_none() => {
                Some((Field::Php, "php needs public, the folder with index.php."))
            }
            (None, Some(php))
                if php
                    .processes
                    .is_some_and(|number| !(1..=MOST_PROCESSES).contains(&number)) =>
            {
                Some((
                    Field::Processes,
                    "processes must be from 1 to 1000. Write pm.max_children of the pool.",
                ))
            }
            _ => None,
        }
    }

    fn named_fields(&self) -> impl Iterator<Item = (Field, &String)> {
        let aliases = self.aliases.iter().enumerate();
        let redirects = self.redirect_from.iter().enumerate();
        std::iter::once((Field::Host, &self.host))
            .chain(aliases.map(|(index, name)| (Field::Alias(index), name)))
            .chain(redirects.map(|(index, name)| (Field::RedirectFrom(index), name)))
    }

    /// Names that route directly to the application.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.host.as_str()).chain(self.aliases.iter().map(String::as_str))
    }

    /// Every name of the site, with those that redirect.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.hosts()
            .chain(self.redirect_from.iter().map(String::as_str))
    }
}

impl Config {
    /// Read and validate a configuration file, with the addresses in it.
    ///
    /// # Errors
    ///
    /// Returns an error if this is not a plain file of at most 16 MiB, if it cannot be
    /// read or if its content is invalid.
    pub fn load(path: &Path) -> Result<Self, LoadError> {
        Self::load_with_source(path, None).map(|(config, ..)| config)
    }

    /// The same for a server that listens on `open`, whatever addresses the file has.
    ///
    /// # Errors
    ///
    /// Returns an error if this is not a plain file of at most 16 MiB, if it cannot be
    /// read or if its content is invalid.
    pub fn load_for(path: &Path, open: &[SocketAddr]) -> Result<Self, LoadError> {
        Self::load_with_source(path, Some(open)).map(|(config, ..)| config)
    }

    /// Also return the metadata and bytes of the file that was read. The name may
    /// already point to a different file when this returns.
    ///
    /// # Errors
    ///
    /// As for [`Config::load`] or, with listening addresses, [`Config::load_for`].
    pub fn load_with_source(
        path: &Path,
        open: Option<&[SocketAddr]>,
    ) -> Result<(Self, Metadata, Vec<u8>), LoadError> {
        let (metadata, bytes) = read_file(path).map_err(|error| LoadError::read(path, error))?;
        let (config, _) = Self::from_bytes(path, &bytes, open)?;
        Ok((config, metadata, bytes))
    }

    /// The same as [`Config::load`], but the text can also come from a pipe such as
    /// `/dev/stdin`. This waits for whoever writes to it, so a server must not use it.
    /// `advise` hears about a valid file that is probably a mistake.
    ///
    /// # Errors
    ///
    /// Returns an error if there are more than 16 MiB, if they cannot be read or if the
    /// content is invalid.
    pub fn load_with_advice(
        path: &Path,
        advise: impl FnOnce(Location, &str),
    ) -> Result<Self, LoadError> {
        let bytes = check::read_input(path)?;
        Self::checked(path, &bytes, advise).map(|(config, _)| config)
    }

    fn from_bytes<'a>(
        path: &Path,
        bytes: &'a [u8],
        open: Option<&[SocketAddr]>,
    ) -> Result<(Self, &'a str), LoadError> {
        let input = std::str::from_utf8(bytes).map_err(|_| {
            let error = io::Error::new(ErrorKind::InvalidData, "the file is not valid UTF-8");
            LoadError::read(path, error)
        })?;
        let config =
            Self::parse_for(input, open).map_err(|error| LoadError::config(path, error))?;
        Ok((config, input))
    }

    /// Read and validate a complete TOML document, with the addresses in it.
    ///
    /// # Errors
    ///
    /// Returns the first syntax or validation error, with its location.
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        Self::parse_for(input, None)
    }

    fn parse_for(input: &str, open: Option<&[SocketAddr]>) -> Result<Self, ConfigError> {
        let mut config: Self =
            toml::from_str(input).map_err(|error| ConfigError::from_toml(input, &error))?;
        let checked = config.check().and_then(|()| match open {
            Some(open) => config.check_ports(open),
            None => config.check_addresses(),
        });
        match checked {
            Ok(()) => {
                config.locate_pages(input)?;
                Ok(config)
            }
            Err(invalid) => {
                let location = invalid.key.locate(input);
                Err(ConfigError::new(invalid.message, location))
            }
        }
    }

    /// Check every number and ensure every name has one unambiguous route. This does not
    /// look at the addresses, because a server can have others.
    ///
    /// # Errors
    ///
    /// Returns a message suitable for display in the Sokmo panel.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.check()
            .map_err(|invalid| ConfigError::new(invalid.message, None))
    }

    /// Check that a running server can move from this revision to `next`.
    ///
    /// # Errors
    ///
    /// Returns an error if the addresses differ. Opening and closing listeners
    /// can fail halfway, so that needs a restart.
    pub fn check_reload(&self, next: &Self) -> Result<(), ConfigError> {
        let sorted = |addresses: &[SocketAddr]| {
            let mut addresses = addresses.to_vec();
            addresses.sort_unstable();
            addresses
        };
        let (old, new) = (&self.server, &next.server);
        for (key, old, new) in [
            ("http", &old.http, &new.http),
            ("https", &old.https, &new.https),
        ] {
            if sorted(old) != sorted(new) {
                let message = format!(
                    "[server]: a reload cannot change the {key} addresses. Restart Pitu to use \
                     the new ones."
                );
                return Err(ConfigError::new(message, None));
            }
        }
        Ok(())
    }

    /// Check that no site points at a server that listens on `open`.
    ///
    /// # Errors
    ///
    /// Returns an error that names the site and the address.
    pub fn check_open(&self, open: &[SocketAddr]) -> Result<(), ConfigError> {
        self.check_ports(open)
            .map_err(|invalid| ConfigError::new(invalid.message, None))
    }

    /// Whether the addresses in the file can be used.
    fn check_addresses(&self) -> Result<(), Invalid> {
        let Server { http, https, .. } = &self.server;
        if let Some((key, problem)) = conflict(http, https) {
            let message = format!("[server]: {problem}");
            return Err(Invalid { key, message });
        }
        self.check_ports(&[&http[..], https].concat())
    }

    /// A site on a port of Pitu itself would get each request back, again and again,
    /// until no connection is left for the other sites.
    fn check_ports(&self, open: &[SocketAddr]) -> Result<(), Invalid> {
        for (index, site) in self.sites.iter().enumerate() {
            for (field, port) in site.port_fields() {
                let application = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let mut open = open.iter();
                if let Some(address) = open.find(|address| takes_in(**address, application)) {
                    let (number, host) = (index + 1, &site.host);
                    let of = match field {
                        Field::Path(..) => " for a path",
                        _ => "",
                    };
                    return Err(Invalid {
                        key: Key::Site(index, field),
                        message: format!(
                            "Site {number}: {host:?} cannot use port {port}{of}, because Pitu itself \
                             listens on {address}. Write the port of the application."
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// The processes belong to the pool, so all sites with its socket have the same.
    fn check_pools(&self) -> Result<(), Invalid> {
        let mut pools = HashMap::new();
        for (index, site) in self.sites.iter().enumerate() {
            let Some(php) = &site.php else { continue };
            let &mut (first, processes) = pools
                .entry(&php.socket)
                .or_insert((index + 1, php.processes));
            if processes != php.processes {
                let field = php.processes.map_or(Field::Php, |_| Field::Processes);
                return Err(Invalid {
                    key: Key::Site(index, field),
                    message: format!(
                        "Site {}: processes must be the same as for site {first}, because both \
                         have the same socket.",
                        index + 1
                    ),
                });
            }
        }
        Ok(())
    }

    fn check(&self) -> Result<(), Invalid> {
        self.server.check()?;
        if let Some(acme) = &self.acme {
            acme.check()?;
        }
        self.check_networks()?;
        if self.sites.is_empty() {
            return Err(Invalid {
                key: Key::Sites,
                message: "Add at least one site using [[sites]].".into(),
            });
        }

        self.check_pools()?;
        let mut names = HashMap::new();
        let mut ids = HashMap::new();
        for (index, site) in self.sites.iter().enumerate() {
            let number = index + 1;
            let invalid = |field, problem| Invalid {
                key: Key::Site(index, field),
                message: format!("Site {number}: {problem}"),
            };
            if let Some((field, problem)) = site.upstream_problem() {
                return Err(invalid(field, problem.into()));
            }
            if let Some((key, problem)) = out_of_range(&site.limits.numbers()) {
                return Err(invalid(Field::Limit(key), problem));
            }
            for (key, folder) in [("public", &site.public), ("storage", &site.storage)] {
                if folder.as_deref().is_some_and(|folder| !whole_path(folder)) {
                    let problem = format!(
                        "{key} must be the whole path of a folder, from / on and without \"..\"."
                    );
                    return Err(invalid(Field::Folder(key), problem));
                }
            }
            if site.storage.is_some() && site.public.is_none() {
                let problem = "storage needs public, the folder with the other files.".into();
                return Err(invalid(Field::Folder("storage"), problem));
            }
            if let Some(mode) = &site.maintenance {
                mode.check()
                    .map_err(|(field, problem)| invalid(field, problem))?;
            }
            self.check_proxies(index, site)?;
            site.response
                .check()
                .map_err(|(field, problem)| invalid(field, problem))?;
            if let Some(access) = &site.access {
                access
                    .check(self, None)
                    .map_err(|(field, problem)| invalid(field, problem))?;
            }
            if let Some(rate) = site.rate {
                rate.check(None)
                    .map_err(|(field, problem)| invalid(field, problem))?;
            }
            site.check_paths(self)
                .map_err(|(field, problem)| invalid(field, problem))?;
            for (field, host) in site.named_fields() {
                if !valid_host(host) {
                    let problem = format!(
                        "{host:?} is not a valid DNS name. Use a name such as example.com."
                    );
                    return Err(invalid(field, problem));
                }
                if let Some(owner) = names.insert(host.to_ascii_lowercase(), number) {
                    let problem = format!("the name {host:?} is already in use by site {owner}.");
                    return Err(invalid(field, problem));
                }
            }
            // A default comes from the host, so that is the value to change.
            let field = site.id.as_ref().map_or(Field::Host, |_| Field::Id);
            let id = site.id();
            if !valid_id(&id) {
                let problem = if site.id.is_some() {
                    format!(
                        "{id:?} is not a valid id. Use 1 to {MAX_ID} lower-case letters, \
                         digits, hyphens and dots."
                    )
                } else {
                    format!(
                        "this host is too long to be the id of the site too. Set an id with at \
                         most {MAX_ID} characters."
                    )
                };
                return Err(invalid(field, problem));
            }
            if let Some(owner) = ids.insert(id.into_owned(), number) {
                let id = site.id();
                let problem = format!("the id {id:?} is already in use by site {owner}.");
                return Err(invalid(field, problem));
            }
        }
        Ok(())
    }
}

/// Check that addresses which do not come from a file can be opened together.
///
/// # Errors
///
/// Returns an error that names the addresses.
pub fn check_overlap(http: &[SocketAddr], https: &[SocketAddr]) -> Result<(), ConfigError> {
    match conflict(http, https) {
        Some((_, problem)) => Err(ConfigError::new(format!("Cannot listen: {problem}"), None)),
        None => Ok(()),
    }
}

/// Open a file for reading, but never wait for the other end of a pipe. Look at what was
/// opened before you read from it, because another file can take the name at any time.
///
/// # Errors
///
/// Returns the error of the system.
pub fn open_without_waiting(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    // This changes nothing for a plain file.
    options.read(true).custom_flags(libc::O_NONBLOCK).open(path)
}

/// Read the configuration without parsing it, with the same limits as [`Config::load`].
///
/// # Errors
///
/// Returns an error for anything but a readable plain file of at most 16 MiB.
pub fn read_file(path: &Path) -> io::Result<(Metadata, Vec<u8>)> {
    let file = open_without_waiting(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "this is not a file",
        ));
    }
    Ok((metadata, read(file)?))
}

fn read(file: File) -> io::Result<Vec<u8>> {
    let most = MOST_MIB * 1024 * 1024;
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > most) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("the file is larger than {MOST_MIB} MiB"),
        ));
    }
    Ok(bytes)
}

/// A validation error and the key that caused it.
struct Invalid {
    key: Key,
    message: String,
}

enum Key {
    Server(&'static str),
    /// An address in one of the two lists.
    Address(&'static str, usize),
    Acme(&'static str),
    /// A list in `[networks]`.
    Networks(String),
    Sites,
    Site(usize, Field),
}

#[derive(Clone, Copy)]
enum Field {
    Id,
    Host,
    Alias(usize),
    RedirectFrom(usize),
    Port,
    Php,
    Socket,
    Processes,
    /// Something is missing, so there is no value to show.
    Whole,
    Folder(&'static str),
    Limit(&'static str),
    Maintenance(&'static str),
    Hsts,
    Immutable(usize),
    Path(usize, &'static str),
    Rate(Option<usize>, &'static str),
    PathLimit(usize, &'static str),
    Access(Option<usize>, Option<(&'static str, Option<usize>)>),
    TrustedProxies,
    /// A name in `from`.
    TrustedFrom(usize),
}

impl Key {
    /// Read the document again only when a message needs a location.
    fn locate(&self, input: &str) -> Option<Location> {
        let document = DeTable::parse(input).ok()?;
        Location::of(input, &self.span(document.get_ref())?)
    }

    fn span(&self, document: &DeTable<'_>) -> Option<std::ops::Range<usize>> {
        let site = |index: usize| Some(document.get("sites")?.get_ref().get(index)?.get_ref());
        let value = match *self {
            Self::Server(key) => document.get("server")?.get_ref().get(key)?,
            Self::Address(key, index) => {
                let server = document.get("server")?;
                match server.get_ref().get(key) {
                    Some(addresses) => addresses.get_ref().get(index)?,
                    // The default, which the file does not show.
                    None => server,
                }
            }
            Self::Acme(key) => document.get("acme")?.get_ref().get(key)?,
            Self::Networks(ref name) => document.get("networks")?.get_ref().get(name.as_str())?,
            Self::Sites => document.get("sites")?,
            Self::Site(index, Field::Whole) => document.get("sites")?.get_ref().get(index)?,
            Self::Site(index, field) => {
                let site = site(index)?;
                match field {
                    Field::Id => site.get("id")?,
                    Field::Host => site.get("host")?,
                    Field::Alias(name) => site.get("aliases")?.get_ref().get(name)?,
                    Field::RedirectFrom(name) => site.get("redirect_from")?.get_ref().get(name)?,
                    Field::Port => site.get("port")?,
                    Field::Php => site.get("php")?,
                    Field::Socket => site.get("php")?.get_ref().get("socket")?,
                    Field::Processes => site.get("php")?.get_ref().get("processes")?,
                    Field::Whole => return None,
                    Field::Folder(key) => site.get(key)?,
                    Field::Limit(key) => site.get("limits")?.get_ref().get(key)?,
                    Field::Maintenance(key) => site.get("maintenance")?.get_ref().get(key)?,
                    Field::Hsts => site.get("response")?.get_ref().get("hsts_seconds")?,
                    Field::Immutable(index) => site
                        .get("response")?
                        .get_ref()
                        .get("immutable")?
                        .get_ref()
                        .get(index)?,
                    Field::Rate(path, key) => {
                        let owner = match path {
                            Some(i) => site.get("paths")?.get_ref().get(i)?.get_ref(),
                            None => site,
                        };
                        owner.get("rate")?.get_ref().get(key)?
                    }
                    Field::PathLimit(rule, key) => {
                        let path = site.get("paths")?.get_ref().get(rule)?.get_ref();
                        path.get("limits")?.get_ref().get(key)?
                    }
                    Field::Path(rule, key) => {
                        site.get("paths")?.get_ref().get(rule)?.get_ref().get(key)?
                    }
                    Field::Access(path, entry) => {
                        let owner = match path {
                            Some(i) => site.get("paths")?.get_ref().get(i)?.get_ref(),
                            None => site,
                        };
                        let access = owner.get("access")?;
                        match entry {
                            None => access,
                            Some((key, None)) => access.get_ref().get(key)?,
                            Some((key, Some(i))) => access.get_ref().get(key)?.get_ref().get(i)?,
                        }
                    }
                    Field::TrustedProxies => site.get("trusted_proxies")?,
                    Field::TrustedFrom(name) => {
                        let proxies = site.get("trusted_proxies")?.get_ref();
                        proxies.get("from")?.get_ref().get(name)?
                    }
                }
            }
        };
        Some(value.span())
    }
}

/// The longest DNS name.
const MAX_NAME: usize = 253;
/// Pitu names files after the id. The longest is `.<id>.json.new`, and a file system
/// allows 255 bytes.
const MAX_ID: usize = 245;

fn valid_id(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'))
}

/// Linux has 108 bytes for the path of a socket, with a zero at the end.
const MAX_SOCKET: usize = 107;

/// Whether this names one file or folder, and not all files of the server.
fn whole_path(path: &Path) -> bool {
    let mut parts = path.components();
    parts.next() == Some(Component::RootDir)
        && parts.clone().next().is_some()
        && parts.all(|part| matches!(part, Component::Normal(_)))
        && !path.as_os_str().as_encoded_bytes().contains(&0)
}

fn valid_host(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.parse::<Ipv4Addr>().is_err()
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_site_knows_its_id_without_a_copy() {
        let table = "[[sites]]\nport = 1\nhost =";
        let text = format!("{table} 'Shop.Example.com'\n{table} 'b.example.com'\nid = 'other'\n");
        let config = Config::parse(&text).unwrap();
        let ids = [
            "shop.example.com",
            "Shop.Example.com",
            "shop.example",
            "other",
            "b.example.com",
            "",
        ];
        for site in &config.sites {
            for id in ids {
                assert_eq!(
                    site.has_id(id),
                    site.id() == id,
                    "{id:?} of {:?}",
                    site.host
                );
            }
        }
    }

    #[test]
    fn agent_can_round_trip_the_example() {
        let config = Config::parse(include_str!("../../../examples/pitu.toml")).unwrap();
        assert_eq!(config.sites.len(), 3);
        assert_eq!(config.sites[1].aliases, Vec::<String>::new());
        assert_eq!(config.sites[1].redirect_from, Vec::<String>::new());
        assert_eq!(config.sites[0].id(), "example.com");
        assert_eq!(config.sites[1].id(), "shop");
        assert_eq!(config.sites[2].id(), "blog");
        assert_eq!(config.sites[2].port, None);
        assert!(config.sites[2].php.is_some());
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn rejects_missing_sites_and_invalid_ports() {
        assert!(
            Config::parse("sites = []")
                .unwrap_err()
                .message()
                .contains("[[sites]]")
        );
        for port in ["0", "-1", "65536", "'8000'"] {
            let input = format!("[[sites]]\nhost = 'example.com'\nport = {port}");
            assert!(Config::parse(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn rejects_misspelt_options_and_remote_upstreams() {
        for field in ["redirect_www", "address"] {
            let input = format!("[[sites]]\nhost = 'example.com'\nport = 8000\n{field} = 'remote'");
            assert!(Config::parse(&input).unwrap_err().message().contains(field));
        }
    }

    #[test]
    fn rejects_invalid_names() {
        for host in [
            "",
            "a..b",
            "bad name",
            "127.0.0.1",
            "[::1]",
            "-a",
            "b-",
            "a:80",
            "a/b",
            "*.example.com",
            "café",
            &"a".repeat(64),
            &"abc.".repeat(64),
        ] {
            let input = format!("[[sites]]\nhost = '{host}'\nport = 8000");
            let error = Config::parse(&input).unwrap_err();
            assert!(error.message().contains("DNS"), "{host}");
        }
    }

    #[test]
    fn all_names_share_one_case_insensitive_namespace() {
        let base =
            "[[sites]]\nhost = 'example.com'\nport = 8000\nredirect_from = ['www.example.com']\n";
        for extra in [
            "aliases = ['EXAMPLE.COM']",
            "aliases = ['shop', 'Shop']",
            "aliases = ['www.example.com']",
            "[[sites]]\nhost = 'WWW.example.com'\nport = 8001",
            "[[sites]]\nhost = 'shop'\nport = 8001\naliases = ['example.com']",
            "[[sites]]\nhost = 'shop'\nport = 8001\nredirect_from = ['Example.com']",
            "[[sites]]\nhost = 'shop'\nport = 8001\nredirect_from = ['www.example.com']",
        ] {
            assert!(
                Config::parse(&format!("{base}{extra}"))
                    .unwrap_err()
                    .message()
                    .contains("already in use by site 1")
            );
        }
    }

    #[test]
    fn errors_point_at_the_value_to_fix() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        for (extra, line, column, message) in [
            ("aliases = ['a', 'b c']", 4, 17, "\"b c\""),
            ("[[sites]]\nhost = 'EXAMPLE.com'\nport = 1", 5, 8, "site 1"),
            ("[[sites]]\nhost = 'a'\nport = 0", 6, 8, "Site 2"),
            ("[[sites]]\nhost = 'a'\nport = 70000", 6, 8, "1 and 65535"),
            ("[[sites]]\nhost = 'a'", 4, 1, "port"),
            ("prot = 8001", 4, 1, "prot"),
            (r#""bad\rkey" = 1"#, 4, 1, "bad"),
            (r#""bad\u001B[2K\u0085key" = 1"#, 4, 1, "key"),
            ("redirect_from = yes", 4, 17, ""),
            ("redirect_from = ['a', 'EXAMPLE.com']", 4, 23, "site 1"),
            // Columns count characters, so an editor lands on the right one.
            ("aliases = ['é']", 4, 12, "DNS"),
            ("aliases = [ # é\n'www']\nport = 2", 6, 1, "duplicate"),
        ] {
            let input = format!("{site}{extra}");
            let error = Config::parse(&input).unwrap_err();
            assert_eq!(error.location(), Some(Location { line, column }), "{error}");
            assert!(error.message().contains(message), "{error}");
            assert!(!error.message().contains(char::is_control), "{error:?}");
        }
    }

    #[test]
    fn an_id_defaults_to_the_host_and_is_unique() {
        let base = "[[sites]]\nhost = 'Example.com'\nport = 1\n";
        assert_eq!(Config::parse(base).unwrap().sites[0].id(), "example.com");
        let named = Config::parse(&format!("{base}id = 'shop-1.eu'")).unwrap();
        assert_eq!(named.sites[0].id(), "shop-1.eu");

        // With its ending, the name of a file in the storage has at most 255 bytes.
        let longest = "a".repeat(245);
        assert!(Config::parse(&format!("{base}id = '{longest}'")).is_ok());
        let long = "a".repeat(246);
        for id in ["", "Shop", "a b", "a_b", "a/b", "caf\u{e9}", "a\\nb", &long] {
            let error = Config::parse(&format!("{base}id = \"{id}\"")).unwrap_err();
            assert!(error.message().contains("not a valid id"), "{error}");
            assert_eq!(error.location(), Some(Location { line: 4, column: 6 }));
        }
        let second = "[[sites]]\nhost = 'b'\nport = 2\nid = ";
        for (first, second, line) in [
            ("id = 'x'\n", format!("{second}'x'"), 8),
            // The default of one site counts too, in either order.
            ("", format!("{second}'example.com'"), 7),
            ("id = 'b'\n", "[[sites]]\nhost = 'B'\nport = 2".into(), 6),
        ] {
            let error = Config::parse(&format!("{base}{first}{second}")).unwrap_err();
            assert!(error.message().starts_with("Site 2: the id"), "{error}");
            assert!(error.message().ends_with("by site 1."), "{error}");
            assert_eq!(error.location().unwrap().line, line, "{error}");
        }
    }

    #[test]
    fn a_folder_is_a_whole_path() {
        let base = "[[sites]]\nhost = 'example.com'\nport = 1\n";
        let config = Config::parse(base).unwrap();
        assert_eq!(config.sites[0].public, None);
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("public"), "{text}");

        let both = "public = '/home/shop/current/public'\nstorage = '/home/shop/files'\n";
        let config = Config::parse(&format!("{base}{both}")).unwrap();
        let site = &config.sites[0];
        assert_eq!(
            site.public.as_deref(),
            Some(Path::new("/home/shop/current/public"))
        );
        assert_eq!(site.storage.as_deref(), Some(Path::new("/home/shop/files")));
        let text = toml::to_string(&config).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), config);

        for path in [
            "",
            "public",
            "./public",
            "/",
            "//",
            "/a/../b",
            "/..",
            "/a\\u0000b",
        ] {
            let path = path.replace("\\\\", "\\");
            for (key, other, column) in [("public", "", 10), ("storage", "public = '/a'\n", 11)] {
                let input = format!("{base}{other}{key} = \"{path}\"");
                let error = Config::parse(&input).unwrap_err();
                let message = error.message();
                assert!(message.starts_with("Site 1: "), "{input}: {error}");
                assert!(message.contains(key), "{input}: {error}");
                let line = if other.is_empty() { 4 } else { 5 };
                assert_eq!(error.location(), Some(Location { line, column }), "{error}");
            }
        }
        let error = Config::parse(&format!("{base}storage = '/a'")).unwrap_err();
        assert!(error.message().contains("storage needs public"), "{error}");
        assert_eq!(
            error.location(),
            Some(Location {
                line: 4,
                column: 11
            })
        );
    }

    #[test]
    fn a_site_has_a_port_or_php() {
        let base = "[[sites]]\nhost = 'example.com'\npublic = '/srv/shop/public'\n";
        let php = "php = { socket = '/run/shop-web.sock' }\n";
        let config = Config::parse(&format!("{base}{php}")).unwrap();
        let site = &config.sites[0];
        assert_eq!(site.port, None);
        let socket = site.php.as_ref().map(|php| &*php.socket);
        assert_eq!(socket, Some(Path::new("/run/shop-web.sock")));
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("port"), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), config);
        // A table of its own is the same.
        let table = format!("{base}[sites.php]\nsocket = '/run/shop-web.sock'\n");
        assert_eq!(Config::parse(&table).unwrap(), config);
        // PHP-FPM listens on no port, so it cannot be one of Pitu.
        let open = "0.0.0.0:80".parse().unwrap();
        assert!(config.check_open(&[open]).is_ok());

        let port = Config::parse("[[sites]]\nhost = 'example.com'\nport = 8001").unwrap();
        assert!(!toml::to_string(&port).unwrap().contains("php"));

        let long = |length: usize| format!("php = {{ socket = '/{}' }}", "a".repeat(length - 1));
        assert!(Config::parse(&format!("{base}{}", long(107))).is_ok());
        for (extra, line, column, message) in [
            ("", 1, 1, "add the port"),
            ("port = 0", 4, 8, "between 1 and 65535"),
            (&format!("port = 8001\n{php}"), 5, 7, "either port or php"),
            ("php = '/run/shop.sock'", 4, 7, "php = { socket"),
            ("php = {}", 4, 7, "socket"),
            ("php = { socket = '/a', port = 1 }", 4, 24, "port"),
            ("php = { socket = '' }", 4, 18, "whole path"),
            ("php = { socket = '127.0.0.1:9000' }", 4, 18, "whole path"),
            ("php = { socket = 'unix:/run/a' }", 4, 18, "whole path"),
            ("php = { socket = '/run/../a' }", 4, 18, "whole path"),
            (&long(108), 4, 18, "too long"),
            (
                "php = { socket = '/a', processes = 0 }",
                4,
                36,
                "from 1 to 1000",
            ),
            (
                "php = { socket = '/a', processes = -1 }",
                4,
                36,
                "from 1 to 1000",
            ),
            (
                "php = { socket = '/a', processes = 1001 }",
                4,
                36,
                "from 1 to 1000",
            ),
            (
                "php = { socket = '/a', processes = 99999999999 }",
                4,
                36,
                "from 1 to 1000",
            ),
            (
                "php = { socket = '/a', processes = '8' }",
                4,
                36,
                "write processes as a whole number from 1 to 1000, without quotes.",
            ),
        ] {
            let error = Config::parse(&format!("{base}{extra}")).unwrap_err();
            assert!(error.message().contains(message), "{extra}: {error}");
            let location = Some(Location { line, column });
            assert_eq!(error.location(), location, "{extra}: {error}");
        }
        let input = format!("[[sites]]\nhost = 'example.com'\n{php}");
        let error = Config::parse(&input).unwrap_err();
        assert!(error.message().contains("php needs public"), "{error}");
        assert_eq!(error.location(), Some(Location { line: 3, column: 7 }));
    }

    #[test]
    fn a_pool_has_one_number_of_processes_whoever_uses_it() {
        let site = |name: &str, socket: &str, more: &str| {
            format!(
                "[[sites]]\nhost = '{name}.example.com'\npublic = '/a'\n\
                 php = {{ socket = '{socket}'{more} }}\n"
            )
        };
        let (one, eight) = (", processes = 1", ", processes = 8");
        for (first, second, column) in [
            (("/a", eight), ("/a", eight), None),
            (("/a", ""), ("/a", ""), None),
            (("/a", one), ("/b", eight), None),
            (("/a", one), ("/a", eight), Some(36)),
            (("/a", ""), ("/a", eight), Some(36)),
            (("/a", eight), ("/a", ""), Some(7)),
        ] {
            let text = site("a", first.0, first.1) + &site("b", second.0, second.1);
            let config = Config::parse(&text);
            let Some(column) = column else {
                let config = config.unwrap();
                let again = toml::to_string(&config).unwrap();
                assert_eq!(again.contains("processes"), !first.1.is_empty());
                assert_eq!(Config::parse(&again).unwrap(), config);
                continue;
            };
            let error = config.unwrap_err();
            assert!(
                error.message().contains("the same as for site 1"),
                "{error}"
            );
            assert_eq!(error.location(), Some(Location { line: 8, column }));
        }
    }

    #[test]
    fn a_host_that_is_too_long_for_an_id_needs_one() {
        let site = |length: usize| {
            let host = "abc.".repeat(63)[..length].to_owned();
            format!("[[sites]]\nhost = '{host}'\nport = 1\n")
        };
        assert!(Config::parse(&site(245)).is_ok());
        let error = Config::parse(&site(247)).unwrap_err();
        assert!(error.message().contains("Set an id"), "{error}");
        assert_eq!(error.location(), Some(Location { line: 2, column: 8 }));
        assert!(Config::parse(&(site(247) + "id = 'shop'")).is_ok());
    }

    #[test]
    fn a_site_cannot_have_a_port_of_pitu_itself() {
        let sites = "[[sites]]\nhost = 'example.com'\nport = 8001\n\
                     [[sites]]\nhost = 'shop.example.com'\nport = 8080\n";
        for (address, receives) in [
            ("127.0.0.1:8080", true),
            ("0.0.0.0:8080", true),
            ("[::]:8080", true),
            ("[::ffff:127.0.0.1]:8080", true),
            ("[::ffff:0.0.0.0]:8080", true),
            // Nothing that is sent to 127.0.0.1 arrives there.
            ("[::1]:8080", false),
            ("127.0.0.2:8080", false),
            ("203.0.113.1:8080", false),
            ("[::]:8081", false),
        ] {
            for key in ["http", "https"] {
                let input = format!("[server]\n{key} = ['{address}']\n{sites}");
                let result = Config::parse(&input);
                assert_eq!(result.is_err(), receives, "{input}");
                let Err(error) = result else { continue };
                assert_eq!(error.location(), Some(Location { line: 8, column: 8 }));
                let expected = format!(
                    "Site 2: \"shop.example.com\" cannot use port 8080, because Pitu itself \
                     listens on {address}. Write the port of the application."
                );
                assert_eq!(error.message(), expected);
            }
        }
        // The addresses that Pitu has without a table count too.
        for (port, accepted) in [(80, false), (443, false), (81, true)] {
            let input = format!("[[sites]]\nhost = 'example.com'\nport = {port}");
            assert_eq!(Config::parse(&input).is_ok(), accepted, "{port}");
        }
    }

    #[test]
    fn the_client_for_applications_is_our_own_unless_the_file_says_so() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
        let with =
            |name: &str| Config::parse(&format!("[server]\napplication_client = {name}\n{site}"));
        let config = Config::parse(site).unwrap();
        assert_eq!(
            config.server.application_client,
            ApplicationClient::PituHttp
        );
        assert_eq!(with("'pitu-http'").unwrap(), config);
        // The key goes away again, so a file has it only if it matters.
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("application_client"), "{text}");
        let hyper = with("'hyper'").unwrap();
        assert_eq!(hyper.server.application_client, ApplicationClient::Hyper);
        let text = toml::to_string(&hyper).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), hyper);
        // A reload can go there and back.
        assert!(config.check_reload(&hyper).is_ok() && hyper.check_reload(&config).is_ok());
        for name in ["'Hyper'", "''", "'pitu_http'", "true"] {
            let error = with(name).unwrap_err();
            let location = Location {
                line: 2,
                column: 22,
            };
            assert_eq!(error.location(), Some(location), "{error}");
        }
    }

    #[test]
    fn hyper_reads_visitors_unless_the_file_says_so() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
        let with =
            |name: &str| Config::parse(&format!("[server]\nvisitor_engine = {name}\n{site}"));
        let config = Config::parse(site).unwrap();
        assert_eq!(config.server.visitor_engine, VisitorEngine::Hyper);
        assert_eq!(with("'hyper'").unwrap(), config);
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("visitor_engine"), "{text}");
        let own = with("'pitu-http'").unwrap();
        assert_eq!(own.server.visitor_engine, VisitorEngine::PituHttp);
        // One setting does not change the other.
        let both = with("'pitu-http'\napplication_client = 'hyper'").unwrap();
        assert_eq!(both.server.application_client, ApplicationClient::Hyper);
        assert_eq!(both.server.visitor_engine, VisitorEngine::PituHttp);
        let text = toml::to_string(&own).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), own);
        assert!(config.check_reload(&own).is_ok() && own.check_reload(&config).is_ok());
        for name in ["'Hyper'", "''", "'pitu_http'", "true"] {
            let error = with(name).unwrap_err();
            let location = Location {
                line: 2,
                column: 18,
            };
            assert_eq!(error.location(), Some(location), "{error}");
        }
    }

    #[test]
    fn only_a_restart_changes_the_addresses() {
        for key in ["http", "https"] {
            let with = |list: &str| {
                let site = "[[sites]]\nhost = 'example.com'\nport = 8001";
                Config::parse(&format!("[server]\n{key} = [{list}]\n{site}")).unwrap()
            };
            let current = with("'[::]:81', '127.0.0.1:8080'");
            let reordered = with("'127.0.0.1:8080', '[::]:81'");
            assert!(current.check_reload(&reordered).is_ok());
            for other in ["'[::]:81'", "'[::]:81', '127.0.0.1:8081'"] {
                let error = current.check_reload(&with(other)).unwrap_err();
                assert!(error.message().contains("Restart Pitu"), "{error}");
                assert!(error.message().contains(&format!("the {key} ")), "{error}");
            }
        }
    }

    #[test]
    fn errors_name_the_file_and_position() {
        let missing = Config::load(Path::new("missing.toml")).unwrap_err();
        assert!(missing.to_string().starts_with("missing.toml: "));
        let error = Config::load(Path::new("Cargo.toml")).unwrap_err();
        assert!(error.to_string().starts_with("Cargo.toml:"), "{error}");
        assert!(error.to_string().contains("`sites`"), "{error}");
    }

    #[test]
    fn only_a_plain_file_of_a_limited_size_is_loaded() {
        const LIMIT: usize = 16 * 1024 * 1024;
        let folder = std::env::temp_dir().join(format!("pitu-config-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("size.toml");
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        for (length, accepted) in [(LIMIT, true), (LIMIT + 1, false)] {
            // A comment fills the rest.
            let text = format!("{site}#{}", " ".repeat(length - site.len() - 1));
            fs::write(&path, text).unwrap();
            let result = Config::load(&path).map_err(|error| error.to_string());
            assert_eq!(result.is_ok(), accepted, "{length}");
            if let Err(error) = result {
                assert!(
                    error.ends_with(": the file is larger than 16 MiB"),
                    "{error}"
                );
            }
        }
        for path in [&*folder, Path::new("/dev/null")] {
            let error = Config::load(path).unwrap_err().to_string();
            assert_eq!(error, format!("{}: this is not a file", path.display()));
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nesting_cannot_exhaust_the_stack() {
        for open in ["[", "{a=", "[{a="] {
            let input = format!("sites = {}", open.repeat(100_000));
            assert!(Config::parse(&input).is_err());
        }
        assert!(Config::parse(&format!("{}a = 1", "a.".repeat(100_000))).is_err());
    }
}
