//! Load from a second machine, started over SSH.
//!
//! The harness stays on the server, where it can start processes and read
//! their memory. It sends a [`Plan`] as arguments to `bench load` on the other
//! machine and reads the [`Report`] from its output.

use std::fmt::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::Error;
use crate::load::{Plan, Report};
use crate::machine::Usage;
use crate::process::Workspace;

/// Directory on the other machine, relative to the home directory. It holds
/// the `bench` program and receives the public certificates of each run.
pub const DIRECTORY: &str = "pitu-bench";

/// Options that keep SSH from asking questions or dropping a quiet connection.
const SSH: [&str; 4] = ["-o", "BatchMode=yes", "-o", "ServerAliveInterval=15"];

/// The machine that generates load.
#[derive(Debug, Clone)]
pub struct Remote(pub String);

impl Remote {
    /// Copy the site list and certificates. Private keys stay on the server.
    ///
    /// # Errors
    ///
    /// Returns an error if the machine is unreachable.
    pub async fn prepare(&self, workspace: &Workspace) -> Result<(), Error> {
        let mut copy = Command::new("scp");
        copy.arg("-q")
            .args(SSH)
            .arg(workspace.directory.join("pitu.toml"));
        for site in &workspace.config.sites {
            copy.arg(crate::tls::certificate_path(&workspace.directory, site));
        }
        copy.arg(format!("{}:{DIRECTORY}/", self.0));
        let status = copy.stdin(Stdio::null()).status().await?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("cannot copy certificates to the load generator: {status}").into())
        }
    }

    /// Run a program in [`DIRECTORY`] and return its output.
    ///
    /// The arguments must not need quoting, because a remote shell reads them.
    ///
    /// # Errors
    ///
    /// Returns an error if the program cannot run or fails.
    pub async fn output(&self, program: &str, arguments: &[String]) -> Result<String, Error> {
        let output = Command::new("ssh")
            .args(SSH)
            .arg(&self.0)
            .arg(format!(
                "cd {DIRECTORY} && {program} {}",
                arguments.join(" ")
            ))
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .output()
            .await?;
        if output.status.success() {
            Ok(String::from_utf8(output.stdout)?)
        } else {
            Err(format!("{program} on the load generator: {}", output.status).into())
        }
    }

    /// Run a plan on the other machine.
    ///
    /// # Errors
    ///
    /// Returns an error if the plan cannot start or its report is incomplete.
    pub async fn run(&self, plan: &Plan) -> Result<Report, Error> {
        let mut arguments = vec!["load".to_owned()];
        arguments.extend(encode_plan(plan));
        decode_report(&self.output("./bench", &arguments).await?)
    }
}

/// The arguments that [`decode_plan`] reads back.
fn encode_plan(plan: &Plan) -> Vec<String> {
    let protocol = plan.tls.as_ref().map_or("plain".into(), |tls| {
        String::from_utf8_lossy(&tls.alpn_protocols[0]).into_owned()
    });
    vec![
        plan.address.to_string(),
        protocol,
        plan.hosts.join(","),
        plan.paths.join(","),
        plan.connections.to_string(),
        plan.streams.to_string(),
        plan.rate.unwrap_or(0).to_string(),
        plan.duration.as_millis().to_string(),
        plan.fresh.to_string(),
        plan.named.to_string(),
    ]
}

/// Read the arguments of `bench load`. Certificates come from `directory`.
///
/// # Errors
///
/// Returns an error if an argument or certificate is invalid.
pub fn decode_plan(arguments: &[&str], directory: &Path) -> Result<Plan, Error> {
    let [
        address,
        protocol,
        hosts,
        paths,
        connections,
        streams,
        rate,
        milliseconds,
        fresh,
        named,
    ] = arguments
    else {
        return Err("bench load needs ten arguments".into());
    };
    let words = |list: &str| list.split(',').map(ToOwned::to_owned).collect();
    let tls = match *protocol {
        "plain" => None,
        protocol => Some(Workspace::open(directory)?.client(protocol)?),
    };
    Ok(Plan {
        address: address.parse()?,
        tls,
        hosts: words(hosts),
        paths: words(paths),
        connections: connections.parse()?,
        streams: streams.parse()?,
        rate: Some(rate.parse()?).filter(|rate| *rate > 0),
        duration: Duration::from_millis(milliseconds.parse()?),
        fresh: fresh.parse()?,
        named: named.parse()?,
    })
}

/// A report as text, one fact per line. The last line shows that it is complete.
///
/// # Errors
///
/// Returns an error if formatting fails.
pub fn encode_report(report: &Report) -> Result<String, Error> {
    let mut text = String::new();
    writeln!(text, "requests {}", report.requests)?;
    writeln!(text, "reconnects {}", report.reconnects)?;
    writeln!(text, "elapsed {}", report.elapsed.as_micros())?;
    if let Some(usage) = report.generator {
        writeln!(text, "generator {} {}", usage.busy, usage.stolen)?;
    }
    for (release, count) in &report.releases {
        writeln!(text, "release {count} {release}")?;
    }
    for (latency, count) in &report.latencies {
        writeln!(text, "latency {latency} {count}")?;
    }
    for failure in &report.failures {
        writeln!(text, "failure {}", failure.replace('\n', " "))?;
    }
    writeln!(text, "end")?;
    Ok(text)
}

fn decode_report(text: &str) -> Result<Report, Error> {
    let mut report = Report::default();
    for line in text.lines() {
        let (name, value) = line.split_once(' ').unwrap_or((line, ""));
        let pair = || value.split_once(' ').ok_or("incomplete line");
        match name {
            "requests" => report.requests = value.parse()?,
            "reconnects" => report.reconnects = value.parse()?,
            "elapsed" => report.elapsed = Duration::from_micros(value.parse()?),
            "generator" => {
                let (busy, stolen) = pair()?;
                report.generator = Some(Usage {
                    busy: busy.parse()?,
                    stolen: stolen.parse()?,
                });
            }
            "release" => {
                let (count, release) = pair()?;
                report.releases.insert(release.into(), count.parse()?);
            }
            "latency" => {
                let (latency, count) = pair()?;
                report.latencies.insert(latency.parse()?, count.parse()?);
            }
            "failure" => report.failures.push(value.into()),
            "end" => return Ok(report),
            _ => return Err(format!("unexpected line in a report: {line}").into()),
        }
    }
    Err("the report is incomplete".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_and_reports_survive_the_trip() {
        let plan = Plan {
            address: "192.0.2.1:8443".parse().unwrap(),
            tls: None,
            hosts: vec!["example.com".into(), "shop.example.com".into()],
            paths: vec!["/".into(), "/slow".into()],
            connections: 64,
            streams: 1,
            rate: Some(5_000),
            duration: Duration::from_secs(60),
            fresh: true,
            named: false,
        };
        let sent = encode_plan(&plan);
        let arguments: Vec<_> = sent.iter().map(String::as_str).collect();
        let received = decode_plan(&arguments, Path::new("unused")).unwrap();
        assert_eq!(encode_plan(&received), sent);

        let report = Report {
            requests: 4,
            failures: vec!["status 502".into()],
            reconnects: 1,
            releases: [("first".into(), 3)].into(),
            elapsed: Duration::from_secs(2),
            generator: Some(Usage {
                busy: 12.5,
                stolen: 0.5,
            }),
            latencies: [(100, 2), (900, 1)].into(),
        };
        let text = encode_report(&report).unwrap();
        let received = decode_report(&text).unwrap();
        assert_eq!(encode_report(&received).unwrap(), text);
        assert_eq!(received.latency(500), Duration::from_micros(100));
        assert_eq!(received.latency(990), Duration::from_micros(900));

        let cut = text.strip_suffix("end\n").unwrap();
        assert!(decode_report(cut).is_err());
    }
}
