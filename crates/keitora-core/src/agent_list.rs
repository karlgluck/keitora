//! The agents a session host reports: one [`AgentInfo`] per pane that may hold an agent, with
//! the agent session recorded for it. The rex session host is its only producer.

/// The agent session recorded for a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSession {
    /// Who reported it.
    pub source: String,
    /// The agent the session belongs to (`"claude"`, `"codex"`).
    pub agent: String,
    pub kind: AgentSessionKind,
    /// The session id (for [`AgentSessionKind::Id`]) or transcript path.
    pub value: String,
}
/// What [`AgentSession::value`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSessionKind {
    Id,
    Path,
}
/// One agent as its session host reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    pub pane_id: String,
    /// The pane's terminal id; `""` when absent.
    pub terminal_id: String,
    pub agent: Option<String>,
    /// `idle | working | blocked | done | unknown`.
    pub agent_status: String,
    /// The agent is still being launched.
    pub launch_pending: bool,
    /// Whether the agent accepts input yet; `None` when the host does not say.
    pub interactive_ready: Option<bool>,
    /// The host did not read the status off the screen for this pane.
    pub screen_detection_skipped: bool,
    /// Identifies the idle transition that completed work; `None` before the first. Compare
    /// for change, never assume `+1` steps.
    pub completion_seq: Option<u64>,
    /// Bumped on each agent state change; `0` when the host counts none.
    pub state_change_seq: u64,
    /// The agent session recorded for the pane.
    pub agent_session: Option<AgentSession>,
    /// The host's revision of this entry; `0` when it keeps none.
    pub revision: u64,
    /// The name the agent was started with, when it was started by name.
    pub name: Option<String>,
    /// The pane's own folder (not the foreground program's).
    pub cwd: Option<String>,
}
