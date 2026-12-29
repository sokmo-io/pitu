//! The separate file of expected routes for `pitu plan`.

use std::path::Path;

use serde::Serialize;
use toml::de::DeTable;

use crate::{Location, read_file, valid_id};

/// One request and the answer the operator expects.
pub struct Question {
    /// The plan checks the URL with the server's HTTP parser.
    pub url: String,
    /// Exactly one answer per request.
    pub expected: Answer,
}

/// What a route can say about a URL without calling an application.
#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The site's id.
    Site(String),
    /// The whole target URL.
    Redirect(String),
    /// Pitu refuses the request.
    Refused,
}

/// Read the questions with the same file limits as a configuration.
///
/// # Errors
///
/// Reports a bad entry by number. Parser errors can include private values, so only
/// their location belongs in the report.
pub fn load(path: &Path) -> Result<Vec<Question>, String> {
    let (_, bytes) = read_file(path).map_err(|_| "Cannot read the questions file.")?;
    let input = std::str::from_utf8(&bytes).map_err(|_| "Use UTF-8 for the questions file.")?;
    let document = DeTable::parse(input).map_err(|error| {
        let at = error.span().and_then(|span| Location::of(input, &span));
        match at {
            Some(at) => format!(
                "Check the questions file at line {}, column {}.",
                at.line, at.column
            ),
            None => "Check the TOML in the questions file.".into(),
        }
    })?;
    let table = document.get_ref();
    if table.keys().any(|key| key.get_ref().as_ref() != "question") {
        return Err("The questions file has an unknown key. Use only [[question]] entries.".into());
    }
    let entries = table
        .get("question")
        .and_then(|value| value.get_ref().as_array())
        .filter(|entries| !entries.is_empty())
        .ok_or("Add at least one [[question]] entry to the questions file.")?;
    entries
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .get_ref()
                .as_table()
                .ok_or("use a [[question]] table.")
                .and_then(question)
                .map_err(|reason| format!("In question {}, {reason}", index + 1))
        })
        .collect()
}

fn question(table: &DeTable<'_>) -> Result<Question, &'static str> {
    for key in table.keys() {
        if !matches!(
            key.get_ref().as_ref(),
            "url" | "site" | "redirect" | "refused"
        ) {
            return Err("remove the unknown key. Use url, site, redirect or refused.");
        }
    }
    let field = |key: &str| table.get(key).map(toml::Spanned::get_ref);
    let url = field("url")
        .and_then(|value| value.as_str())
        .ok_or("give the url as text.")?;
    let expected = match (field("site"), field("redirect"), field("refused")) {
        (Some(site), None, None) => {
            let id = site
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or("give a valid site id.")?;
            Answer::Site(id.into())
        }
        (None, Some(target), None) => Answer::Redirect(
            target
                .as_str()
                .ok_or("give the redirect URL as text.")?
                .into(),
        ),
        (None, None, Some(value)) if value.as_bool() == Some(true) => Answer::Refused,
        (None, None, Some(_)) => return Err("write refused = true."),
        _ => return Err("give exactly one of site, redirect or refused = true."),
    };
    Ok(Question {
        url: url.into(),
        expected,
    })
}
