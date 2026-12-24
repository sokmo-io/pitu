//! Numbers that bound what clients and applications may use.
//!
//! Each number has one entry in a `numbers` table with its range. Validation,
//! the error and its location all use that entry.

use std::net::{Ipv6Addr, SocketAddr};
use std::ops::RangeInclusive;

use serde::{Deserialize, Deserializer, Serialize};

use crate::{Config, ConfigError, Invalid, Key};

const MIB: u64 = 1024 * 1024;
/// Client connections when the file sets no number.
const DEFAULT_CONNECTIONS: u32 = 10_000;
/// Open files for everything except clients, applications, cores and listeners,
/// such as logs and the configuration file.
const OTHER_FILES: u64 = 30;
/// Open files that the runtime of one core needs.
const CORE_FILES: u64 = 4;
/// The files of this number of cores are set aside even if there are fewer.
const LEAST_CORES: usize = 8;

/// A key, its value and the values it may have.
type Number = (&'static str, u32, RangeInclusive<u32>);

/// The code that sends requests to the applications.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ApplicationClient {
    /// The library that did it before. It stays for two releases, as a way back.
    Hyper,
    /// Pitu's own.
    #[default]
    PituHttp,
}

/// The code that reads the requests of visitors over HTTP/1.1.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VisitorEngine {
    /// The library that Pitu has used from the start.
    #[default]
    Hyper,
    /// Pitu's own, which is new.
    PituHttp,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Settings of the `[server]` table.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    /// Addresses for plain HTTP. `[::]` also accepts IPv4.
    pub http: Vec<SocketAddr>,
    /// Addresses for HTTPS. `[::]` also accepts IPv4.
    pub https: Vec<SocketAddr>,
    /// Client connections in total. Read it with [`Server::connections`].
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_connections: Option<u32>,
    /// Time for the TLS handshake, and for the request line and headers. Each
    /// counts from its first byte.
    #[serde(deserialize_with = "number")]
    pub header_seconds: u32,
    /// Size of the request line and headers together.
    #[serde(deserialize_with = "number")]
    pub header_kib: u32,
    /// Time a connection stays open without a request.
    #[serde(deserialize_with = "number")]
    pub idle_seconds: u32,
    /// For tests, until one of the two is gone. See RFC 0003.
    #[serde(skip_serializing_if = "is_default")]
    pub application_client: ApplicationClient,
    /// The same for the other side. HTTP/2 stays with hyper. See RFC 0007.
    #[serde(skip_serializing_if = "is_default")]
    pub visitor_engine: VisitorEngine,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            http: vec![(Ipv6Addr::UNSPECIFIED, 80).into()],
            https: vec![(Ipv6Addr::UNSPECIFIED, 443).into()],
            max_connections: None,
            header_seconds: 10,
            header_kib: 32,
            idle_seconds: 60,
            application_client: ApplicationClient::default(),
            visitor_engine: VisitorEngine::default(),
        }
    }
}

impl Server {
    /// Client connections in total, and also open requests in total.
    pub fn connections(&self) -> u32 {
        self.max_connections.unwrap_or(DEFAULT_CONNECTIONS)
    }

    fn numbers(&self) -> [Number; 4] {
        [
            ("max_connections", self.connections(), 1..=1_000_000),
            ("header_seconds", self.header_seconds, 1..=60),
            ("header_kib", self.header_kib, 8..=256),
            ("idle_seconds", self.idle_seconds, 1..=600),
        ]
    }

    pub(crate) fn check(&self) -> Result<(), Invalid> {
        let invalid = |key, problem| Invalid {
            key,
            message: format!("[server]: {problem}"),
        };
        for (key, addresses) in [("http", &self.http), ("https", &self.https)] {
            if !(1..=16).contains(&addresses.len()) {
                let problem = format!("{key} must list from 1 to 16 addresses.");
                return Err(invalid(Key::Server(key), problem));
            }
            for (index, address) in addresses.iter().enumerate() {
                let problem = if address.port() == 0 {
                    "choose a port between 1 and 65535.".into()
                } else if addresses[..index].contains(address) {
                    format!("the address {address} is repeated.")
                } else if key == "https" && self.http.contains(address) {
                    format!("the address {address} is also in http.")
                } else {
                    continue;
                };
                return Err(invalid(Key::Address(key, index), problem));
            }
        }
        match out_of_range(&self.numbers()) {
            Some((key, problem)) => Err(invalid(Key::Server(key), problem)),
            None => Ok(()),
        }
    }
}

/// How much and how long one request to a site may take.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Size of a request body.
    #[serde(deserialize_with = "number")]
    pub body_mib: u32,
    /// Time to connect to the application.
    #[serde(deserialize_with = "number")]
    pub connect_seconds: u32,
    /// Time to wait for the response headers after the request was sent.
    #[serde(deserialize_with = "number")]
    pub response_seconds: u32,
    /// Time without a byte in any direction while a body is open.
    #[serde(deserialize_with = "number")]
    pub stream_idle_seconds: u32,
    /// Time to wait for an application that refuses connections.
    #[serde(deserialize_with = "number")]
    pub restart_wait_seconds: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            body_mib: 64,
            connect_seconds: 5,
            response_seconds: 300,
            stream_idle_seconds: 3600,
            restart_wait_seconds: 10,
        }
    }
}

impl Limits {
    /// Size of a request body in bytes.
    pub fn body_bytes(&self) -> u64 {
        u64::from(self.body_mib) * MIB
    }

    pub(crate) fn numbers(&self) -> [Number; 5] {
        [
            ("body_mib", self.body_mib, 1..=10_240),
            ("connect_seconds", self.connect_seconds, 1..=60),
            ("response_seconds", self.response_seconds, 1..=3_600),
            ("stream_idle_seconds", self.stream_idle_seconds, 1..=86_400),
            ("restart_wait_seconds", self.restart_wait_seconds, 0..=60),
        ]
    }
}

impl Config {
    /// Make sure that `open_files` is enough for every client connection, one
    /// connection to an application for each, and a server on `cores` cores.
    ///
    /// Returns the lower number of connections if the default did not fit. A
    /// number that the file states is never changed.
    ///
    /// # Errors
    ///
    /// Returns an error if the stated number does not fit, or if there is no
    /// room for even one connection.
    pub fn fit_open_files(
        &mut self,
        open_files: u64,
        cores: usize,
    ) -> Result<Option<u32>, ConfigError> {
        let cores = u64::try_from(cores.max(LEAST_CORES)).unwrap_or(u64::MAX);
        let listeners = self.server.http.len() + self.server.https.len();
        let other = cores
            .saturating_mul(CORE_FILES)
            .saturating_add(OTHER_FILES)
            .saturating_add(u64::try_from(listeners).unwrap_or(u64::MAX));
        let wanted = self.server.connections();
        let room = open_files.saturating_sub(other) / 2;
        if u64::from(wanted) <= room {
            return Ok(None);
        }
        if self.server.max_connections.is_none() && room > 0 {
            self.server.max_connections = u32::try_from(room).ok();
            return Ok(self.server.max_connections);
        }
        let needed = (u64::from(wanted) * 2).saturating_add(other);
        let message = format!(
            "[server]: max_connections = {wanted} needs {needed} open files, and the system \
             allows {open_files}. Raise that limit (LimitNOFILE in systemd, ulimit -n in a \
             shell) or set at most {room} connections."
        );
        Err(ConfigError::new(message, None))
    }
}

/// The first number outside its range, and what to tell the operator.
pub(crate) fn out_of_range(numbers: &[Number]) -> Option<(&'static str, String)> {
    let (key, _, range) = numbers
        .iter()
        .find(|(_, value, range)| !range.contains(value))?;
    let (low, high) = (range.start(), range.end());
    Some((*key, format!("{key} must be from {low} to {high}.")))
}

/// Read any integer. One that does not fit becomes `u32::MAX`, which is
/// outside every range, so the error names the range and not a Rust type.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let value = i64::deserialize(deserializer)?;
    Ok(u32::try_from(value).unwrap_or(u32::MAX))
}

fn optional_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    number(deserializer).map(Some)
}

/// Read a port. One that does not fit becomes 0, which is refused.
pub(crate) fn port<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let value = i64::deserialize(deserializer)?;
    Ok(u16::try_from(value).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Location;

    const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";

    /// Every number of the schema with the range from RFC 0004.
    const NUMBERS: &[(&str, &str, i64, i64, i64)] = &[
        ("server", "max_connections", 1, 1_000_000, 10_000),
        ("server", "header_seconds", 1, 60, 10),
        ("server", "header_kib", 8, 256, 32),
        ("server", "idle_seconds", 1, 600, 60),
        ("limits", "body_mib", 1, 10_240, 64),
        ("limits", "connect_seconds", 1, 60, 5),
        ("limits", "response_seconds", 1, 3_600, 300),
        ("limits", "stream_idle_seconds", 1, 86_400, 3_600),
        ("limits", "restart_wait_seconds", 0, 60, 10),
    ];

    fn document(table: &str, line: &str) -> String {
        match table {
            "server" => format!("[server]\n{line}\n{SITE}"),
            _ => format!("{SITE}[sites.limits]\n{line}\n"),
        }
    }

    fn read(config: &Config, key: &str) -> i64 {
        let numbers = config.server.numbers();
        let limits = config.sites[0].limits.numbers();
        let mut all = numbers.iter().chain(&limits);
        i64::from(all.find(|(name, ..)| *name == key).unwrap().1)
    }

    #[test]
    fn numbers_have_the_defaults_and_ranges_of_the_rfc() {
        let defaults = Config::parse(SITE).unwrap();
        for &(table, key, low, high, default) in NUMBERS {
            assert_eq!(read(&defaults, key), default, "{key}");
            for value in [low, high] {
                let config = Config::parse(&document(table, &format!("{key} = {value}")));
                assert_eq!(read(&config.unwrap(), key), value, "{key}");
            }
            for value in [
                low - 1,
                high + 1,
                -1,
                i64::MIN,
                i64::from(u32::MAX) + 1 + low,
                i64::MAX,
            ] {
                let input = document(table, &format!("{key} = {value}"));
                let error = Config::parse(&input).unwrap_err();
                let range = format!("{key} must be from {low} to {high}.");
                assert!(error.message().ends_with(&range), "{error}");
                let location = Location {
                    line: if table == "server" { 2 } else { 5 },
                    column: key.len() + 4,
                };
                assert_eq!(error.location(), Some(location), "{error}");
            }
            for value in ["'5'", "1.5", "true", "99999999999999999999", "[5]"] {
                let input = document(table, &format!("{key} = {value}"));
                let error = Config::parse(&input).unwrap_err();
                assert!(error.location().is_some(), "{error}");
            }
        }
        let count = defaults.server.numbers().len() + defaults.sites[0].limits.numbers().len();
        assert_eq!(count, NUMBERS.len(), "a number is missing from the test");
    }

    #[test]
    fn limits_can_be_an_inline_table_and_belong_to_one_site() {
        let input = format!("{SITE}limits = {{ body_mib = 1 }}\n[[sites]]\nhost = 'b'\nport = 2");
        let config = Config::parse(&input).unwrap();
        assert_eq!(config.sites[0].limits.body_bytes(), 1 << 20);
        assert_eq!(config.sites[1].limits, Limits::default());
        let input = format!("{SITE}limits = {{ body_mib = 0 }}");
        let error = Config::parse(&input).unwrap_err();
        assert_eq!(
            error.to_string(),
            "line 4, column 23: Site 1: body_mib must be from 1 to 10240."
        );
    }

    #[test]
    fn keys_of_later_slices_are_errors() {
        for (table, line) in [
            ("server", "max_connections_per_ip = 200"),
            ("limits", "minimum_rate = 1"),
        ] {
            let error = Config::parse(&document(table, line)).unwrap_err();
            assert!(error.message().contains("unknown field"), "{error}");
        }
    }

    #[test]
    fn addresses_are_checked_one_by_one() {
        let config = Config::parse(SITE).unwrap();
        assert_eq!(config.server.http, ["[::]:80".parse().unwrap()]);
        assert_eq!(config.server.https, ["[::]:443".parse().unwrap()]);
        let many = |count: u16| {
            let list: Vec<_> = (1..=count).map(|port| format!("'[::]:{port}'")).collect();
            list.join(", ")
        };
        for key in ["http", "https"] {
            let indent = key.len();
            let list = |list: &str| document("server", &format!("{key} = [{list}]"));
            assert!(Config::parse(&list(&many(16))).is_ok());
            for (addresses, column, message) in [
                (String::new(), 4, "from 1 to 16"),
                (many(17), 4, "from 1 to 16"),
                ("'0.0.0.0:80', '[::]:0'".into(), 19, "1 and 65535"),
                ("'[::]:81', '[0:0::0]:81'".into(), 16, "repeated"),
                ("'example.com:80'".into(), 5, "address"),
                ("'[::]'".into(), 5, "address"),
            ] {
                let error = Config::parse(&list(&addresses)).unwrap_err();
                assert!(error.message().contains(message), "{error}");
                let column = column + indent;
                assert_eq!(error.location(), Some(Location { line: 2, column }));
            }
        }
    }

    #[test]
    fn an_address_serves_one_protocol() {
        let input = document("server", "https = ['[::]:443', '[::]:80']");
        let error = Config::parse(&input).unwrap_err();
        let expected = "line 2, column 22: [server]: the address [::]:80 is also in http.";
        assert_eq!(error.to_string(), expected);
        let other = document("server", "https = ['[::]:443', '127.0.0.1:80']");
        assert!(Config::parse(&other).is_ok());
    }

    #[test]
    fn connections_must_fit_the_open_files() {
        let stated = document("server", "max_connections = 1000");
        let many = document("server", "https = ['[::]:1', '[::]:2', '[::]:3']");
        for (input, files, cores, expected) in [
            (SITE, 20_064, 1, Ok(None)),
            (SITE, 20_063, 8, Ok(Some(9_999))),
            (&many, 20_066, 1, Ok(None)),
            (&many, 20_065, 1, Ok(Some(9_999))),
            (SITE, 256, 1, Ok(Some(96))),
            (SITE, 66, 1, Ok(Some(1))),
            (SITE, 65, 1, Err("at most 0")),
            (SITE, 0, 1, Err("at most 0")),
            (SITE, u64::MAX, usize::MAX, Err("at most 0")),
            (SITE, u64::MAX, 1, Ok(None)),
            (SITE, 20_288, 64, Ok(None)),
            (SITE, 20_287, 64, Ok(Some(9_999))),
            (&stated, 2_064, 8, Ok(None)),
            (&stated, 2_063, 8, Err("needs 2064 open files")),
            (&stated, 2_064, 9, Err("needs 2068 open files")),
            (&stated, 256, 1, Err("allows 256")),
        ] {
            let mut config = Config::parse(input).unwrap();
            let before = config.server.connections();
            match (config.fit_open_files(files, cores), expected) {
                (Ok(lowered), Ok(expected)) => {
                    assert_eq!(lowered, expected, "{files}");
                    let now = config.server.connections();
                    assert_eq!(now, expected.unwrap_or(before));
                    assert!(config.validate().is_ok());
                }
                (Err(error), Err(expected)) => {
                    assert!(error.message().contains(expected), "{error}");
                }
                (result, _) => panic!("{files}: {result:?}"),
            }
        }
    }
}
