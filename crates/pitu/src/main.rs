//! Command-line checks for the Sokmo agent and local development.

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use pitu::config::Config;

const VERSION: &str = concat!("pitu ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Check a Pitu site configuration without starting a server.

Usage: pitu [OPTIONS]

      --check <config>  Validate a TOML file and exit
  -V, --version         Print the version (default)
  -h, --help            Show this help

Example: pitu --check examples/pitu.toml

Exit codes: 0 for success, 1 for a file or configuration error, 2 for invalid arguments.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => println!("{VERSION}"),
        [flag] if flag == "--version" || flag == "-V" => println!("{VERSION}"),
        [flag] if flag == "--help" || flag == "-h" => println!("{VERSION}\n{HELP}"),
        [flag, path] if flag == "--check" => {
            let path = Path::new(path);
            let result = fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|input| Config::parse(&input));
            match result {
                Ok(_) => println!("{}: configuration is valid", path.display()),
                Err(error) => {
                    eprintln!("{}: {error}", path.display());
                    return ExitCode::FAILURE;
                }
            }
        }
        _ => {
            eprintln!("Invalid arguments.\n\n{HELP}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
