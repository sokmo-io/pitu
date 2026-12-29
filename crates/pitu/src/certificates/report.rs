//! A snapshot from disk. A running server can still have an older certificate in memory.

use std::io::{self, Write};

use super::{Fault, Folder, Problem, Subject};
use crate::acme::{
    self,
    status::{Health, Saved},
};
use crate::config::Config;
use crate::dates::utc;
use crate::tls::{Certificate, Certificates, seconds_now};
use crate::x509::Facts;

impl Folder {
    /// List the certificates a fresh start would find, in configuration order.
    ///
    /// # Errors
    ///
    /// Only a failure to write the table stops the report.
    pub fn report(&self, config: &Config, mut out: impl Write) -> io::Result<()> {
        let sites = &config.sites;
        let width = sites.iter().map(|site| site.id().len()).fold(4, usize::max);
        let host = sites.iter().map(|site| site.host.len()).fold(4, usize::max);
        let mut row = |id: &str, name: &str, source: &str, end: &str, state: &str, error: &str| {
            writeln!(
                out,
                "{id:width$}  {name:host$}  {source:8}  {end:20}  {state:14}  {error}"
            )
        };
        row(
            "SITE",
            "HOST",
            "SOURCE",
            "EXPIRES (UTC)",
            "STATE",
            "LAST ERROR",
        )?;
        let now = seconds_now();
        let empty = Certificates::default();
        let mut saved = None;
        for site in sites {
            let id = site.id();
            let issuer = self.issuer(config, &id);
            let mut problems = Vec::new();
            let pair = self.site(issuer, site, &empty, true, now, &mut problems);
            let wanted = issuer.map(|_| acme::wanted(site)).unwrap_or_default();
            let (source, status) = match issuer {
                None => ("own file", Ok((Health::Valid, None))),
                Some(_) if wanted.is_empty() && pair.is_some() => {
                    ("ordered", Ok((Health::Valid, None)))
                }
                Some(_) if wanted.is_empty() => ("none", Err("no name to order")),
                Some(acme) => {
                    let saved = saved.get_or_insert_with(|| Saved::read(&acme.storage));
                    let fallback = if pair.is_some() {
                        Health::Valid
                    } else {
                        Health::Waiting
                    };
                    ("ordered", saved.for_site(&id, &wanted, fallback))
                }
            };
            let (end, state, error) = describe(pair.as_ref(), &problems, &wanted, status);
            row(&id, &site.host, source, &end, state, &error)?;
        }
        Ok(())
    }
}

fn describe(
    pair: Option<&(Certificate, Vec<Certificate>)>,
    problems: &[Problem],
    wanted: &[String],
    status: Result<(Health, Option<&str>), &str>,
) -> (String, &'static str, String) {
    let mut errors = Vec::new();
    let mut served = "valid";
    let end = pair.and_then(|(current, earlier)| {
        let all = || std::iter::once(current).chain(earlier);
        // The last status can predate a change of names or files.
        let covered = |name: &String| all().any(|cert| cert.names().allow(name));
        if !wanted.iter().all(covered) {
            served = "incomplete";
        }
        all().try_fold(u64::MAX, |end, cert| {
            let facts = Facts::read(cert.key().cert.first()?)?;
            Some(end.min(facts.until))
        })
    });
    let (mut condition, error) = match status {
        // The certificate can arrive just before the server stops.
        Ok((Health::Waiting, error)) if pair.is_some() && served == "valid" => (served, error),
        Ok((Health::Waiting, error)) => ("waiting", error),
        Ok((Health::Retrying, error)) => ("retrying", error),
        Ok((Health::Failing, error)) => ("failing", error),
        Ok((Health::Valid, error)) if pair.is_none() => ("missing", error),
        Ok((Health::Valid, error)) => (served, error),
        Err(why) if pair.is_none() => ("missing", Some(why)),
        Err(why) => ("unknown", Some(why)),
    };
    if pair.is_some() && end.is_none() {
        condition = "unknown";
        errors.push("cannot read dates");
    }
    for problem in problems {
        let (state, reason) = problem_text(problem.fault);
        if matches!(problem.subject, Subject::KeepsEarlier(..)) {
            condition = served;
            errors.push(match problem.fault {
                Fault::Expired(_) => "current file expired",
                _ => reason.unwrap_or(state),
            });
        } else {
            condition = state;
            errors.extend(reason);
        }
    }
    errors.extend(error);
    let error = if errors.is_empty() {
        "-".to_owned()
    } else {
        errors.join(", ")
    };
    (end.map_or_else(|| "-".to_owned(), utc), condition, error)
}

fn problem_text(fault: Fault) -> (&'static str, Option<&'static str>) {
    let reason = match fault {
        Fault::Expired(_) | Fault::ExpiredFile(_) => return ("expired", None),
        Fault::TooEarly => return ("not valid yet", None),
        Fault::Expiring(_) => return ("expires soon", None),
        Fault::NotCovered => return ("incomplete", Some("certificate does not cover all names")),
        Fault::Unreadable(io::ErrorKind::NotFound) => return ("missing", Some("file not found")),
        Fault::NoCertificate | Fault::KeyInChain => "invalid certificate file",
        Fault::OpenToOthers(_) => "unsafe key permissions",
        Fault::NoKey | Fault::Unusable => "invalid key",
        Fault::OtherKey => "key does not match",
        Fault::TooLarge(_) => "file too large",
        Fault::NoDates => "cannot read dates",
        Fault::Unreadable(_) | Fault::NotAFile => "cannot read file",
    };
    ("unreadable", Some(reason))
}
