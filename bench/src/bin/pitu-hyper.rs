//! Experimental prototype on hyper.

use std::env;

use pitu_bench::options::Options;
use pitu_bench::{Error, hyper_engine};

fn main() -> Result<(), Error> {
    hyper_engine::run(&Options::parse(env::args().skip(1))?)
}
