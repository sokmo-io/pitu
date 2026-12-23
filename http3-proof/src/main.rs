//! Serves HTTP/3 with the sites and certificates of a Pitu configuration.
//!
//! ```text
//! pitu-http3-proof pitu.toml certificates [::]:8443 [cores]
//! ```

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use pitu::certificates::Folder;
use pitu::config::Config;
use pitu::live::Live;
use pitu_http3_proof::{MOST_UNPROVEN, Server, Settings};

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let mut next = |name| arguments.next().ok_or(format!("{name} is missing"));
    let config = Config::load(&PathBuf::from(next("the configuration")?))?;
    let folder = Folder::new(next("the folder with certificates")?.into())?;
    let address = next("the address")?.parse()?;
    let cores = next("").map_or(Ok(2), |cores| cores.parse())?;
    let (live, problems) = Live::with_certificates(config, folder)?;
    for problem in problems {
        eprintln!("{problem}");
    }
    let settings = Settings {
        cores,
        most_unproven: MOST_UNPROVEN,
    };
    let server = Server::start(address, &Arc::new(live), settings)?;
    eprintln!("listening on {}", server.address());
    server.wait();
    Ok(())
}
