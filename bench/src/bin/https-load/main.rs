//! The application and the clients of the HTTPS comparison. See `bench/https/README.md`.
//!
//! Everything runs on one thread and does little work for each request, so that
//! a server on one processor is busy before this program is.
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "sizes, rates and times of a benchmark are small"
)]

mod app;
mod check;
mod client;
mod h1;
mod h2;
mod hold;
mod load;
mod machine;

use std::collections::BTreeMap;
use std::env;

use pitu_bench::Error;
use tokio::runtime;
use tokio::task::LocalSet;

const USAGE: &str = "usage: https-load app <address> [<unix socket>]
       https-load load to=<address> [proto=h1|h2] [size=<KB>|<KB>close|<KB>up<KB>|<KB>chunk<KB>] [c=<connections>] [m=<requests at once>]
                       [rate=<per second>] [warm=<seconds>] [for=<seconds>] [group=<cgroup of the server>]
       https-load hold to=<address> [proto=h1|h2] [n=<connections>] [size=<KB>] [slow=1]
       https-load check to=<address> [proto=h1|h2] [c=<connections>] [m=<requests at once>] [for=<seconds>]";

/// Options of the form `name=value`.
struct Options(BTreeMap<String, String>);

impl Options {
    fn new(words: &[String]) -> Result<Self, Error> {
        let pair = |word: &String| {
            let (name, value) = word.split_once('=').ok_or(USAGE)?;
            Ok((name.to_owned(), value.to_owned()))
        };
        words.iter().map(pair).collect::<Result<_, _>>().map(Self)
    }

    fn text<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.0.get(name).map_or(default, String::as_str)
    }

    fn number(&self, name: &str, default: f64) -> Result<f64, Error> {
        let Some(text) = self.0.get(name) else {
            return Ok(default);
        };
        Ok(text.parse()?)
    }
}

fn main() -> Result<(), Error> {
    let words: Vec<String> = env::args().skip(1).collect();
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    LocalSet::new().block_on(&runtime, async {
        match words.split_first() {
            Some((word, rest)) if word == "app" => {
                app::serve(rest.first().ok_or(USAGE)?, rest.get(1)).await
            }
            Some((word, rest)) if word == "load" => load::run(&Options::new(rest)?).await,
            Some((word, rest)) if word == "check" => check::run(&Options::new(rest)?).await,
            Some((word, rest)) if word == "hold" => hold::run(&Options::new(rest)?).await,
            _ => Err(USAGE.into()),
        }
    })
}
