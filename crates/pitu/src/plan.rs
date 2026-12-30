//! Preview a configuration without opening anything it names.

mod access;
mod questions;
mod rate;
mod text;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as _;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use pitu::config::{
    Acme, ApplicationClient, Config, ConfigError, Limits, LoadError, Server, Site, VisitorEngine,
};
use pitu::routing::{Route, Router};
use pitu::server::redirect_port;
use serde::Serialize;

use super::{Error, Format};

#[derive(Clone, Copy)]
pub(super) enum Files<'a> {
    Compare { current: &'a Path, next: &'a Path },
    Questions { next: &'a Path, questions: &'a Path },
}

pub(super) fn show(files: Files<'_>, format: Format) -> Result<ExitCode, Error> {
    let (current, next) = match files {
        Files::Compare { current, next } => (current, next),
        Files::Questions { next, questions } => return questions::show(next, questions, format),
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    let old = match load(current) {
        Ok(router) => router,
        Err(error) => return file_error(format, Input::Current, error, &mut out),
    };
    let new = match load(next) {
        Ok(router) => router,
        Err(error) => return file_error(format, Input::Next, error, &mut out),
    };
    let plan = compare(&old, &new);
    match format {
        Format::Text => plan.text(&mut out)?,
        Format::Json => plan.json(&mut out)?,
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn load(path: &Path) -> Result<Router<'static>, LoadError> {
    let mut config = Config::load(path)?;
    for addresses in config.networks.values_mut() {
        addresses.sort_unstable();
    }
    for site in &mut config.sites {
        site.sort_access();
        site.paths.sort_unstable();
        site.response.immutable.sort_unstable();
        if let Some(proxies) = &mut site.trusted_proxies {
            proxies.from.sort_unstable();
        }
    }
    Router::owned(config).map_err(|error| LoadError::config(path, error))
}

#[derive(Clone, Copy)]
enum Input {
    Current,
    Next,
}

fn file_error(
    format: Format,
    file: Input,
    error: LoadError,
    out: &mut impl Write,
) -> Result<ExitCode, Error> {
    if matches!(format, Format::Text) {
        return Err(error.into());
    }
    let mut plan = Plan::default();
    let reason = Some(file_problem(&error));
    match file {
        Input::Current => plan.current_error = reason,
        Input::Next => plan.refusal_reason = reason,
    }
    plan.json(out)?;
    out.flush()?;
    Ok(ExitCode::FAILURE)
}

// Only a key that looks like a setting is safe to repeat. Anything else can be a path or a value.
fn file_problem(error: &LoadError) -> String {
    let Some(invalid) = error
        .source()
        .and_then(|cause| cause.downcast_ref::<ConfigError>())
    else {
        return "Cannot read the configuration file.".into();
    };
    if invalid.unknown_key_message().is_some() {
        return invalid.to_string();
    }
    match invalid.location() {
        Some(at) => format!(
            "The configuration is invalid at line {}, column {}.",
            at.line, at.column
        ),
        None => "The configuration is invalid.".into(),
    }
}

#[derive(Default, Serialize)]
struct Plan<'a> {
    restart_reason: Option<String>,
    refusal_reason: Option<String>,
    current_error: Option<String>,
    changes: Vec<Change<'a>>,
}

impl Plan<'_> {
    fn reloadable(&self) -> bool {
        self.current_error.is_none()
            && self.restart_reason.is_none()
            && self.refusal_reason.is_none()
    }

    fn json(&self, out: &mut impl Write) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Report<'a> {
            version: u32,
            reloadable: bool,
            restart_required: bool,
            refused: bool,
            #[serde(flatten)]
            plan: &'a Plan<'a>,
        }
        let report = Report {
            version: 1,
            reloadable: self.reloadable(),
            restart_required: self.restart_reason.is_some(),
            refused: self.refusal_reason.is_some(),
            plan: self,
        };
        serde_json::to_writer(&mut *out, &report)?;
        writeln!(out)?;
        Ok(())
    }
}

fn compare<'a>(before: &'a Router<'_>, after: &'a Router<'_>) -> Plan<'a> {
    let (old, new) = (before.config(), after.config());
    let open = [&old.server.http[..], &old.server.https].concat();
    let refusal_reason = new.check_open(&open).err().map(|e| e.to_string());
    let restart_reason = old.check_reload(new).err().map(|e| e.to_string());
    let mut changes = Vec::new();
    server(&old.server, &new.server, &mut changes);
    certificates(old.acme.as_ref(), new.acme.as_ref(), &mut changes);
    if old.networks != new.networks {
        changes.push(Change::Networks {
            before: !old.networks.is_empty(),
            after: !new.networks.is_empty(),
        });
    }
    let affected = names(before, after, &mut changes);
    sites(old, new, &affected, &mut changes);
    Plan {
        restart_reason,
        refusal_reason,
        current_error: None,
        changes,
    }
}

// Only public values belong here. Neither renderer needs a configuration.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change<'a> {
    Address {
        scheme: &'static str,
        before: Option<SocketAddr>,
        after: Option<SocketAddr>,
    },
    Server(Setting<ServerValue>),
    Acme(Setting<bool>),
    Networks {
        before: bool,
        after: bool,
    },
    Name {
        name: String,
        before: Option<Destination<'a>>,
        after: Option<Destination<'a>>,
    },
    Site {
        site: Cow<'a, str>,
        before: Option<Backend>,
        after: Option<Backend>,
        settings: Vec<SiteSetting<'a>>,
    },
}

#[derive(Serialize)]
struct Setting<T> {
    field: &'static str,
    before: T,
    after: T,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ServerValue {
    Number(u32),
    Default { default_max: u32 },
    Client(ApplicationClient),
    Engine(VisitorEngine),
}

fn server(old: &Server, new: &Server, changes: &mut Vec<Change<'_>>) {
    use ServerValue::{Client, Engine, Number};
    for (scheme, before, after) in [
        ("http", &old.http, &new.http),
        ("https", &old.https, &new.https),
    ] {
        for address in before.iter().filter(|a| !after.contains(a)) {
            changes.push(Change::Address {
                scheme,
                before: Some(*address),
                after: None,
            });
        }
        for address in after.iter().filter(|a| !before.contains(a)) {
            changes.push(Change::Address {
                scheme,
                before: None,
                after: Some(*address),
            });
        }
    }
    let mut change = |field, before, after| {
        changes.push(Change::Server(Setting {
            field,
            before,
            after,
        }));
    };
    // With no command line overrides the file supplies all the open ports.
    let port = |server: &Server| {
        let ports: Vec<_> = server.https.iter().map(SocketAddr::port).collect();
        redirect_port(&server.https, &ports)
    };
    if let (Some(from), Some(to)) = (port(old), port(new)) {
        if from != to {
            change("redirect_port", Number(from.into()), Number(to.into()));
        }
    }
    for ((key, from, _), (_, to, _)) in old.numbers().into_iter().zip(new.numbers()) {
        if from != to && key != "max_connections" {
            change(key, Number(from), Number(to));
        }
    }
    if old.max_connections != new.max_connections {
        // Pitu lowers only the default to fit the open file limit.
        let limit = |server: &Server| match server.max_connections {
            Some(fixed) => Number(fixed),
            None => ServerValue::Default {
                default_max: server.connections(),
            },
        };
        change("max_connections", limit(old), limit(new));
    }
    if old.application_client != new.application_client {
        change(
            "application_client",
            Client(old.application_client),
            Client(new.application_client),
        );
    }
    if old.visitor_engine != new.visitor_engine {
        change(
            "visitor_engine",
            Engine(old.visitor_engine),
            Engine(new.visitor_engine),
        );
    }
}

// Path equality ignores a trailing slash, which can change what the system opens.
fn written(path: Option<&Path>) -> Option<&OsStr> {
    path.map(Path::as_os_str)
}

// Compare private values here and let only their presence reach the plan.
fn presence<T: PartialEq + Copy>(
    field: &'static str,
    before: Option<T>,
    after: Option<T>,
) -> Option<Setting<bool>> {
    (before != after).then_some(Setting {
        field,
        before: before.is_some(),
        after: after.is_some(),
    })
}

fn certificates(old: Option<&Acme>, new: Option<&Acme>, changes: &mut Vec<Change<'_>>) {
    let defaults = Acme::default();
    let (from, to) = (old.unwrap_or(&defaults), new.unwrap_or(&defaults));
    let settings = [
        presence("enabled", old.map(|_| ()), new.map(|_| ())),
        presence("directory", Some(&from.directory), Some(&to.directory)),
        presence(
            "directory_ca",
            written(from.directory_ca.as_deref()),
            written(to.directory_ca.as_deref()),
        ),
        presence("email", from.email.as_ref(), to.email.as_ref()),
        presence("profile", from.profile.as_ref(), to.profile.as_ref()),
        presence(
            "storage",
            Some(from.storage.as_os_str()),
            Some(to.storage.as_os_str()),
        ),
    ];
    changes.extend(settings.into_iter().flatten().map(Change::Acme));
}

/// A new limit or port does not change which site a name selects.
#[derive(PartialEq, Eq, Serialize)]
struct Destination<'a> {
    site: Cow<'a, str>,
    redirect: Option<String>,
}

impl<'a> From<Route<'a>> for Destination<'a> {
    fn from(route: Route<'a>) -> Self {
        match route {
            Route::Proxy(site) => Self {
                site: site.id(),
                redirect: None,
            },
            Route::Redirect(site) => Self {
                site: site.id(),
                redirect: Some(site.host.to_ascii_lowercase()),
            },
        }
    }
}

fn names<'a>(
    old: &'a Router<'_>,
    new: &'a Router<'_>,
    changes: &mut Vec<Change<'a>>,
) -> BTreeSet<Cow<'a, str>> {
    let names: BTreeSet<_> = old
        .config()
        .sites
        .iter()
        .chain(&new.config().sites)
        .flat_map(Site::names)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut affected = BTreeSet::new();
    for name in names {
        let before = old.resolve(&name).map(Destination::from);
        let after = new.resolve(&name).map(Destination::from);
        if before != after {
            affected.extend(before.iter().chain(&after).map(|route| route.site.clone()));
            changes.push(Change::Name {
                name,
                before,
                after,
            });
        }
    }
    affected
}

fn by_id(config: &Config) -> BTreeMap<Cow<'_, str>, &Site> {
    config.sites.iter().map(|site| (site.id(), site)).collect()
}

#[derive(Serialize, PartialEq, Eq)]
enum Backend {
    #[serde(rename = "php-fpm")]
    Php,
    #[serde(untagged)]
    Port(u16),
}

impl From<&Site> for Backend {
    fn from(site: &Site) -> Self {
        site.port.map_or(Self::Php, Self::Port)
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum SiteSetting<'a> {
    Host(Setting<&'a str>),
    Number(Setting<Option<u32>>),
    Switch(Setting<Option<bool>>),
    Private(Setting<Option<bool>>),
}

fn sites<'a>(
    old: &'a Config,
    new: &'a Config,
    affected: &BTreeSet<Cow<'_, str>>,
    changes: &mut Vec<Change<'a>>,
) {
    let networks = access::changed_lists(old, new);
    let mut before = by_id(old);
    for (site, next) in by_id(new) {
        let previous = before.remove(&site);
        let settings = site_settings(previous, Some(next), &networks);
        let from = previous.map(Backend::from);
        let to = Some(Backend::from(next));
        if from != to || !settings.is_empty() || affected.contains(&site) {
            changes.push(Change::Site {
                site,
                before: from,
                after: to,
                settings,
            });
        }
    }
    for (site, previous) in before {
        changes.push(Change::Site {
            site,
            before: Some(Backend::from(previous)),
            after: None,
            settings: site_settings(Some(previous), None, &networks),
        });
    }
}

fn site_settings<'a>(
    old: Option<&'a Site>,
    new: Option<&'a Site>,
    networks: &BTreeSet<&str>,
) -> Vec<SiteSetting<'a>> {
    let mut settings = Vec::new();
    if let (Some(from), Some(to)) = (old, new) {
        if !from.host.eq_ignore_ascii_case(&to.host) {
            settings.push(SiteSetting::Host(Setting {
                field: "host",
                before: &from.host,
                after: &to.host,
            }));
        }
    }
    let defaults = Limits::default();
    let from = old.map_or(&defaults, |site| &site.limits);
    let to = new.map_or(&defaults, |site| &site.limits);
    for ((field, before, _), (_, after, _)) in from.numbers().into_iter().zip(to.numbers()) {
        if before != after {
            settings.push(SiteSetting::Number(Setting {
                field,
                before: old.map(|_| before),
                after: new.map(|_| after),
            }));
        }
    }
    maintenance(old, new, &mut settings);
    rate::compare(old, new, &mut settings);
    sensitive_paths(old, new, &mut settings);
    let processes = |site: &Site| site.php.as_ref().and_then(|php| php.processes);
    let before = old.and_then(processes);
    let after = new.and_then(processes);
    if before != after {
        let setting = SiteSetting::Number(Setting {
            field: "php.processes",
            before,
            after,
        });
        if old.is_some() && new.is_some() {
            settings.push(setting);
        } else {
            settings.insert(0, setting);
        }
    }
    let defaults = pitu::config::Response::default();
    let from = old.map_or(&defaults, |site| &site.response);
    let to = new.map_or(&defaults, |site| &site.response);
    response_settings(old, new, from, to, &mut settings);
    let mut private = |setting: Option<Setting<bool>>| {
        if let Some(Setting {
            field,
            before,
            after,
        }) = setting
        {
            settings.push(SiteSetting::Private(Setting {
                field,
                before: old.map(|_| before),
                after: new.map(|_| after),
            }));
        }
    };
    if let (Some(from), Some(to)) = (old, new) {
        private(presence(
            "php.socket",
            from.php.as_ref().map(|php| php.socket.as_os_str()),
            to.php.as_ref().map(|php| php.socket.as_os_str()),
        ));
    }
    private(presence(
        "public",
        written(old.and_then(|s| s.public.as_deref())),
        written(new.and_then(|s| s.public.as_deref())),
    ));
    private(presence(
        "storage",
        written(old.and_then(|s| s.storage.as_deref())),
        written(new.and_then(|s| s.storage.as_deref())),
    ));
    private(presence(
        "trusted_proxies",
        old.and_then(|s| s.trusted_proxies.as_ref()),
        new.and_then(|s| s.trusted_proxies.as_ref()),
    ));
    private(presence(
        "response.immutable",
        Some(&from.immutable).filter(|paths| !paths.is_empty()),
        Some(&to.immutable).filter(|paths| !paths.is_empty()),
    ));
    access::compare(old, new, networks, &mut private);
    private(presence(
        "paths",
        old.map(|site| &site.paths)
            .filter(|rules| !rules.is_empty()),
        new.map(|site| &site.paths)
            .filter(|rules| !rules.is_empty()),
    ));
    settings
}

fn response_settings<'a>(
    old: Option<&'a Site>,
    new: Option<&'a Site>,
    from: &pitu::config::Response,
    to: &pitu::config::Response,
    settings: &mut Vec<SiteSetting<'a>>,
) {
    if from.hsts_seconds != to.hsts_seconds {
        settings.push(SiteSetting::Number(Setting {
            field: "response.hsts_seconds",
            before: old.map(|_| from.hsts_seconds),
            after: new.map(|_| to.hsts_seconds),
        }));
    }
    if from.compress != to.compress {
        settings.push(SiteSetting::Switch(Setting {
            field: "response.compress",
            before: old.map(|_| from.compress),
            after: new.map(|_| to.compress),
        }));
    }
}

fn sensitive_paths(old: Option<&Site>, new: Option<&Site>, settings: &mut Vec<SiteSetting<'_>>) {
    let before = old.map(|site| site.sensitive_paths);
    let after = new.map(|site| site.sensitive_paths);
    if before.unwrap_or(true) != after.unwrap_or(true) {
        settings.push(SiteSetting::Switch(Setting {
            field: "sensitive_paths",
            before,
            after,
        }));
    }
}

fn maintenance(old: Option<&Site>, new: Option<&Site>, settings: &mut Vec<SiteSetting<'_>>) {
    let from = old.and_then(|s| s.maintenance.as_ref());
    let to = new.and_then(|s| s.maintenance.as_ref());
    if from.is_some() != to.is_some() {
        settings.push(SiteSetting::Switch(Setting {
            field: "maintenance",
            before: old.map(|_| from.is_some()),
            after: new.map(|_| to.is_some()),
        }));
    }
    if let (Some(a), Some(b)) = (from, to) {
        if a.retry_after_seconds != b.retry_after_seconds {
            settings.push(SiteSetting::Number(Setting {
                field: "maintenance.retry_after_seconds",
                before: Some(a.retry_after_seconds),
                after: Some(b.retry_after_seconds),
            }));
        }
        if a.page != b.page {
            settings.push(SiteSetting::Private(Setting {
                field: "maintenance.page",
                before: Some(a.page.is_some()),
                after: Some(b.page.is_some()),
            }));
        }
    }
}
