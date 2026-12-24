//! Hosts: the other machines whose rex server a home opens lanes on, as the app shows them.
//!
//! A host is listed by the user's own rex (`rex hosts`); the home only records which ones it
//! uses and each one's identity. A used host shows in the rail as a group of its own, keyed
//! by [`host_key`], whose lanes are terminals on that machine.
//!
//! This has been run only against a test server on the same machine, never over a network.

use serde::{Deserialize, Serialize};

use crate::{BackendError, BackendFuture, CliKind};

/// What marks a rail group as a host's and not a project's. No registry key starts with it.
pub const HOST_KEY_MARK: char = '@';

/// The rail group key of the host rex lists as `label`. A `/` would split a lane's name, so
/// it is replaced.
pub fn host_key(label: &str) -> String {
    format!("{HOST_KEY_MARK}{}", label.replace('/', "_"))
}

/// Whether `key` names a host's group ([`host_key`]) and not a project.
pub fn is_host_key(key: &str) -> bool {
    key.starts_with(HOST_KEY_MARK)
}

/// What the user is told before a host is added: adding it is the decision to let Keitora
/// run programs there.
pub const ADD_HOST_WARNING: &str =
    "Adding this host lets Keitora run programs on that machine, with everything your \
     account can do there.";

/// The one line a remote lane shows beside its name: what it is and what it cannot do.
pub const REMOTE_LANE_NOTE: &str =
    "on another machine: a terminal only. Git, the diff, tasks, hooks, resuming and pasted \
     files need the host's disk.";

/// Whether the lane `"<key>/<worktree>"` is one on another machine.
pub fn is_remote_lane(lane: &str) -> bool {
    is_host_key(lane)
}

/// What the hosts list says when rex lists none.
pub const NO_HOSTS_LISTED: &str =
    "rex lists no other machine. Hosts are added with `rex hosts add` and removed with `rex hosts remove`; Keitora never \
     adds one, and never turns on Tailscale or pairing.";

/// How a host's connection stands.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum HostLink {
    Connected,
    /// The connection dropped a moment ago and is being made again.
    Reconnecting,
    /// The host does not answer. Its lanes are still running there.
    Unreachable,
    /// Another server answers at the host's address (`found`: the identity it names, if any).
    /// Nothing is asked of it until the user accepts the change.
    IdentityChanged {
        found: Option<String>,
    },
}

impl HostLink {
    /// The state in a word or two, as the rail heading and the hosts list show it.
    pub fn label(&self) -> &'static str {
        match self {
            HostLink::Connected => "connected",
            HostLink::Reconnecting => "reconnecting",
            HostLink::Unreachable => "unreachable",
            HostLink::IdentityChanged { .. } => "identity changed",
        }
    }

    /// Whether a lane may be opened there now.
    pub fn connected(&self) -> bool {
        matches!(self, HostLink::Connected)
    }
}

/// One host of the list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HostRow {
    /// The label rex lists it under.
    pub label: String,
    /// The identity kept for it; for a host not used yet, the one rex recorded, if any.
    #[serde(default)]
    pub host_id: Option<String>,
    /// The address it is reached at; `None` when rex lists none this version connects to.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// The home uses it: it was added and may hold lanes.
    pub used: bool,
    /// It is this machine's own server.
    pub local: bool,
    /// Still in rex's host list.
    pub listed: bool,
    /// The connection's state; `None` for a host the home does not use.
    #[serde(default)]
    pub link: Option<HostLink>,
    /// How many lanes the home has on it.
    #[serde(default)]
    pub lanes: u32,
}

impl HostRow {
    /// The rail group the host's lanes show under.
    pub fn key(&self) -> String {
        host_key(&self.label)
    }
}

/// A lane just opened on a host: where the rail shows it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RemoteLane {
    /// The host's rail group ([`host_key`]).
    pub key: String,
    /// The lane's name in that group.
    pub name: String,
}

/// What a folder on a host must be to be sent: one line with something in it. It is sent as
/// it is and never looked at on this machine.
pub fn check_folder(folder: &str) -> Result<&str, BackendError> {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return Err(BackendError::Invalid("Type the folder on the host".into()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(BackendError::Invalid(
            "The folder must be one line of plain text".into(),
        ));
    }
    Ok(trimmed)
}

/// The Hosts Surface: the machines a home opens lanes on. Nothing here ever happens by
/// itself: adding a host and accepting a changed identity are the user's own actions.
pub trait Hosts: Send + Sync {
    /// This machine first, then every host rex lists, then used hosts rex no longer lists.
    fn hosts_list(&self) -> BackendFuture<Vec<HostRow>>;
    /// Starts using the host rex lists as `label`, recording the identity its server names.
    fn host_add(&self, label: &str) -> BackendFuture<HostRow>;
    /// Stops using a host. Refused while a lane on it has not ended.
    fn host_remove(&self, host_id: &str) -> BackendFuture<()>;
    /// Takes the identity now answering at a used host's address; the new identity.
    fn host_accept_identity(&self, host_id: &str) -> BackendFuture<String>;
    /// Opens a terminal in `folder` on the host and starts `cli` in it.
    fn remote_lane_create(
        &self,
        host_id: &str,
        folder: &str,
        cli: CliKind,
    ) -> BackendFuture<RemoteLane>;
}

/// A world with no hosts: the list is empty and every action is refused.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostsOff;

fn off<T: Send + 'static>() -> BackendFuture<T> {
    Box::pin(async {
        Err(BackendError::Unavailable(
            "This run opens no lanes on other machines".into(),
        ))
    })
}

impl Hosts for HostsOff {
    fn hosts_list(&self) -> BackendFuture<Vec<HostRow>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn host_add(&self, _: &str) -> BackendFuture<HostRow> {
        off()
    }
    fn host_remove(&self, _: &str) -> BackendFuture<()> {
        off()
    }
    fn host_accept_identity(&self, _: &str) -> BackendFuture<String> {
        off()
    }
    fn remote_lane_create(&self, _: &str, folder: &str, _: CliKind) -> BackendFuture<RemoteLane> {
        match check_folder(folder) {
            Ok(_) => off(),
            Err(e) => Box::pin(async { Err(e) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_key_is_never_a_project_key_and_holds_no_slash() {
        assert_eq!(host_key("host-b"), "@host-b");
        assert_eq!(host_key("lab/host-b"), "@lab_host-b");
        assert!(is_host_key(&host_key("host-b")));
        assert!(!is_host_key("proj"));
        assert!(is_remote_lane("@host-b/proj-3fa9"));
        assert!(!is_remote_lane("proj/main"));
    }

    #[test]
    fn a_folder_is_one_line_with_something_in_it() {
        assert_eq!(check_folder("  /home/me/proj ").unwrap(), "/home/me/proj");
        assert_eq!(check_folder(r"D:\repos\proj").unwrap(), r"D:\repos\proj");
        assert!(check_folder("   ").is_err());
        assert!(check_folder("a\nb").is_err());
    }

    #[test]
    fn only_a_connected_host_takes_a_lane() {
        assert!(HostLink::Connected.connected());
        for link in [
            HostLink::Reconnecting,
            HostLink::Unreachable,
            HostLink::IdentityChanged { found: None },
        ] {
            assert!(!link.connected(), "{}", link.label());
        }
    }

    #[test]
    fn a_world_without_hosts_lists_none_and_refuses_the_rest() {
        let off = HostsOff;
        assert_eq!(futures::executor::block_on(off.hosts_list()), Ok(vec![]));
        assert!(futures::executor::block_on(off.host_add("host-b")).is_err());
        assert!(futures::executor::block_on(off.host_remove("id")).is_err());
        assert!(futures::executor::block_on(off.host_accept_identity("id")).is_err());
        let made = off.remote_lane_create("id", "/home/me/proj", CliKind::Claude);
        assert!(futures::executor::block_on(made).is_err());
    }
}
