//! Experimental prototype on Pingora.

use std::env;

use pitu_bench::options::Options;
use pitu_bench::{Error, pingora_engine};

fn main() -> Result<(), Error> {
    pingora_engine::run(&Options::parse(env::args().skip(1))?)
}
