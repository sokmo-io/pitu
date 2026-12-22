//! The number of files and sockets that the system lets Pitu open.

use std::io;

/// Raise the limit on open files as far as the system allows.
///
/// Returns the limit that is now in force. The configured number of
/// connections must fit in it, see `Config::fit_open_files`.
///
/// # Errors
///
/// Returns an error if the system refuses to read or change the limit.
pub fn raise() -> io::Result<u64> {
    rlimit::increase_nofile_limit(u64::MAX)
}
