//! The positions needed when one valid file can have several diagnostics.

use std::collections::HashMap;
use std::fs::File;
use std::net::SocketAddr;
use std::path::Path;

use toml::de::DeTable;

use crate::{Acme, Config, ConfigError, Field, Key, LoadError, Location, Server, Site, read};

/// Values in the file that the server checks after validation.
pub struct Locations {
    /// The connection limit, or the server table for the default.
    pub connections: Location,
    /// The connection limit for one address, when set.
    pub connections_per_ip: Option<Location>,
    /// The request limit for one visitor, when set.
    pub requests_per_ip: Option<Location>,
    /// The listening addresses, including defaults.
    pub listeners: HashMap<SocketAddr, Location>,
    /// Sites by id.
    pub sites: HashMap<String, SiteLocations>,
    /// The issuer's CA file, when set.
    pub directory_ca: Option<Location>,
}

/// Positions of the values of one site.
pub struct SiteLocations {
    /// The host of a site with a certificate problem.
    pub host: Location,
    /// The remaining names in the order of [`crate::Site::names`].
    pub other_names: Vec<Location>,
    /// The application port or PHP socket.
    pub upstream: Location,
    /// The port of each path rule, when set, in file order.
    pub path_ports: Vec<Option<Location>>,
    /// The public exception of each path rule, when set, in file order.
    pub path_public: Vec<Option<Location>>,
    path_keys: Vec<Vec<(&'static str, Location)>>,
    /// The public folder, when set.
    pub public: Option<Location>,
    /// The storage folder, when set.
    pub storage: Option<Location>,
}

pub(super) fn read_input(path: &Path) -> Result<Vec<u8>, LoadError> {
    File::open(path)
        .and_then(read)
        .map_err(|error| LoadError::read(path, error))
}

impl Config {
    // A page can fail to open after parsing, when the server builds the revision.
    pub(super) fn locate_pages(&mut self, input: &str) -> Result<(), ConfigError> {
        let mut pages = self
            .sites
            .iter_mut()
            .enumerate()
            .filter_map(|(i, site)| {
                let mode = site.maintenance.as_mut()?;
                mode.page.as_ref()?;
                Some((i, mode))
            })
            .peekable();
        if pages.peek().is_none() {
            return Ok(());
        }
        let document = DeTable::parse(input).map_err(|e| ConfigError::from_toml(input, &e))?;
        let mut places = Vec::new();
        for (i, mode) in pages {
            let key = Key::Site(i, Field::Maintenance("page"));
            if let Some(span) = key.span(document.get_ref()) {
                let at = mode.at.insert(Location { line: 1, column: 1 });
                places.push((span.start, at));
            }
        }
        locate(input, places);
        Ok(())
    }

    pub(super) fn checked<'a>(
        path: &Path,
        bytes: &'a [u8],
        advise: impl FnOnce(Location, &str),
    ) -> Result<(Self, &'a str), LoadError> {
        let (config, input) = Self::from_bytes(path, bytes, None)?;
        if config.acme.as_ref().is_some_and(Acme::uses_test_issuer) {
            if let Some(at) = Key::Acme("directory").locate(input) {
                advise(
                    at,
                    "Browsers do not trust certificates from the Let's Encrypt test issuer. \
                     Remove directory from [acme] before going live.",
                );
            }
        }
        Ok((config, input))
    }

    /// Like [`Self::load_with_advice`], with locations for checks on the server.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::load_with_advice`].
    pub fn load_for_check(
        path: &Path,
        advise: impl FnOnce(Location, &str),
    ) -> Result<(Self, Locations), LoadError> {
        let bytes = read_input(path)?;
        let (config, input) = Self::checked(path, &bytes, advise)?;
        let document = DeTable::parse(input)
            .map_err(|error| LoadError::config(path, ConfigError::from_toml(input, &error)))?;
        let locations = Locations::new(&config, input, document.get_ref());
        Ok((config, locations))
    }
}

impl SiteLocations {
    fn new(site: &Site, start: Location) -> Self {
        Self {
            host: start,
            other_names: vec![start; site.aliases.len() + site.redirect_from.len()],
            upstream: start,
            path_ports: site
                .paths
                .iter()
                .map(|rule| rule.port().map(|_| start))
                .collect(),
            path_public: site
                .paths
                .iter()
                .map(|rule| rule.is_public().then_some(start))
                .collect(),
            path_keys: vec![Vec::new(); site.paths.len()],
            public: site.public.as_ref().map(|_| start),
            storage: site.storage.as_ref().map(|_| start),
        }
    }

    /// Point to each setting that a block keeps Pitu from using.
    pub fn advise_blocked_paths(&self, site: &Site, mut advise: impl FnMut(Location, &str)) {
        for (rule, keys) in site.paths.iter().zip(&self.path_keys) {
            if keys.is_empty() || !site.never_uses(rule) {
                continue;
            }
            for &(key, at) in keys {
                advise(
                    at,
                    &format!(
                        "A block or the list of sensitive paths covers this path, so Pitu answers 404 and never uses {key}. \
                         Remove this path rule or choose another path."
                    ),
                );
            }
        }
    }
}

fn locate_path_keys<'a>(
    document: &DeTable<'_>,
    site: usize,
    paths: &'a mut [Vec<(&'static str, Location)>],
    start: Location,
    places: &mut Vec<(usize, &'a mut Location)>,
) {
    let table = |index: usize| {
        let site = document.get("sites")?.get_ref().get(site)?.get_ref();
        site.get("paths")?
            .get_ref()
            .get(index)?
            .get_ref()
            .as_table()
    };
    for (index, keys) in paths.iter_mut().enumerate() {
        let Some(table) = table(index) else { continue };
        // A dotted key or a table header can put the value on another line.
        for key in ["port", "limits", "rate", "access"] {
            if table.contains_key(key) {
                keys.push((key, start));
            }
        }
        for (key, position) in keys {
            if let Some((name, _)) = table.get_key_value(*key) {
                places.push((name.span().start, position));
            }
        }
    }
}

impl Locations {
    /// Only a limit written in the file can be a mistake by the operator.
    pub fn advise_visitor_limits(&self, server: &Server, mut advise: impl FnMut(Location, &str)) {
        let total = server.connections();
        for (at, limit, key, effect) in [
            (
                self.connections_per_ip,
                server.max_connections_per_ip,
                "max_connections_per_ip",
                "Pitu refuses new connections once max_connections is reached.",
            ),
            (
                self.requests_per_ip,
                server.max_requests_per_ip,
                "max_requests_per_ip",
                "Once the number of open requests reaches max_connections, Pitu answers 503 on the next request.",
            ),
        ] {
            if let Some(at) = at.filter(|_| limit > total) {
                advise(at, &format!("{effect} Set {key} to {total} or less."));
            }
        }
    }

    fn new(config: &Config, input: &str, document: &DeTable<'_>) -> Self {
        let start = Location { line: 1, column: 1 };
        let mut result = Self {
            connections: start,
            connections_per_ip: None,
            requests_per_ip: None,
            listeners: HashMap::new(),
            sites: HashMap::new(),
            directory_ca: config
                .acme
                .as_ref()
                .and_then(|a| a.directory_ca.as_ref())
                .map(|_| start),
        };
        let mut places = Vec::new();
        let server = document.get("server").map_or(0, |s| s.span().start);
        let offset = |key: Key| key.span(document).map_or(server, |span| span.start);
        places.push((
            offset(Key::Server("max_connections")),
            &mut result.connections,
        ));
        for (key, at) in [
            ("max_connections_per_ip", &mut result.connections_per_ip),
            ("max_requests_per_ip", &mut result.requests_per_ip),
        ] {
            if let Some(span) = Key::Server(key).span(document) {
                places.push((span.start, at.insert(start)));
            }
        }
        if let Some(at) = &mut result.directory_ca {
            places.push((offset(Key::Acme("directory_ca")), at));
        }
        for (key, list) in [
            ("http", &config.server.http),
            ("https", &config.server.https),
        ] {
            for (i, &address) in list.iter().enumerate() {
                let span = Key::Address(key, i).span(document);
                let location = span.and_then(|span| Location::of(input, &span));
                result.listeners.insert(address, location.unwrap_or(start));
            }
        }
        let mut sites: Vec<_> = config
            .sites
            .iter()
            .map(|site| SiteLocations::new(site, start))
            .collect();
        for (i, (site, at)) in config.sites.iter().zip(&mut sites).enumerate() {
            let value = |field| offset(Key::Site(i, field));
            let upstream = if site.php.is_some() {
                Field::Socket
            } else {
                Field::Port
            };
            places.push((value(upstream), &mut at.upstream));
            locate_path_keys(document, i, &mut at.path_keys, start, &mut places);
            for (key, positions) in [
                ("port", &mut at.path_ports),
                ("public", &mut at.path_public),
            ] {
                for (index, position) in positions.iter_mut().enumerate() {
                    if let Some(position) = position {
                        places.push((value(Field::Path(index, key)), position));
                    }
                }
            }
            if let Some(public) = &mut at.public {
                places.push((value(Field::Folder("public")), public));
            }
            if let Some(storage) = &mut at.storage {
                places.push((value(Field::Folder("storage")), storage));
            }
            let names = std::iter::once(&mut at.host).chain(&mut at.other_names);
            for ((field, _), position) in site.named_fields().zip(names) {
                places.push((value(field), position));
            }
        }
        locate(input, places);
        result.sites = config
            .sites
            .iter()
            .map(|site| site.id().into_owned())
            .zip(sites)
            .collect();
        result
    }
}

fn locate(input: &str, mut places: Vec<(usize, &mut Location)>) {
    // Count characters once, even for a long list of sites.
    places.sort_unstable_by_key(|&(offset, _)| offset);
    let mut position = Location { line: 1, column: 1 };
    let mut previous = 0;
    for (offset, at) in places {
        for letter in input[previous..offset].chars() {
            if letter == '\n' {
                position.line += 1;
                position.column = 1;
            } else {
                position.column += 1;
            }
        }
        *at = position;
        previous = offset;
    }
}
