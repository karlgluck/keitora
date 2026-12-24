//! What differs between systems in a home's server, as pure rules on top of the panes'
//! own ([`crate::sessions::rules::platform`]): how its sockets are named and compared, which
//! folders it may use, its config and how long a stop may take. Every rule set builds on
//! every system, so each one's tests run everywhere; [`current`] picks the one this build
//! runs with. Operating system calls stay behind [`crate::server::ServerOps`].

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use crate::sessions::rules::platform::{MacRules, PlatformRules, WindowsRules};

pub mod mac_rules;
pub mod windows_rules;

/// What shows that a server is this home's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipProof {
    /// The marker files a server writes at its socket paths (Windows).
    Markers,
    /// The process at the other end of both sockets (Mac).
    SocketPeers,
}

/// One system's rules for a home's server.
pub trait ServerRules: PlatformRules {
    fn proof(&self) -> OwnershipProof;

    /// What a socket path is served on: a pipe name on Windows, the path itself on a Mac.
    fn endpoint(&self, socket: &Path) -> Result<String, String>;

    /// Whether two endpoints are one.
    fn same_endpoint(&self, a: &str, b: &str) -> bool;

    /// Whether a server can be served on these two sockets at all: lengths and names.
    fn check_endpoints(&self, api: &Path, client: &Path) -> Result<(), String>;

    /// The API socket of a server whose settings name none.
    fn default_api_socket(&self, home: &Path) -> PathBuf;

    /// Whether `p` can be a server's home.
    fn is_home(&self, p: &Path) -> bool;

    /// Whether a check that only ever refuses (two folders overlapping) also counts paths that
    /// differ only in case, whatever the disk does.
    fn overlap_folds_case(&self) -> bool;

    /// The server's config, rewritten on every start.
    fn server_config(&self, shell: &Path) -> String;

    /// How long `server stop` may take.
    fn stop_deadline(&self) -> Duration;

    /// How long a stop then waits for the process to end.
    fn stop_wait(&self) -> Duration;
}

/// The rules this build's server runs with: Windows rules on Windows, Unix rules on every
/// other system. Only the process entry points (the real server host and the installer's
/// stop) call it; everything else is handed its rules.
pub fn current() -> &'static dyn ServerRules {
    if cfg!(windows) {
        &WindowsRules
    } else {
        &MacRules
    }
}

/// The folder the server's own config, session files and (on Windows) sockets lie in.
pub(crate) fn app_dir(home: &Path) -> PathBuf {
    home.join("config")
        .join(crate::server::isolation::FORK_APP_DIR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::agent::Flavor;

    #[test]
    fn current_is_the_build_s_family() {
        assert_eq!(current().flavor() == Flavor::Windows, cfg!(windows));
    }
}
