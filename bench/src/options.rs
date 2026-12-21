//! Command-line options shared by both prototypes.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use crate::Error;

/// Settings for one prototype process. Every option is required.
#[derive(Debug, Clone)]
pub struct Options {
    /// Site configuration in Pitu's TOML format.
    pub config: PathBuf,
    /// Directory with the certificate and key of each site.
    pub certificates: PathBuf,
    /// Address of the TLS listener.
    pub listen: SocketAddr,
    /// Unix socket for release switches.
    pub control: PathBuf,
    /// Worker threads that serve traffic.
    pub threads: usize,
    /// How long a switch waits for the old release.
    pub drain: Duration,
}

impl Options {
    /// Read `--name value` pairs.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first missing, unknown or invalid option.
    pub fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Self, Error> {
        let mut values = HashMap::new();
        let mut arguments = arguments.into_iter();
        while let Some(name) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("{name} needs a value"))?;
            values.insert(name, value);
        }
        let options = Self {
            config: take(&mut values, "--config")?,
            certificates: take(&mut values, "--certificates")?,
            listen: take(&mut values, "--listen")?,
            control: take(&mut values, "--control")?,
            threads: take(&mut values, "--threads")?,
            drain: Duration::from_millis(take(&mut values, "--drain-ms")?),
        };
        match values.into_keys().next() {
            Some(name) => Err(format!("unknown option {name}").into()),
            None => Ok(options),
        }
    }

    /// The arguments that [`Options::parse`] reads back.
    pub fn arguments(&self) -> Vec<String> {
        [
            ("--config", self.config.display().to_string()),
            ("--certificates", self.certificates.display().to_string()),
            ("--listen", self.listen.to_string()),
            ("--control", self.control.display().to_string()),
            ("--threads", self.threads.to_string()),
            ("--drain-ms", self.drain.as_millis().to_string()),
        ]
        .into_iter()
        .flat_map(|(name, value)| [name.to_owned(), value])
        .collect()
    }
}

fn take<T>(values: &mut HashMap<String, String>, name: &str) -> Result<T, Error>
where
    T: FromStr<Err: std::error::Error + Send + Sync + 'static>,
{
    let value = values
        .remove(name)
        .ok_or_else(|| format!("{name} is required"))?;
    Ok(value.parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_round_trip_and_mistakes_are_named() {
        let options = Options {
            config: "pitu.toml".into(),
            certificates: "certificates".into(),
            listen: "127.0.0.1:8443".parse().unwrap(),
            control: "control.sock".into(),
            threads: 2,
            drain: Duration::from_secs(5),
        };
        let mut arguments = options.arguments();
        let parsed = Options::parse(arguments.clone()).unwrap();
        assert_eq!(parsed.arguments(), arguments);

        arguments.extend(["--thread".into(), "2".into()]);
        let error = Options::parse(arguments.clone()).unwrap_err();
        assert_eq!(error.to_string(), "unknown option --thread");
        let error = Options::parse(arguments.drain(2..).collect::<Vec<_>>()).unwrap_err();
        assert_eq!(error.to_string(), "--config is required");
    }
}
