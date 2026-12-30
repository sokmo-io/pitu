//! Numbers that bound what clients and applications may use.
//!
//! Each number has one entry in a `numbers` table with its range. Validation,
//! the error and its location all use that entry.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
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

/// The code that reads the requests of visitors.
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
    /// Addresses for plain HTTP. `[::]` also accepts IPv4 on most systems.
    pub http: Vec<SocketAddr>,
    /// Addresses for HTTPS. `[::]` also accepts IPv4 on most systems.
    pub https: Vec<SocketAddr>,
    /// Maximum number of client connections across all sites.
    #[serde(
        deserialize_with = "optional_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_connections: Option<u32>,
    /// Connections from one IPv4 address or one IPv6 `/64` that is not a trusted proxy.
    #[serde(deserialize_with = "number")]
    pub max_connections_per_ip: u32,
    /// Open requests of one visitor, also behind a trusted proxy.
    #[serde(deserialize_with = "number")]
    pub max_requests_per_ip: u32,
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
    /// HTTP client that sends requests to applications.
    #[serde(skip_serializing_if = "is_default")]
    pub application_client: ApplicationClient,
    /// HTTP engine that reads requests from visitors.
    #[serde(skip_serializing_if = "is_default")]
    pub visitor_engine: VisitorEngine,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            http: vec![(Ipv6Addr::UNSPECIFIED, 80).into()],
            https: vec![(Ipv6Addr::UNSPECIFIED, 443).into()],
            max_connections: None,
            max_connections_per_ip: 200,
            max_requests_per_ip: 1_000,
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

    /// Server limits by setting name, with their values and allowed ranges.
    pub fn numbers(&self) -> [Number; 6] {
        let (connections, requests) = (self.max_connections_per_ip, self.max_requests_per_ip);
        [
            ("max_connections", self.connections(), 1..=1_000_000),
            ("max_connections_per_ip", connections, 1..=1_000_000),
            ("max_requests_per_ip", requests, 1..=1_000_000),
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
            if let Some(index) = addresses.iter().position(|address| address.port() == 0) {
                let problem = "choose a port between 1 and 65535.".into();
                return Err(invalid(Key::Address(key, index), problem));
            }
        }
        match out_of_range(&self.numbers()) {
            Some((key, problem)) => Err(invalid(Key::Server(key), problem)),
            None => Ok(()),
        }
    }
}

/// The first address that cannot be opened beside those before it, and why.
pub(crate) fn conflict(http: &[SocketAddr], https: &[SocketAddr]) -> Option<(Key, String)> {
    let mut seen: Vec<(&str, SocketAddr)> = Vec::with_capacity(http.len() + https.len());
    for (key, addresses) in [("http", http), ("https", https)] {
        for (index, &address) in addresses.iter().enumerate() {
            let problem = seen.iter().find_map(|&(before, other)| {
                let (wide, narrow) = if address == other && address.port() != 0 {
                    return Some(if key == before {
                        format!("the address {address} is repeated.")
                    } else {
                        format!("the address {address} is also in http.")
                    });
                } else if takes_in(address, other) {
                    (address, other)
                } else if takes_in(other, address) {
                    (other, address)
                } else {
                    return None;
                };
                Some(format!(
                    "{wide} also receives the connections for {narrow}. Keep one of the two, or \
                     change a port."
                ))
            });
            if let Some(problem) = problem {
                return Some((Key::Address(key, index), problem));
            }
            seen.push((key, address));
        }
    }
    None
}

/// Whether a listener on `address` receives the connections to `other`. Linux then
/// refuses to open both.
pub(crate) fn takes_in(address: SocketAddr, other: SocketAddr) -> bool {
    // `[::ffff:127.0.0.1]` is 127.0.0.1 in another form. Only a link-local address is
    // another one on another interface, which is not in `ip`.
    let plain = |address: SocketAddr| match address.ip().to_canonical() {
        IpAddr::V6(ip) if ip.is_unicast_link_local() => address,
        ip => SocketAddr::from((ip, address.port())),
    };
    let (address, other) = (plain(address), plain(other));
    let all = address.ip().is_unspecified() && (address.is_ipv6() || other.is_ipv4());
    // With port 0, the system chooses a free one for each.
    address.port() != 0 && address.port() == other.port() && (all || address == other)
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

    /// Site limits by setting name, with their values and allowed ranges.
    pub fn numbers(&self) -> [Number; 5] {
        [
            ("body_mib", self.body_mib, 1..=10_240),
            ("connect_seconds", self.connect_seconds, 1..=60),
            ("response_seconds", self.response_seconds, 1..=3_600),
            ("stream_idle_seconds", self.stream_idle_seconds, 1..=86_400),
            ("restart_wait_seconds", self.restart_wait_seconds, 0..=60),
        ]
    }
}

/// How the connection limit exceeds this process's open file allowance.
pub struct FileShortage {
    /// Files needed to keep the configured or default number of connections.
    pub needed: u64,
    /// The lower default used at startup, or none if startup would fail.
    pub lowered: Option<u32>,
    room: u64,
}

impl Config {
    /// Check the same limit as [`Self::fit_open_files`] without changing the configuration.
    pub fn file_shortage(&self, open_files: u64, cores: usize) -> Option<FileShortage> {
        let cores = u64::try_from(cores.max(LEAST_CORES)).unwrap_or(u64::MAX);
        let listeners = self.server.http.len() + self.server.https.len();
        let sites = self.sites.iter();
        let folders = sites.flat_map(|site| [&site.public, &site.storage]);
        let folders = folders.flatten().count();
        // During a reload, the folders of both revisions are open. Whoever looks for a file
        // has one more folder open on the way.
        let of_folders = match u64::try_from(folders).unwrap_or(u64::MAX) {
            0 => 0,
            folders => folders.saturating_mul(2).saturating_add(cores),
        };
        let other = cores
            .saturating_mul(CORE_FILES)
            .saturating_add(OTHER_FILES)
            .saturating_add(of_folders)
            .saturating_add(self.kept_for_php().into())
            .saturating_add(u64::try_from(listeners).unwrap_or(u64::MAX));
        let wanted = self.server.connections();
        // The body for PHP stays in its file until PHP has all of it.
        let has_php = self.sites.iter().any(|site| site.php.is_some());
        let each = if has_php { 3 } else { 2 };
        let room = open_files.saturating_sub(other) / each;
        if u64::from(wanted) <= room {
            return None;
        }
        let lowered = if self.server.max_connections.is_none() && room > 0 {
            u32::try_from(room).ok()
        } else {
            None
        };
        let needed = (u64::from(wanted) * each).saturating_add(other);
        Some(FileShortage {
            needed,
            lowered,
            room,
        })
    }

    /// Make sure that `open_files` is enough for every client connection, one
    /// connection to an application for each, a file with the body of each request if a site
    /// has PHP, the connections [kept for PHP](Self::kept_for_php), and a server on `cores`
    /// cores.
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
        let Some(FileShortage {
            needed,
            lowered,
            room,
        }) = self.file_shortage(open_files, cores)
        else {
            return Ok(None);
        };
        if lowered.is_some() {
            self.server.max_connections = lowered;
            return Ok(lowered);
        }
        let wanted = self.server.connections();
        let message = format!(
            "[server]: max_connections = {wanted} needs {needed} open files, and the system \
             allows {open_files}. Raise that limit (LimitNOFILE in systemd, ulimit -n in a \
             shell) or set at most {room} connections."
        );
        Err(ConfigError::new(message, None))
    }

    /// How many connections to PHP-FPM may stay open without a visitor, beside those that
    /// [`fit_open_files`](Self::fit_open_files) counts for each client. PHP works on after a
    /// visitor left, so it is one for each process of each pool with a number of them, and one
    /// for the request that may go in front.
    pub fn kept_for_php(&self) -> u32 {
        let pools = self.sites.iter().filter_map(|site| site.php.as_ref());
        let pools: BTreeMap<_, _> = pools.map(|php| (&php.socket, php.processes)).collect();
        let processes = pools.into_values().flatten();
        processes.fold(0, |all, processes| {
            all.saturating_add(processes).saturating_add(1)
        })
    }
}

/// The editor and a message about a value that is not a number need the range alone.
pub(crate) fn number_range(key: &str) -> Option<RangeInclusive<u32>> {
    match key {
        "port" => Some(1..=u32::from(u16::MAX)),
        "requests" => Some(crate::Rate::REQUESTS),
        "per_seconds" => Some(crate::Rate::PER_SECONDS),
        "burst" => Some(crate::Rate::BURST),
        "retry_after_seconds" => Some(crate::Maintenance::RETRY),
        "hsts_seconds" => Some(crate::Response::HSTS_RANGE),
        "processes" => Some(1..=crate::MOST_PROCESSES),
        _ => Server::default()
            .numbers()
            .into_iter()
            .chain(Limits::default().numbers())
            .find(|(name, ..)| *name == key)
            .map(|(_, _, range)| range),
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
pub(crate) fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let value = i64::deserialize(deserializer)?;
    Ok(u32::try_from(value).unwrap_or(u32::MAX))
}

pub(crate) fn optional_number<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    number(deserializer).map(Some)
}

/// Read a port. One that does not fit becomes 0, which is refused.
pub(crate) fn port<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u16>, D::Error> {
    struct Port;

    impl serde::de::Visitor<'_> for Port {
        type Value = u16;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a port number between 1 and 65535")
        }

        fn visit_i64<E>(self, value: i64) -> Result<u16, E> {
            Ok(u16::try_from(value).unwrap_or(0))
        }

        fn visit_u64<E>(self, value: u64) -> Result<u16, E> {
            Ok(u16::try_from(value).unwrap_or(0))
        }

        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<u16, E> {
            Err(E::custom(
                "write a port from 1 to 65535 without quotes, for example port = 8001.",
            ))
        }
    }

    deserializer.deserialize_i64(Port).map(Some)
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::{TcpListener, TcpStream};

    use super::*;
    use crate::Location;

    const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";

    /// Every number of the schema with the range from RFC 0004.
    const NUMBERS: &[(&str, &str, i64, i64, i64)] = &[
        ("server", "max_connections", 1, 1_000_000, 10_000),
        ("server", "max_connections_per_ip", 1, 1_000_000, 200),
        ("server", "max_requests_per_ip", 1, 1_000_000, 1_000),
        ("server", "header_seconds", 1, 60, 10),
        ("server", "header_kib", 8, 256, 32),
        ("server", "idle_seconds", 1, 600, 60),
        ("limits", "body_mib", 1, 10_240, 64),
        ("limits", "connect_seconds", 1, 60, 5),
        ("limits", "response_seconds", 1, 3_600, 300),
        ("limits", "stream_idle_seconds", 1, 86_400, 3_600),
        ("limits", "restart_wait_seconds", 0, 60, 10),
    ];

    #[test]
    fn a_port_can_come_as_an_unsigned_number_too() {
        use serde::de::value::{Error, U64Deserializer};
        for (value, expected) in [(8001, 8001), (65_536, 0), (u64::MAX, 0)] {
            let read = port(U64Deserializer::<Error>::new(value));
            assert_eq!(read, Ok(Some(expected)));
        }
    }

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
            for value in [
                "'5'",
                "1.5",
                "true",
                "99999999999999999999",
                "[5]",
                "'many'",
            ] {
                let input = document(table, &format!("{key} = {value}"));
                let error = Config::parse(&input).unwrap_err();
                assert!(error.location().is_some(), "{error}");
                let section = if table == "server" {
                    "[server]"
                } else {
                    "[sites.limits]"
                };
                assert_eq!(
                    error.message(),
                    format!(
                        "{section}: write {key} as a whole number from {low} to {high}, without quotes."
                    )
                );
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
            ("server", "max_handshakes = 200"),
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
        let error = Config::parse(&other).unwrap_err();
        let expected = "line 2, column 22: [server]: [::]:80 also receives the connections for \
                        127.0.0.1:80. Keep one of the two, or change a port.";
        assert_eq!(error.to_string(), expected);
    }

    /// Two addresses with the same port, and whether one of them takes in the other.
    const PAIRS: &[(&str, &str, bool)] = &[
        ("127.0.0.1", "127.0.0.2", false),
        ("127.0.0.1", "[::1]", false),
        ("0.0.0.0", "[::1]", false),
        ("[fe80::1%1]", "[fe80::1%2]", false),
        ("0.0.0.0", "127.0.0.1", true),
        ("[::]", "127.0.0.1", true),
        ("[::]", "[::1]", true),
        ("[::]", "0.0.0.0", true),
        // Only a link-local address is another one on another interface.
        ("[::1]", "[::1%1]", true),
        ("[::%1]", "[::1]", true),
        // An IPv4 address in the form of IPv6 is still that address.
        ("[::ffff:127.0.0.1]", "127.0.0.1", true),
        ("[::ffff:127.0.0.1]", "127.0.0.2", false),
        ("[::ffff:0.0.0.0]", "127.0.0.1", true),
        ("[::ffff:0.0.0.0]", "[::1]", false),
        ("0.0.0.0", "[::ffff:127.0.0.1]", true),
    ];

    #[test]
    fn an_address_that_another_one_takes_in_is_refused() {
        for &(one, other, overlaps) in PAIRS {
            for (one, other) in [(one, other), (other, one)] {
                for (input, line) in [
                    (format!("http = ['{one}:8080', '{other}:8080']"), 2),
                    (
                        format!("http = ['{one}:8080']\nhttps = ['{other}:8080']"),
                        3,
                    ),
                ] {
                    let config = Config::parse(&document("server", &input));
                    assert_eq!(config.is_err(), overlaps, "{input}");
                    let Err(error) = config else { continue };
                    assert_eq!(error.location().unwrap().line, line, "{error}");
                    assert!(error.message().contains("also receives"), "{error}");
                    assert!(error.message().contains(":8080 "), "{error}");
                    assert!(error.message().contains(":8080."), "{error}");
                }
                let input = format!("http = ['{one}:8080', '{other}:8081']");
                assert!(Config::parse(&document("server", &input)).is_ok());
            }
        }
        // Here the other address is the default, so its table is the place.
        let error = Config::parse(&document("server", "http = ['0.0.0.0:443']")).unwrap_err();
        assert_eq!(error.location().unwrap().line, 1, "{error}");
        assert!(error.message().contains("[::]:443 also"), "{error}");
    }

    /// The system decides what overlaps, so ask it. A Mac opens some of the refused
    /// pairs too. Linux opens none, unless it keeps IPv4 away from `[::]`.
    #[test]
    fn what_is_accepted_can_be_opened() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let open = |ip: &str| TcpListener::bind(format!("{ip}:{port}"));
        let both = open("[::]").is_ok_and(|_all| TcpStream::connect(("127.0.0.1", port)).is_ok());
        let mixed = |one: &str, other: &str| one == "[::]" && !other.starts_with('[');
        let mut tried = 0;
        for &(one, other, overlaps) in PAIRS {
            // Not every machine has every address.
            if open(one).is_err() || open(other).is_err() {
                continue;
            }
            tried += 1;
            for (one, other) in [(one, other), (other, one)] {
                let _first = open(one).unwrap();
                let second = open(other);
                if !overlaps {
                    assert!(second.is_ok(), "{one} and {other}: {second:?}");
                } else if cfg!(target_os = "linux")
                    && (both || !mixed(one, other) && !mixed(other, one))
                {
                    let kind = second.map_err(|error| error.kind()).unwrap_err();
                    assert_eq!(kind, ErrorKind::AddrInUse, "{one} and {other}");
                }
            }
        }
        assert!(tried > 0);
        println!("{tried} of {} pairs", PAIRS.len());
    }

    #[test]
    fn connections_must_fit_the_open_files() {
        let stated = document("server", "max_connections = 1000");
        let many = document("server", "https = ['[::]:1', '[::]:2', '[::]:3']");
        // Two folders, which a reload opens again, and one on the way to a file for each core.
        let folders = format!("{SITE}public = '/a'\nstorage = '/b'\n");
        let php = "[[sites]]\nhost = 'shop.example.com'\npublic = '/a'\n\
                   php = { socket = '/run/a.sock' }\n";
        let stated_php = format!("[server]\nmax_connections = 1000\n{php}{SITE}");
        let numbered =
            |processes: u32| php.replace("a.sock'", &format!("a.sock', processes = {processes}"));
        let second = numbered(8).replace("shop.", "blog.");
        let third = numbered(6)
            .replace("shop.", "new.")
            .replace("a.sock", "b.sock");
        let without = php.replace("shop.", "old.").replace("a.sock", "c.sock");
        let pools = [numbered(8), second, third, without].concat();
        let stated_pools = format!("[server]\nmax_connections = 1000\n{pools}");
        let largest = numbered(1_000);
        for (input, files, cores, expected) in [
            (&*folders, 20_076, 1, Ok(None)),
            (&folders, 20_075, 1, Ok(Some(9_999))),
            (&folders, 20_076, 9, Ok(Some(9_997))),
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
            // The visitor, the file with a large body, and PHP-FPM.
            (php, 30_074, 1, Ok(None)),
            (php, 30_073, 1, Ok(Some(9_999))),
            (php, 256, 1, Ok(Some(60))),
            (&stated_php, 3_074, 1, Ok(None)),
            (&stated_php, 3_073, 1, Err("needs 3074 open files")),
            // PHP can be busy with these for nobody. Two sites share the first pool.
            (&pools, 30_096, 1, Ok(None)),
            (&pools, 30_095, 1, Ok(Some(9_999))),
            (&pools, 256, 1, Ok(Some(53))),
            (&stated_pools, 3_096, 1, Ok(None)),
            (&stated_pools, 3_095, 1, Err("needs 3096 open files")),
            (&largest, 1_077, 1, Err("at most 0")),
            (&largest, 1_078, 1, Ok(Some(1))),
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
