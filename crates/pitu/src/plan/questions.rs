//! Ask the server's routing decision about a direct GET, without a connection.

use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::ExitCode;

use http::Uri;
use http::uri::Scheme;
use pitu::acme::Challenges;
use pitu::authority::Authority;
use pitu::certificates;
use pitu::forwarding::Peer;
use pitu::proxy::{self, Action, Https};
use pitu::routing::{Route, Router};
use pitu::server::head_limits;
use pitu::tls::Names;
use pitu_config::questions::{self, Answer, Question};
use pitu_http::Refusal;
use pitu_http::request::Reader;
use serde::Serialize;

use super::{Error, Format, file_problem, load};

#[derive(Serialize)]
struct ResultRow {
    url: String,
    expected: Answer,
    actual: Answer,
    matches: bool,
}

pub(super) fn show(next: &Path, questions: &Path, format: Format) -> Result<ExitCode, Error> {
    let (rows, error) = match check(next, questions) {
        Ok(rows) => (rows, None),
        Err(error) if matches!(format, Format::Text) => return Err(error.into()),
        Err(error) => (Vec::new(), Some(error)),
    };
    let passed = error.is_none() && rows.iter().all(|row| row.matches);
    let mut out = io::BufWriter::new(io::stdout().lock());
    match format {
        Format::Text => {
            for row in rows {
                write!(out, "{} -> {}", row.url, describe(&row.actual))?;
                if !row.matches {
                    write!(out, " (expected {})", describe(&row.expected))?;
                }
                writeln!(out)?;
            }
        }
        Format::Json => {
            #[derive(Serialize)]
            struct Report {
                version: u32,
                questions: Vec<ResultRow>,
                error: Option<String>,
            }
            let report = Report {
                version: 1,
                questions: rows,
                error,
            };
            serde_json::to_writer(&mut out, &report)?;
            writeln!(out)?;
        }
    }
    out.flush()?;
    Ok(if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn describe(answer: &Answer) -> String {
    match answer {
        Answer::Site(id) => format!("site {id}"),
        Answer::Redirect(target) => format!("redirect to {target}"),
        Answer::Refused => "refused".into(),
    }
}

fn check(next: &Path, questions: &Path) -> Result<Vec<ResultRow>, String> {
    let router = load(next).map_err(|error| file_problem(&error))?;
    let questions = questions::load(questions)?;
    let mut rows = Vec::with_capacity(questions.len());
    for (index, Question { url, expected }) in questions.into_iter().enumerate() {
        let invalid = |field| {
            format!(
                "In question {}, give {field} as an HTTP or HTTPS URL with a name and path.",
                index + 1
            )
        };
        if let Answer::Redirect(target) = &expected {
            parse(target).ok_or_else(|| invalid("redirect"))?;
        }
        let actual = answer(&router, &url).ok_or_else(|| invalid("url"))?;
        rows.push(ResultRow {
            url,
            matches: expected == actual,
            expected,
            actual,
        });
    }
    Ok(rows)
}

fn parse(url: &str) -> Option<(Uri, Authority<'_>)> {
    // Uri drops fragments and limits the whole URL. Only the path and query go on the wire.
    if url.contains(['#', '\\']) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let (host, target) = rest.split_at(rest.find('/')?);
    let authority = Authority::parse(host)?;
    let uri = Uri::builder()
        .scheme(scheme)
        .authority(host)
        .path_and_query(target)
        .build()
        .ok()?;
    if ![Scheme::HTTP, Scheme::HTTPS].contains(uri.scheme()?) {
        return None;
    }
    Some((uri, authority))
}

fn answer(router: &Router<'_>, url: &str) -> Option<Answer> {
    let (uri, authority) = parse(url)?;
    let host = uri.authority()?.as_str();
    let secure = uri.scheme() == Some(&Scheme::HTTPS);
    let target = uri.path_and_query()?.as_str();
    let head = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
    let limits = head_limits(router.server());
    let mut parts = match Reader::default().read(&mut head.as_str().into(), &limits) {
        Ok(Some(head)) => head.request.into_parts().0,
        Err(Refusal::HeadTooLarge | Refusal::TargetTooLong) => return Some(Answer::Refused),
        _ => return None,
    };
    // Model an HTTPS connection with a certificate for this name and its current owner.
    // The file alone cannot say which certificates are on disk or being renewed.
    if secure && certificates::server_name(authority.host()).is_none() {
        return Some(Answer::Refused);
    }
    let names = secure.then(|| match router.route(&authority) {
        Some(Route::Proxy(site) | Route::Redirect(site)) => {
            Names::new(&site.id(), [authority.host()])
        }
        None => Names::default(),
    });
    let peer = Peer {
        address: Ipv4Addr::new(192, 0, 2, 1).into(),
        port: authority.port().unwrap_or(if secure { 443 } else { 80 }),
        names: names.as_ref(),
    };
    let https = Https {
        port: None,
        covers: &|_| false,
        challenges: &Challenges::default(),
    };
    match proxy::decide(router, https, &mut parts, &peer).1 {
        Ok(Action::Proxy(destination)) => Some(Answer::Site(destination.site.id().into_owned())),
        Ok(Action::Redirect(_, target)) => Some(Answer::Redirect(target.to_str().ok()?.into())),
        Err(_) => Some(Answer::Refused),
        Ok(Action::Challenge(_)) => None,
    }
}
