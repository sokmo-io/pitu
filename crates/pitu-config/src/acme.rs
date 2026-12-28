//! Where certificates come from.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Invalid, Key};

/// The directory of Let's Encrypt.
const DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
const STORAGE: &str = "/var/lib/pitu/acme";
/// The longest address that mail servers accept.
const MAX_EMAIL: usize = 254;
const MAX_URL: usize = 2048;
const MAX_PROFILE: usize = 64;

/// Settings of the `[acme]` table. Its presence turns automatic certificates on.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Acme {
    /// Where the issuer may write about the account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The `https` address where the issuer describes itself.
    pub directory: String,
    /// A PEM file with the authority that signs the certificate of the
    /// directory itself. Only a test server needs it. The system's authorities
    /// do not count then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory_ca: Option<PathBuf>,
    /// The kind of certificate to ask for. The issuer defines the names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Folder for the account, the certificates and the state of each site.
    pub storage: PathBuf,
}

impl Default for Acme {
    fn default() -> Self {
        Self {
            email: None,
            directory: DIRECTORY.into(),
            directory_ca: None,
            profile: None,
            storage: STORAGE.into(),
        }
    }
}

impl Acme {
    pub(crate) fn uses_test_issuer(&self) -> bool {
        directory_host(&self.directory)
            .is_some_and(|host| host.eq_ignore_ascii_case("acme-staging-v02.api.letsencrypt.org"))
    }

    pub(crate) fn check(&self) -> Result<(), Invalid> {
        let problem = if self
            .email
            .as_deref()
            .is_some_and(|email| !valid_email(email))
        {
            ("email", "write one address such as admin@example.com.")
        } else if directory_host(&self.directory).is_none() {
            let problem = "directory must be an address that starts with https://, without a \
                           user name or a fragment.";
            ("directory", problem)
        } else if self.directory_ca.as_deref().is_some_and(Path::is_relative) {
            ("directory_ca", "directory_ca must be an absolute path.")
        } else if self
            .profile
            .as_deref()
            .is_some_and(|name| !valid_profile(name))
        {
            let problem = "profile must have 1 to 64 letters, digits, hyphens, dots and \
                           underscores.";
            ("profile", problem)
        } else if self.storage.is_relative() {
            ("storage", "storage must be an absolute path.")
        } else {
            return Ok(());
        };
        let (key, problem) = problem;
        Err(Invalid {
            key: Key::Acme(key),
            message: format!("[acme]: {problem}"),
        })
    }
}

/// One plain address. RFC 8555, section 7.3, forbids lists and header fields,
/// so the characters that start them in a `mailto` address are refused.
fn valid_email(email: &str) -> bool {
    let Some((user, host)) = email.split_once('@') else {
        return false;
    };
    let plain = |b: u8| b.is_ascii_graphic() && !b"@,?&%\"<>()[]:;\\#/".contains(&b);
    email.len() <= MAX_EMAIL
        && !user.is_empty()
        && user.bytes().all(plain)
        && crate::valid_host(host)
}

/// The host of a valid directory address.
fn directory_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let (host, port) = match authority.rsplit_once(':') {
        // The last colon belongs to the address in "[::1]".
        Some((_, last)) if last.ends_with(']') => (authority, None),
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let ipv6 = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'));
    let valid_host = match ipv6 {
        Some(address) => address.parse::<std::net::Ipv6Addr>().is_ok(),
        None => host.parse::<std::net::Ipv4Addr>().is_ok() || crate::valid_host(host),
    };
    let digits = |port: &str| port.bytes().all(|b| b.is_ascii_digit());
    let port =
        port.is_none_or(|port| digits(port) && port.parse::<u16>().is_ok_and(|port| port > 0));
    let plain = |b: u8| b.is_ascii_graphic() && !b"#\"<>\\^`{|}".contains(&b);
    (url.len() <= MAX_URL && valid_host && port && rest.bytes().all(plain)).then_some(host)
}

fn valid_profile(name: &str) -> bool {
    (1..=MAX_PROFILE).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

#[cfg(test)]
mod tests {
    use crate::{Config, Location};

    const SITE: &str = "\n[[sites]]\nhost = 'example.com'\nport = 8001\n";

    #[test]
    fn an_empty_table_is_enough() {
        let config = Config::parse(SITE).unwrap();
        assert_eq!(config.acme, None);
        let config = Config::parse(&format!("[acme]{SITE}")).unwrap();
        let acme = config.acme.unwrap();
        assert!(acme.directory.contains("letsencrypt.org"));
        assert_eq!(acme.storage.to_str(), Some("/var/lib/pitu/acme"));
    }

    #[test]
    fn values_are_accepted_or_refused_at_their_place() {
        for (key, good, bad) in [
            (
                "email",
                &["admin@example.com", "a.b+c@example.org"][..],
                &[
                    "",
                    "admin",
                    "@example.com",
                    "a@",
                    "a@b@c",
                    "a@example.com,b@example.com",
                    "a@example.com?subject=x",
                    "a b@example.com",
                    "a\\u000a@example.com",
                    "caf\u{e9}@example.com",
                ][..],
            ),
            (
                "directory",
                &[
                    "https://acme.example.com/directory",
                    "https://localhost:14000/dir",
                    "https://127.0.0.1:14000/dir",
                    "https://[::1]:14000/dir",
                    "https://acme.example.com",
                    "https://acme.example.com?a=b",
                ],
                &[
                    "",
                    "http://acme.example.com/directory",
                    "HTTP://acme.example.com/directory",
                    "acme.example.com",
                    "file:///etc/passwd",
                    "https://",
                    "https:///directory",
                    "https://user@acme.example.com/",
                    "https://user:word@acme.example.com/",
                    "https://acme.example.com:0/",
                    "https://acme.example.com:+1/",
                    "https://acme.example.com:70000/",
                    "https://acme.example.com:/",
                    "https://acme.example.com/#a",
                    "https://acme.example.com/a b",
                    "https://acme.example.com/a\\u000d\\u000aHost: b",
                    "https://[::1/",
                    "https://[]/",
                ],
            ),
            (
                "directory_ca",
                &["/etc/ssl/test.pem"],
                &["test.pem", "", "../test.pem"],
            ),
            (
                "profile",
                &["shortlived", "tls-server_1.0"],
                &["", "short lived", "a/b", "caf\u{e9}"],
            ),
            ("storage", &["/srv/acme"], &["acme", "", "./acme"]),
        ] {
            let parse = |value| Config::parse(&format!("[acme]\n{key} = \"{value}\"{SITE}"));
            for value in good {
                assert!(parse(value).is_ok(), "{key} = {value}");
            }
            for value in bad {
                let error = parse(value).unwrap_err();
                assert!(
                    error.message().starts_with("[acme]: "),
                    "{key} = {value}: {error}"
                );
                let column = key.len() + 4;
                assert_eq!(
                    error.location(),
                    Some(Location { line: 2, column }),
                    "{value}"
                );
            }
        }
        assert!(Config::parse(&format!("[acme]\nmail = 'a'{SITE}")).is_err());
    }
}
