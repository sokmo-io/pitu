//! What the server's resolver sees cannot prove how an issuer reaches port 80.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

use tokio::time::Instant;

use super::{Format, Kind, Level, Location, Report, server};

mod advice;

// A resolver on Linux asks again after five seconds when an answer is lost.
const WAIT: Duration = Duration::from_secs(6);
const LOOKUPS: usize = 4;
const MAX_ADDRESSES: usize = 64;

pub(super) async fn lookup(name: String) -> io::Result<Vec<IpAddr>> {
    // A search domain could turn an absent public name into a local one.
    let addresses = tokio::net::lookup_host((format!("{name}."), 0)).await?;
    collect_addresses(addresses.map(|address| address.ip()))
}

fn collect_addresses(addresses: impl Iterator<Item = IpAddr>) -> io::Result<Vec<IpAddr>> {
    let mut results = Vec::new();
    for address in addresses {
        if results.len() == MAX_ADDRESSES {
            return Err(io::Error::other("too many addresses"));
        }
        results.push(address);
    }
    Ok(results)
}

// The system resolver normally returns an error for an absent name. The standard
// library keeps the text of EAI_NONAME and EAI_NODATA but not their codes.
// Treat unfamiliar translations and all other failures as unknown.
fn negative(error: &io::Error) -> bool {
    matches!(
        error
            .to_string()
            .strip_prefix("failed to lookup address information: "),
        Some(
            "Name or service not known"
                | "No address associated with hostname"
                | "Name does not resolve"
                | "Name has no usable address"
                | "nodename nor servname provided, or not known"
        )
    )
}

#[derive(PartialEq, Eq, Hash)]
enum Finding {
    Missing,
    Different {
        remote: Vec<IpAddr>,
        unreachable: Vec<IpAddr>,
        mixed: bool,
    },
    Unknown,
    Late,
}

fn unreachable(ip: IpAddr) -> bool {
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || match ip {
            IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
        }
}

fn not_local(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AddrNotAvailable
        || error.raw_os_error() == Some(rustix::io::Errno::AFNOSUPPORT.raw_os_error())
}

fn compare(mut addresses: Vec<IpAddr>, bind: impl Fn(IpAddr) -> io::Result<()>) -> Option<Finding> {
    if addresses.is_empty() {
        return Some(Finding::Missing);
    }
    addresses.sort_unstable();
    addresses.dedup();
    let mut remote = Vec::new();
    let mut unusable = Vec::new();
    let mut local = false;
    let mut unknown = false;
    for address in addresses {
        let ip = address.to_canonical();
        // A local bind can succeed even when an issuer cannot reach this address.
        if unreachable(ip) {
            unusable.push(address);
            continue;
        }
        match bind(ip) {
            Ok(()) => local = true,
            Err(error) if not_local(&error) => remote.push(address),
            Err(_) => unknown = true,
        }
    }
    if remote.is_empty() && unusable.is_empty() {
        unknown.then_some(Finding::Unknown)
    } else {
        Some(Finding::Different {
            mixed: local && !remote.is_empty(),
            remote,
            unreachable: unusable,
        })
    }
}

pub(super) async fn check<F>(
    mut names: Vec<(&str, Location)>,
    format: Format,
    report: &mut Report,
    deadline: Instant,
    mut lookup: impl FnMut(String) -> F,
    bind: impl Fn(IpAddr) -> io::Result<()> + Copy + Send + 'static,
) where
    F: Future<Output = io::Result<Vec<IpAddr>>> + Send + 'static,
{
    let deadline = deadline.min(Instant::now() + WAIT);
    // The first examples in a summary should follow the file even when aliases precede host.
    names.sort_by_key(|(_, at)| (at.line, at.column));
    let mut names = names.into_iter();
    let mut advice = advice::Advice::default();
    let mut checks = names.by_ref().map(|(name, at)| {
        let work = lookup(name.to_owned());
        ((name, at), async move {
            work.await.map(|addresses| compare(addresses, bind))
        })
    });
    server::limited(
        &mut checks,
        |(name, at), result| {
            let finding = match result {
                Ok(None) => return,
                Ok(Some(finding)) => finding,
                Err(server::Failure::NotChecked) => Finding::Late,
                Err(server::Failure::Connection(error)) => match error.kind() {
                    io::ErrorKind::TimedOut => Finding::Late,
                    _ if negative(&error) => Finding::Missing,
                    _ => Finding::Unknown,
                },
            };
            advice.add(report, format, name, at, finding);
        },
        LOOKUPS,
        deadline,
    )
    .await;
    for (name, at) in names {
        advice.add(report, format, name, at, Finding::Late);
    }
    advice.finish(report);
}

#[cfg(test)]
mod tests;
