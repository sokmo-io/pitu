//! Release switches over a Unix socket.
//!
//! The protocol is one line each way, enough for the experiment:
//! `switch example.com 8101` answers `switched 0`, `rejected <reason>` or
//! `rolled-back 0 <reason>`. The number counts requests that still use the
//! release that was replaced.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::app::App;
use crate::releases::Outcome;

const MAX_LINE: u64 = 1024;

/// Accept switch requests until the process ends.
///
/// # Errors
///
/// Returns an error if the socket cannot be created.
pub async fn serve(app: Arc<App>) -> io::Result<()> {
    let listener = UnixListener::bind(&app.control)?;
    fs::set_permissions(&app.control, Permissions::from_mode(0o600))?;
    loop {
        let (stream, _) = listener.accept().await?;
        let app = Arc::clone(&app);
        tokio::spawn(async move {
            if let Err(error) = answer(stream, &app).await {
                eprintln!("control connection failed: {error}");
            }
        });
    }
}

async fn answer(stream: UnixStream, app: &App) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    BufReader::new(reader.take(MAX_LINE))
        .read_line(&mut line)
        .await?;
    if line.is_empty() {
        // The client only checked that the socket answers.
        return Ok(());
    }
    let words: Vec<_> = line.split_whitespace().collect();
    let outcome = match words.as_slice() {
        ["switch", host, port] => match port.parse() {
            Ok(port) => app.switch(host, port).await,
            Err(_) => Outcome::Rejected(format!("{port} is not a port")),
        },
        _ => Outcome::Rejected("expected: switch <host> <port>".into()),
    };
    let reply = match outcome {
        Outcome::Switched { outstanding } => format!("switched {outstanding}\n"),
        Outcome::Rejected(reason) => format!("rejected {reason}\n"),
        Outcome::RolledBack {
            outstanding,
            reason,
        } => format!("rolled-back {outstanding} {reason}\n"),
    };
    writer.write_all(reply.as_bytes()).await
}

/// Ask a prototype to switch and return its answer.
///
/// # Errors
///
/// Returns an error if the socket is unavailable.
pub async fn switch(socket: &Path, host: &str, port: u16) -> io::Result<String> {
    let mut stream = UnixStream::connect(socket).await?;
    stream
        .write_all(format!("switch {host} {port}\n").as_bytes())
        .await?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await?;
    Ok(reply.trim_end().to_owned())
}
