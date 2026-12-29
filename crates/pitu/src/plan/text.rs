//! The operator's view of the same changes the panel receives.

use std::fmt::{self, Display};
use std::io::{self, Write};

use super::{Backend, Change, Destination, Plan, ServerValue, Setting, SiteSetting};

impl Plan<'_> {
    pub(super) fn text(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.reloadable() {
            for reason in [&self.refusal_reason, &self.restart_reason]
                .into_iter()
                .flatten()
            {
                writeln!(out, "{reason}")?;
            }
            writeln!(
                out,
                "A reload would leave all of the following changes unapplied."
            )?;
        } else if self.changes.is_empty() {
            writeln!(out, "No changes.")?;
        }
        for change in &self.changes {
            change.text(out)?;
        }
        Ok(())
    }
}

impl Display for Destination<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = &self.site;
        match &self.redirect {
            Some(host) => write!(f, "redirects to {host} (site {id})"),
            None => write!(f, "serves site {id}"),
        }
    }
}

impl Change<'_> {
    fn text(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Address {
                scheme,
                before,
                after,
            } => {
                let scheme = scheme.to_ascii_uppercase();
                if let Some(address) = before {
                    writeln!(out, "Removed {scheme} address {address}.")?;
                }
                if let Some(address) = after {
                    writeln!(out, "Added {scheme} address {address}.")?;
                }
            }
            Self::Server(Setting {
                field,
                before,
                after,
            }) => {
                if let (Some(before), Some(after)) = (before.number(), after.number()) {
                    let label = if *field == "redirect_port" {
                        "HTTPS redirect port".to_owned()
                    } else {
                        format!("[server] {field}")
                    };
                    writeln!(out, "{label} changes from {before} to {after}.")?;
                } else {
                    writeln!(out, "[server] {field} changed.")?;
                }
            }
            Self::Acme(Setting {
                field: "enabled",
                after,
                ..
            }) => {
                let action = if *after { "enabled" } else { "disabled" };
                writeln!(out, "Automatic certificates {action}.")?;
            }
            Self::Acme(setting) => writeln!(out, "[acme] {} changed.", setting.field)?,
            Self::Networks { .. } => writeln!(out, "The address lists in [networks] changed.")?,
            Self::Name {
                name,
                before,
                after,
            } => match (before, after) {
                (None, Some(to)) => writeln!(out, "Added name {name}. It {to}.")?,
                (Some(from), None) => {
                    writeln!(out, "Removed name {name}. In the current file it {from}.")?;
                }
                (Some(from), Some(to)) => {
                    writeln!(out, "{name} now {to}. In the current file it {from}.")?;
                }
                (None, None) => {}
            },
            Self::Site {
                site,
                before,
                after,
                settings,
            } => {
                site_text(out, site, before.as_ref(), after.as_ref(), settings)?;
            }
        }
        Ok(())
    }
}

impl ServerValue {
    fn number(&self) -> Option<String> {
        match self {
            Self::Number(value) => Some(value.to_string()),
            Self::Default { default_max } => Some(format!("the default (at most {default_max})")),
            Self::Client(_) | Self::Engine(_) => None,
        }
    }
}

fn site_text(
    out: &mut impl Write,
    id: &str,
    before: Option<&Backend>,
    after: Option<&Backend>,
    settings: &[SiteSetting<'_>],
) -> io::Result<()> {
    use Backend::{Php, Port};
    let whole = match (before, after) {
        (Some(from), Some(to)) => {
            writeln!(out, "Site {id} changed.")?;
            for setting in settings {
                if let SiteSetting::Host(Setting { before, after, .. }) = setting {
                    writeln!(out, "  Primary name changes from {before} to {after}.")?;
                }
            }
            match (from, to) {
                (Port(a), Port(b)) if a != b => writeln!(out, "  port changes from {a} to {b}.")?,
                (Port(port), Php) => writeln!(out, "  PHP-FPM replaces port {port}.")?,
                (Php, Port(port)) => writeln!(out, "  Port {port} replaces PHP-FPM.")?,
                _ => {}
            }
            false
        }
        (None, Some(backend)) | (Some(backend), None) => {
            let action = if before.is_none() { "Added" } else { "Removed" };
            match backend {
                Port(port) => writeln!(out, "{action} site {id} on port {port}.")?,
                Php => writeln!(out, "{action} site {id} using PHP-FPM (php.socket).")?,
            }
            true
        }
        (None, None) => return Ok(()),
    };
    for setting in settings {
        match setting {
            SiteSetting::Host(_) => {}
            SiteSetting::Number(Setting {
                field,
                before,
                after,
            }) => match (before, after) {
                (Some(a), Some(b)) => writeln!(out, "  {field} changes from {a} to {b}.")?,
                (Some(n), None) | (None, Some(n)) if whole => writeln!(out, "  {field} = {n}")?,
                (Some(n), None) => writeln!(out, "  Removed {field} ({n}).")?,
                (None, Some(n)) => writeln!(out, "  Set {field} to {n}.")?,
                (None, None) => {}
            },
            SiteSetting::Switch(Setting {
                field,
                before,
                after,
            }) => match (before, after) {
                (Some(a), Some(b)) => writeln!(out, "  {field} changes from {a} to {b}.")?,
                (Some(n), None) | (None, Some(n)) => writeln!(out, "  {field} = {n}")?,
                (None, None) => {}
            },
            SiteSetting::Private(setting) => {
                let action = match (whole, setting.field, setting.before, setting.after) {
                    (true, _, _, _) => "is set",
                    (
                        _,
                        "access" | "paths.access" | "paths.public" | "paths.rate",
                        Some(true),
                        Some(false),
                    ) => "removed",
                    (
                        _,
                        "access" | "paths.access" | "paths.public" | "paths.rate",
                        Some(false),
                        Some(true),
                    ) => "added",
                    _ => "changed",
                };
                writeln!(out, "  {} {action}.", setting.field)?;
            }
        }
    }
    Ok(())
}
