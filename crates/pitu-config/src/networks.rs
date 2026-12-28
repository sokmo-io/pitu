//! Names for address ranges, and the proxies that a site believes.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::{Config, Field, Invalid, Key, Site};

/// A range of addresses such as `203.0.113.0/24`, or one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Network {
    /// The first address of the range, and never IPv4 in the form of IPv6.
    first: IpAddr,
    prefix: u8,
}

impl Network {
    /// Whether an address is in the range. IPv4 that arrives as `::ffff:203.0.113.7`
    /// counts as IPv4.
    pub fn contains(&self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        address.is_ipv4() == self.first.is_ipv4() && first(address, self.prefix) == self.first
    }

    /// Whether a stranger could easily be in it. Whoever is in the range of a proxy can
    /// state any address, and two halves of the internet are all of it.
    fn is_too_wide(&self) -> bool {
        match self.first {
            IpAddr::V4(_) => self.prefix < 8,
            // All private addresses of IPv6 are one range, `fc00::/7`.
            IpAddr::V6(first) => self.prefix < 16 && !(self.prefix >= 7 && first.is_unique_local()),
        }
    }
}

/// The first address of the range with this prefix that an address is in.
fn first(address: IpAddr, prefix: u8) -> IpAddr {
    let prefix = u32::from(prefix);
    match address {
        IpAddr::V4(address) => {
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            Ipv4Addr::from_bits(address.to_bits() & mask).into()
        }
        IpAddr::V6(address) => {
            let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
            Ipv6Addr::from_bits(address.to_bits() & mask).into()
        }
    }
}

/// The address that visitors are counted by. One customer has at least a /64 of IPv6, so
/// a single address there would count nobody.
pub fn counted(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        address @ IpAddr::V4(_) => address,
        address @ IpAddr::V6(_) => first(address, 64),
    }
}

/// Whether the way from this address does not cross the internet: this machine, or a
/// network at home, in an office or between the servers of a provider.
pub fn is_near(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [a, b, ..] = address.octets();
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                // Between a provider and its customers, and in private overlays.
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        }
    }
}

impl TryFrom<String> for Network {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let unreadable = || {
            format!(
                "{text:?} is not an address or a range. Write it like 203.0.113.7 or \
                 203.0.113.0/24."
            )
        };
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text.as_str(), None),
        };
        let address: IpAddr = address.parse().map_err(|_| unreadable())?;
        if address != address.to_canonical() {
            return Err(format!(
                "{text:?} is IPv4 in the form of IPv6 and would never match. Write it as IPv4."
            ));
        }
        let longest = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => longest,
            // `parse` also takes a plus sign.
            Some(digits) => Some(digits)
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|digits| digits.parse().ok())
                .filter(|prefix| *prefix <= longest)
                .ok_or_else(unreadable)?,
        };
        let network = Self {
            first: first(address, prefix),
            prefix,
        };
        if network.first != address {
            return Err(format!(
                "{text:?} is one address with the size of a range. Write {address} for the \
                 address, or {network} for the range."
            ));
        }
        Ok(network)
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.first)?;
        match (self.first, self.prefix) {
            (IpAddr::V4(_), 32) | (IpAddr::V6(_), 128) => Ok(()),
            (_, prefix) => write!(f, "/{prefix}"),
        }
    }
}

impl From<Network> for String {
    fn from(network: Network) -> Self {
        network.to_string()
    }
}

/// Who may state the address of a visitor, and where.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustedProxies {
    /// Names from `[networks]`.
    pub from: Vec<String>,
    /// The one header that counts.
    pub header: ProxyHeader,
}

/// Where a proxy states the address of the visitor.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ProxyHeader {
    /// A list. Each proxy adds whom it saw at the end.
    XForwardedFor,
    /// One address, from Cloudflare.
    CfConnectingIp,
}

impl Config {
    /// The ranges that `proxies` names.
    fn ranges<'a>(&'a self, proxies: &'a TrustedProxies) -> impl Iterator<Item = &'a Network> {
        let lists = proxies
            .from
            .iter()
            .filter_map(|name| self.networks.get(name));
        lists.flatten()
    }

    /// Whether an address belongs to one of these proxies.
    pub fn trusts(&self, proxies: &TrustedProxies, address: IpAddr) -> bool {
        self.ranges(proxies).any(|range| range.contains(address))
    }

    /// The proxies of all sites, each range once.
    pub fn proxies(&self) -> Vec<Network> {
        let sites = self.sites.iter();
        let proxies = sites.filter_map(|site| site.trusted_proxies.as_ref());
        let mut ranges: Vec<_> = proxies.flat_map(|proxies| self.ranges(proxies)).collect();
        ranges.sort_unstable();
        ranges.dedup();
        ranges.into_iter().copied().collect()
    }

    pub(crate) fn check_networks(&self) -> Result<(), Invalid> {
        match self.networks.iter().find(|(_, ranges)| ranges.is_empty()) {
            Some((name, _)) => Err(Invalid {
                key: Key::Networks(name.clone()),
                message: format!("[networks]: {name:?} is empty. Add a range or remove the name."),
            }),
            None => Ok(()),
        }
    }

    pub(crate) fn check_proxies(&self, index: usize, site: &Site) -> Result<(), Invalid> {
        let Some(proxies) = &site.trusted_proxies else {
            return Ok(());
        };
        let number = index + 1;
        let invalid = |field, problem| {
            Err(Invalid {
                key: Key::Site(index, field),
                message: format!("Site {number}: {problem}"),
            })
        };
        if proxies.from.is_empty() {
            let problem = "trusted_proxies needs at least one name in from.";
            return invalid(Field::TrustedProxies, problem.into());
        }
        for (place, name) in proxies.from.iter().enumerate() {
            let Some(ranges) = self.networks.get(name) else {
                let problem = format!("there is no list {name:?} in [networks].");
                return invalid(Field::TrustedFrom(place), problem);
            };
            if let Some(range) = ranges.iter().find(|range| range.is_too_wide()) {
                let problem = format!(
                    "{range} in {name:?} is too wide for trusted_proxies, because anybody in it \
                     could state any address. Use /8 or smaller for IPv4, and /16 or smaller for \
                     IPv6."
                );
                return invalid(Field::TrustedFrom(place), problem);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(text: &str) -> Result<Network, String> {
        Network::try_from(text.to_owned())
    }

    #[test]
    fn a_range_has_one_spelling() {
        for (text, shown) in [
            ("203.0.113.0/24", "203.0.113.0/24"),
            ("203.0.113.7", "203.0.113.7"),
            ("203.0.113.7/32", "203.0.113.7"),
            ("0.0.0.0/0", "0.0.0.0/0"),
            ("2400:CB00:0::/32", "2400:cb00::/32"),
            ("::/0", "::/0"),
            ("::1", "::1"),
            ("::1/128", "::1"),
        ] {
            assert_eq!(network(text).unwrap().to_string(), shown);
        }
        for (text, part) in [
            ("", "not an address"),
            ("example.com", "not an address"),
            ("203.0.113.0/", "not an address"),
            ("203.0.113.0/33", "not an address"),
            ("203.0.113.0/+24", "not an address"),
            ("203.0.113.0/-1", "not an address"),
            ("203.0.113.0/24/24", "not an address"),
            ("203.0.113.0/255.255.255.0", "not an address"),
            ("203.0.113", "not an address"),
            ("203.0.113.007", "not an address"),
            (" 203.0.113.7", "not an address"),
            ("[::1]", "not an address"),
            ("fe80::1%eth0", "not an address"),
            ("2001:db8::/129", "not an address"),
            (
                "203.0.113.7/24",
                "Write 203.0.113.7 for the address, or 203.0.113.0/24",
            ),
            ("2001:db8::1/64", "or 2001:db8::/64"),
            ("::ffff:203.0.113.0/120", "Write it as IPv4"),
            ("::ffff:203.0.113.7", "Write it as IPv4"),
        ] {
            let error = network(text).unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
        }
    }

    #[test]
    fn a_range_contains_its_addresses_and_no_others() {
        for (range, inside, outside) in [
            (
                "203.0.113.0/24",
                &["203.0.113.0", "203.0.113.255", "::ffff:203.0.113.9"][..],
                &["203.0.112.255", "203.0.114.0", "::cb00:7109", "::"][..],
            ),
            ("203.0.113.7", &["203.0.113.7"], &["203.0.113.6"]),
            ("0.0.0.0/0", &["0.0.0.0", "255.255.255.255"], &["::", "::1"]),
            (
                "2a06:98c0::/29",
                &["2a06:98c0::", "2a06:98c7:ffff::1"],
                &["2a06:98c8::", "2a06:98bf::", "42.6.152.192"],
            ),
            (
                "::/0",
                &["::", "ffff::"],
                &["203.0.113.7", "::ffff:203.0.113.7"],
            ),
        ] {
            let range = network(range).unwrap();
            for address in inside {
                assert!(range.contains(address.parse().unwrap()), "{address}");
            }
            for address in outside {
                assert!(!range.contains(address.parse().unwrap()), "{address}");
            }
        }
    }

    #[test]
    fn a_proxy_has_a_range_that_strangers_are_not_in() {
        for (range, wide) in [
            ("0.0.0.0/0", true),
            ("0.0.0.0/1", true),
            ("128.0.0.0/1", true),
            ("104.0.0.0/7", true),
            ("10.0.0.0/8", false),
            ("::/0", true),
            ("2000::/3", true),
            ("2a00::/15", true),
            ("2a06::/16", false),
            ("fc00::/7", false),
            ("fd00::/8", false),
            ("fc00::/6", true),
        ] {
            assert_eq!(network(range).unwrap().is_too_wide(), wide, "{range}");
        }
    }

    #[test]
    fn visitors_with_ipv6_are_counted_by_their_network() {
        for (address, expected) in [
            ("203.0.113.7", "203.0.113.7"),
            ("::ffff:203.0.113.7", "203.0.113.7"),
            ("2001:db8:1:2:3:4:5:6", "2001:db8:1:2::"),
            ("2001:db8:1:3::", "2001:db8:1:3::"),
        ] {
            let address: IpAddr = address.parse().unwrap();
            assert_eq!(counted(address).to_string(), expected);
        }
    }

    #[test]
    fn a_way_is_near_only_without_the_internet() {
        for (address, near) in [
            ("127.0.0.1", true),
            ("::ffff:127.0.0.1", true),
            ("10.9.8.7", true),
            ("172.31.0.1", true),
            ("172.32.0.1", false),
            ("192.168.1.1", true),
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("100.128.0.1", false),
            ("169.254.1.1", true),
            ("104.16.0.1", false),
            ("::1", true),
            ("fd12::1", true),
            ("fe80::1", true),
            ("2606:4700::1", false),
        ] {
            assert_eq!(is_near(address.parse().unwrap()), near, "{address}");
        }
    }

    const NETWORKS: &str =
        "[networks]\nhere = ['10.0.0.0/8', '203.0.113.7']\nwide = ['0.0.0.0/1']\n";

    fn parse(proxies: &str) -> Result<Config, String> {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        let text = format!("{NETWORKS}{site}trusted_proxies = {proxies}\n");
        Config::parse(&text).map_err(|error| error.to_string())
    }

    #[test]
    fn a_site_names_lists_that_exist() {
        let config = parse("{ from = ['here'], header = 'x-forwarded-for' }").unwrap();
        let proxies = config.sites[0].trusted_proxies.as_ref().unwrap();
        assert!(config.trusts(proxies, "10.1.2.3".parse().unwrap()));
        assert!(config.trusts(proxies, "::ffff:203.0.113.7".parse().unwrap()));
        assert!(!config.trusts(proxies, "203.0.113.8".parse().unwrap()));
        // No site believes the wide list, so it is fine, and it is not a proxy either.
        assert_eq!(config.proxies().len(), 2);

        let header = "header = 'cf-connecting-ip'";
        for (proxies, expected) in [
            (
                format!("{{ from = ['here', 'there'], {header} }}"),
                "line 7, column 37: Site 1: there is no list \"there\" in [networks].",
            ),
            (
                format!("{{ from = [], {header} }}"),
                "line 7, column 19: Site 1: trusted_proxies needs at least one name in from.",
            ),
            (
                format!("{{ from = ['wide'], {header} }}"),
                "line 7, column 29: Site 1: 0.0.0.0/1 in \"wide\" is too wide for \
                 trusted_proxies, because anybody in it could state any address. Use /8 or \
                 smaller for IPv4, and /16 or smaller for IPv6.",
            ),
        ] {
            assert_eq!(parse(&proxies).unwrap_err(), expected);
        }
        for proxies in [
            "{ from = ['here'] }",
            "{ header = 'x-forwarded-for' }",
            "{ from = ['here'], header = 'x-real-ip' }",
            "{ from = ['here'], header = 'X-Forwarded-For' }",
            "{ from = ['here'], header = ['x-forwarded-for', 'cf-connecting-ip'] }",
            "{ from = '10.0.0.0/8', header = 'x-forwarded-for' }",
            "{ from = ['here'], header = 'x-forwarded-for', hops = 1 }",
            "true",
        ] {
            assert!(
                parse(proxies).unwrap_err().starts_with("line 7, "),
                "{proxies}"
            );
        }
    }

    #[test]
    fn a_wrong_range_is_an_error_at_its_place() {
        let site = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
        for (list, column, part) in [
            ("[]", 5, "\"a\" is empty"),
            (
                "['10.0.0.0/8', '10.0.0.1/8']",
                5,
                "one address with the size of a range",
            ),
            ("['::ffff:10.0.0.0/104']", 5, "Write it as IPv4"),
            ("['everywhere']", 5, "not an address"),
            ("[1]", 6, "list of addresses or ranges in quotes"),
        ] {
            let error = Config::parse(&format!("[networks]\na = {list}\n{site}")).unwrap_err();
            let location = error.location().unwrap();
            assert_eq!((location.line, location.column), (2, column), "{error}");
            assert!(error.message().contains(part), "{error}");
        }
    }
}
