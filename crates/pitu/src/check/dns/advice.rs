//! Keep the location of every name in JSON, even when the text shares one line.

use std::collections::HashMap;

use super::{Finding, Format, IpAddr, Kind, Level, Location, Report};

const EXAMPLES: usize = 5;

struct Group<'a> {
    at: Location,
    count: usize,
    names: Vec<&'a str>,
}

#[derive(Default)]
pub(super) struct Advice<'a> {
    groups: HashMap<Finding, Group<'a>>,
}

impl<'a> Advice<'a> {
    pub(super) fn add(
        &mut self,
        report: &mut Report,
        format: Format,
        name: &'a str,
        at: Location,
        finding: Finding,
    ) {
        if matches!(format, Format::Json) || matches!(finding, Finding::Missing | Finding::Unknown)
        {
            advise(report, name, at, finding);
            return;
        }
        let group = self.groups.entry(finding).or_insert_with(|| Group {
            at,
            count: 0,
            names: Vec::new(),
        });
        group.count += 1;
        if group.names.len() < EXAMPLES {
            group.names.push(name);
        }
    }

    pub(super) fn finish(self, report: &mut Report) {
        for (finding, group) in self.groups {
            let mut names = group.names.join(", ");
            if group.count > 1 {
                if group.count > EXAMPLES {
                    names.push_str(", …");
                }
                names = format!("{} names ({names})", group.count);
            }
            advise(report, &names, group.at, finding);
        }
    }
}

fn list(addresses: &[IpAddr]) -> String {
    addresses
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn different(name: &str, remote: &[IpAddr], unreachable: &[IpAddr], mixed: bool) -> String {
    let mut message = format!("DNS for {name} includes ");
    if !remote.is_empty() {
        message.push_str(&list(remote));
        message.push_str(if remote.len() == 1 {
            ", which is not on this server."
        } else {
            ", which are not on this server."
        });
        if mixed {
            message.push_str(
                " Another address is on this server. Remove any old records pointing elsewhere.",
            );
        } else if unreachable.is_empty() {
            message.push_str(
                " This is normal behind NAT or a CDN. Check that requests to port 80 reach Pitu.",
            );
        }
    }
    if !unreachable.is_empty() {
        if !remote.is_empty() {
            message.push_str(" DNS also includes ");
        }
        message.push_str(&list(unreachable));
        message.push_str(". A public issuer cannot reach ");
        message.push_str(if unreachable.len() == 1 {
            "this address."
        } else {
            "these addresses."
        });
        message.push_str(" Correct the public DNS records.");
    }
    message
}

fn advise(report: &mut Report, name: &str, at: Location, finding: Finding) {
    let (kind, message) = match finding {
        Finding::Missing => (
            Kind::DnsMissing,
            format!(
                "The resolver found no A or AAAA record for {name}. \
                 Check the spelling and publish an address so the issuer can reach port 80."
            ),
        ),
        Finding::Different {
            remote,
            unreachable,
            mixed,
        } => (
            Kind::DnsAddress,
            different(name, &remote, &unreachable, mixed),
        ),
        Finding::Unknown => (
            Kind::DnsUnknown,
            format!(
                "Pitu could not verify the DNS addresses for {name}. \
                 Check the server's resolver and local addresses, then try again."
            ),
        ),
        Finding::Late => (
            Kind::DnsUnknown,
            format!("DNS for {name} was not checked in time. Run the check again."),
        ),
    };
    report.add(kind, Level::Advice, Some(at), message);
}
