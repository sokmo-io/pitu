//! Compare two files without opening anything they name.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt::{self, Display};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;

use pitu::config::{Acme, Config, Limits, Server, Site};
use pitu::routing::{Route, Router};
use pitu::server::redirect_port;

use super::Error;

pub(super) fn show(current: &Path, next: &Path) -> Result<(), Error> {
    let mut old = Config::load(current)?;
    let mut new = Config::load(next)?;
    for config in [&mut old, &mut new] {
        for addresses in config.networks.values_mut() {
            addresses.sort_unstable();
        }
        for site in &mut config.sites {
            if let Some(proxies) = &mut site.trusted_proxies {
                proxies.from.sort_unstable();
            }
        }
    }
    let before = Router::new(&old)?;
    let after = Router::new(&new)?;
    let mut out = io::BufWriter::new(io::stdout().lock());

    let mut lines = Vec::new();
    let open = [&old.server.http[..], &old.server.https].concat();
    let refusals = [new.check_open(&open), old.check_reload(&new)];
    lines.extend(
        refusals
            .into_iter()
            .filter_map(|check| Some(check.err()?.to_string())),
    );
    if !lines.is_empty() {
        lines.push("A reload would leave all of the following changes unapplied.".into());
    }
    server(&old.server, &new.server, &mut lines);
    certificates(old.acme.as_ref(), new.acme.as_ref(), &mut lines);
    if old.networks != new.networks {
        lines.push("The address lists in [networks] changed.".into());
    }
    for line in &lines {
        writeln!(out, "{line}")?;
    }
    let changed = names(&before, &after, &mut out)?;
    let sites_changed = sites(&old, &new, &changed, &mut out)?;
    if !sites_changed && lines.is_empty() {
        writeln!(out, "No changes.")?;
    }
    out.flush()?;
    Ok(())
}

fn change(lines: &mut Vec<String>, key: &str, old: impl Display, new: impl Display) {
    lines.push(format!("{key} changes from {old} to {new}."));
}

fn server(old: &Server, new: &Server, lines: &mut Vec<String>) {
    for (scheme, before, after) in [
        ("HTTP", &old.http, &new.http),
        ("HTTPS", &old.https, &new.https),
    ] {
        for address in before.iter().filter(|a| !after.contains(a)) {
            lines.push(format!("Removed {scheme} address {address}."));
        }
        for address in after.iter().filter(|a| !before.contains(a)) {
            lines.push(format!("Added {scheme} address {address}."));
        }
    }
    // With no command line overrides the file supplies all the open ports.
    let port = |server: &Server| {
        let ports: Vec<_> = server.https.iter().map(SocketAddr::port).collect();
        redirect_port(&server.https, &ports)
    };
    if let (Some(from), Some(to)) = (port(old), port(new)) {
        if from != to {
            change(lines, "HTTPS redirect port", from, to);
        }
    }
    for ((key, from, _), (_, to, _)) in old.numbers().into_iter().zip(new.numbers()) {
        if from != to && key != "max_connections" {
            change(lines, &format!("[server] {key}"), from, to);
        }
    }
    if old.max_connections != new.max_connections {
        // Pitu lowers only the default to fit the open file limit.
        let limit = |server: &Server| match server.max_connections {
            Some(fixed) => fixed.to_string(),
            None => format!("the default (at most {})", server.connections()),
        };
        change(lines, "[server] max_connections", limit(old), limit(new));
    }
    for (key, changed) in [
        (
            "application_client",
            old.application_client != new.application_client,
        ),
        ("visitor_engine", old.visitor_engine != new.visitor_engine),
    ] {
        if changed {
            lines.push(format!("[server] {key} changed."));
        }
    }
}

// Path equality ignores a trailing slash, which can change what the system opens.
fn written(path: Option<&Path>) -> Option<&OsStr> {
    path.map(Path::as_os_str)
}

fn certificates(old: Option<&Acme>, new: Option<&Acme>, lines: &mut Vec<String>) {
    match (old, new) {
        (None, Some(_)) => lines.push("Automatic certificates enabled.".into()),
        (Some(_), None) => lines.push("Automatic certificates disabled.".into()),
        _ => {}
    }
    let defaults = Acme::default();
    let (old, new) = (old.unwrap_or(&defaults), new.unwrap_or(&defaults));
    for (key, changed) in [
        ("directory", old.directory != new.directory),
        (
            "directory_ca",
            written(old.directory_ca.as_deref()) != written(new.directory_ca.as_deref()),
        ),
        ("email", old.email != new.email),
        ("profile", old.profile != new.profile),
        (
            "storage",
            old.storage.as_os_str() != new.storage.as_os_str(),
        ),
    ] {
        if changed {
            lines.push(format!("[acme] {key} changed."));
        }
    }
}

/// A new limit or port does not change which site a name selects.
#[derive(PartialEq, Eq)]
struct Destination<'a> {
    id: Cow<'a, str>,
    redirect: Option<String>,
}

impl<'a> From<Route<'a>> for Destination<'a> {
    fn from(route: Route<'a>) -> Self {
        match route {
            Route::Proxy(site) => Self {
                id: site.id(),
                redirect: None,
            },
            Route::Redirect(site) => Self {
                id: site.id(),
                redirect: Some(site.host.to_ascii_lowercase()),
            },
        }
    }
}

impl Display for Destination<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = &self.id;
        match &self.redirect {
            Some(host) => write!(f, "redirects to {host} (site {id})"),
            None => write!(f, "serves site {id}"),
        }
    }
}

fn names<'a>(
    old: &'a Router<'_>,
    new: &'a Router<'_>,
    out: &mut impl Write,
) -> io::Result<BTreeSet<Cow<'a, str>>> {
    let names: BTreeSet<_> = old
        .config()
        .sites
        .iter()
        .chain(&new.config().sites)
        .flat_map(Site::names)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut changed = BTreeSet::new();
    for name in names {
        let from = old.resolve(&name).map(Destination::from);
        let to = new.resolve(&name).map(Destination::from);
        if from == to {
            continue;
        }
        match (&from, &to) {
            (None, Some(to)) => writeln!(out, "Added name {name}. It {to}.")?,
            (Some(from), None) => {
                writeln!(out, "Removed name {name}. In the current file it {from}.")?;
            }
            (Some(from), Some(to)) => {
                writeln!(out, "{name} now {to}. In the current file it {from}.")?;
            }
            (None, None) => continue,
        }
        changed.extend(from.into_iter().chain(to).map(|route| route.id));
    }
    Ok(changed)
}

fn by_id(config: &Config) -> BTreeMap<Cow<'_, str>, &Site> {
    config.sites.iter().map(|site| (site.id(), site)).collect()
}

fn whole_site(action: &str, site: &Site, out: &mut impl Write) -> io::Result<()> {
    let id = site.id();
    if let Some(port) = site.port {
        writeln!(out, "{action} site {id} on port {port}.")?;
    } else if let Some(php) = &site.php {
        writeln!(out, "{action} site {id} using PHP-FPM (php.socket).")?;
        if let Some(count) = php.processes {
            writeln!(out, "  php.processes = {count}")?;
        }
    }
    let defaults = Limits::default().numbers();
    for ((key, value, _), (_, default, _)) in site.limits.numbers().into_iter().zip(defaults) {
        if value != default {
            writeln!(out, "  {key} = {value}")?;
        }
    }
    for (key, set) in [
        ("public", site.public.is_some()),
        ("storage", site.storage.is_some()),
        ("trusted_proxies", site.trusted_proxies.is_some()),
    ] {
        if set {
            writeln!(out, "  {key} is set.")?;
        }
    }
    Ok(())
}

fn sites(
    old: &Config,
    new: &Config,
    changed: &BTreeSet<Cow<'_, str>>,
    out: &mut impl Write,
) -> io::Result<bool> {
    let mut before = by_id(old);
    let mut any = false;
    for (id, site) in by_id(new) {
        if let Some(previous) = before.remove(&id) {
            let details = site_changes(previous, site);
            if details.is_empty() && !changed.contains(&id) {
                continue;
            }
            writeln!(out, "Site {id} changed.")?;
            for line in details {
                writeln!(out, "  {line}")?;
            }
        } else {
            whole_site("Added", site, out)?;
        }
        any = true;
    }
    for site in before.into_values() {
        whole_site("Removed", site, out)?;
        any = true;
    }
    Ok(any)
}

fn site_changes(old: &Site, new: &Site) -> Vec<String> {
    let mut lines = Vec::new();
    if !old.host.eq_ignore_ascii_case(&new.host) {
        change(&mut lines, "Primary name", &old.host, &new.host);
    }
    match (old.port, new.port) {
        (Some(from), Some(to)) if from != to => change(&mut lines, "port", from, to),
        (Some(port), None) => lines.push(format!("PHP-FPM replaces port {port}.")),
        (None, Some(port)) => lines.push(format!("Port {port} replaces PHP-FPM.")),
        _ => {}
    }
    for ((key, from, _), (_, to, _)) in old.limits.numbers().into_iter().zip(new.limits.numbers()) {
        if from != to {
            change(&mut lines, key, from, to);
        }
    }
    let processes = |site: &Site| site.php.as_ref().and_then(|php| php.processes);
    match (processes(old), processes(new)) {
        (Some(from), Some(to)) if from != to => change(&mut lines, "php.processes", from, to),
        (Some(from), None) => lines.push(format!("Removed php.processes ({from}).")),
        (None, Some(to)) => lines.push(format!("Set php.processes to {to}.")),
        _ => {}
    }
    for (key, changed) in [
        (
            "php.socket",
            old.php.as_ref().map(|php| php.socket.as_os_str())
                != new.php.as_ref().map(|php| php.socket.as_os_str()),
        ),
        (
            "public",
            written(old.public.as_deref()) != written(new.public.as_deref()),
        ),
        (
            "storage",
            written(old.storage.as_deref()) != written(new.storage.as_deref()),
        ),
        (
            "trusted_proxies",
            old.trusted_proxies != new.trusted_proxies,
        ),
    ] {
        if changed {
            lines.push(format!("{key} changed."));
        }
    }
    lines
}
