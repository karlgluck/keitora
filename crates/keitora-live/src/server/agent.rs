//! What the home's server holds of the user's own agent CLIs, over the rules in
//! [`crate::sessions::rules::agent`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub use crate::sessions::rules::agent::*;

use crate::server::lifecycle::{refused, ServerError};

/// What a home needs to run the user's own agent CLI, for its vetting: the folders no live
/// agent may run from, and the server's own `PATH`, which an agent pane's `PATH` extends.
/// With it, an agent update pane may open in the user's home (`update_home`).
#[derive(Debug, Clone)]
pub struct LiveAgents {
    /// Whose rules an agent's path is vetted by: the home's.
    pub(crate) flavor: Flavor,
    pub(crate) forbidden: Vec<PathBuf>,
    /// The server's own `PATH`, as the process has it (UTF-8 or not).
    pub(crate) server_path: Option<OsString>,
    /// The user's home, the one folder outside the lanes a pane may open in: a plain shell
    /// for an agent CLI's update ([`crate::server::Server::create`]).
    pub(crate) update_home: Option<PathBuf>,
}

impl LiveAgents {
    /// The folders a live agent may not lie in.
    pub fn forbidden(&self) -> &[PathBuf] {
        &self.forbidden
    }
}

/// Check a live lane's agent path: [`vet_live_agent`] for `claude`, `codex` or `agy`
/// ([`LIVE_AGENT_STEMS`]) outside every folder `agents` forbids ([`live_agent_forbidden`]).
pub fn check_live_agent_path<'a>(
    agents: &LiveAgents,
    exe: &'a Path,
) -> Result<LiveAgentPath<'a>, ServerError> {
    vet_live_agent(agents.flavor, &LIVE_AGENT_STEMS, exe, &agents.forbidden)
        .map_err(|why| refused(format!("the agent {why}")))
}
