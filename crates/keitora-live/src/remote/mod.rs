//! Lanes on other machines: a terminal in a folder on a host's rex server, with an agent in
//! it.
//!
//! A host is a rex server on another machine. Rex keeps the list of hosts; a home keeps which
//! of them it uses and the `host_id` each named when it was added ([`store`]). Every
//! connection to a host asks the server who it is before anything else, and one that names
//! another id is not talked to until the user accepts the change.
//!
//! A remote lane is a terminal only. Whatever needs the host's disk (its worktrees, git, a
//! diff, hooks, the task store, a resume through transcripts, a pasted image) is not
//! available on it ([`Feature`]). What a host sends (a folder, a status, a label) is data:
//! it is shown and compared, and never becomes part of a command run on this machine or the
//! name of a file written here.
//!
//! [`RemoteHosts`] is what an interface calls. [`HostRouter`] puts the hosts and this
//! machine's own session host behind the session seams, a pane's address naming its host.

pub mod store;
pub mod surface;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use keitora_core::agent_list::AgentInfo;
use keitora_rex::{ControlError, Endpoint, RexClient};
use keitora_tasks::CliKind;
use keitora_term::stream::{Link, LinkError, PaneId, Size, StreamPort};
use serde_json::{json, Value};

use crate::rex_host::{home_tag, RexHost};
use crate::sessions::host::{AgentArgs, HostStatus};
use crate::sessions::pane_io::{PaneKey, PaneProcesses, ProcessImage};
use crate::sessions::rules::platform::PlatformRules;
use crate::sessions::{HostError, HostPane, HostParts, PaneIo, SessionHost};
use store::{Stored, StoredLane, UsedHost};

/// Stands between a host's id and a pane's own id in a remote pane's address. No id rex
/// makes holds it.
const AT: char = '|';

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How a host's connection stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostState {
    Connected,
    /// The connection dropped a moment ago and is being made again.
    Reconnecting,
    /// The host has not answered for longer than a dropped connection takes to come back.
    /// Its lanes are still running there.
    Unreachable,
    /// A server answers at the host's address and names another `host_id` (`None`: it names
    /// none). Nothing is asked of it until the user accepts the change.
    IdentityChanged {
        found: Option<String>,
    },
}

/// What a remote lane cannot do, because it needs the host's disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Worktrees,
    Git,
    Diff,
    Hooks,
    TaskStore,
    Resume,
    PastedImages,
}

impl Feature {
    pub const ALL: [Feature; 7] = [
        Feature::Worktrees,
        Feature::Git,
        Feature::Diff,
        Feature::Hooks,
        Feature::TaskStore,
        Feature::Resume,
        Feature::PastedImages,
    ];

    /// The feature in a few words, as a sentence's subject.
    pub fn name(self) -> &'static str {
        match self {
            Feature::Worktrees => "The worktree list",
            Feature::Git => "Git status and branches",
            Feature::Diff => "The diff",
            Feature::Hooks => "Status from Keitora's hooks",
            Feature::TaskStore => "The task board and dispatch",
            Feature::Resume => "Resuming a conversation",
            Feature::PastedImages => "Pasting an image or a file",
        }
    }
}

/// The refusal a remote lane gives for `feature`: one line that says why.
pub fn unavailable(feature: Feature) -> HostError {
    HostError::Refused(format!(
        "{} is not available on a remote lane: it needs the host's disk",
        feature.name()
    ))
}

/// A host as the interface shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostView {
    /// The label rex lists it under (or listed it under, for one no longer listed).
    pub label: String,
    /// The identity kept for it; for a host not used yet, the one rex recorded, if any.
    pub host_id: Option<String>,
    /// The address it is reached at; `None` when rex lists none this version connects to.
    pub endpoint: Option<String>,
    /// The home uses it: it was added, and may hold lanes.
    pub used: bool,
    /// It is this machine's own server.
    pub local: bool,
    /// Still in rex's host list.
    pub listed: bool,
    /// The connection's state; `None` for a host the home does not use.
    pub state: Option<HostState>,
}

/// A remote lane as the interface shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneView {
    pub id: String,
    pub host_id: String,
    pub host_label: String,
    pub folder: String,
    pub agent: CliKind,
    /// The lane's pane, its address naming the host ([`HostRouter`] takes it).
    pub pane: Option<HostPane>,
    /// What the agent last reported: `idle | working | blocked | done`; `None` before the
    /// first look.
    pub status: Option<String>,
    /// When the host last answered for this lane (seconds since 1970).
    pub last_seen: Option<u64>,
    pub host_state: HostState,
    /// The host answered and no longer has the lane's terminal. Never set by a host that
    /// did not answer: the agent may well be running there.
    pub ended: bool,
    /// Why, in one line, for a lane that ended.
    pub ended_why: Option<&'static str>,
    /// What the lane cannot do ([`unavailable`]).
    pub unavailable: &'static [Feature],
}

/// What an ended lane says: its host answered and no longer has its terminal.
pub const LANE_ENDED: &str = "The lane's terminal on the host has ended";

/// What a lane says that ended because another machine was accepted at its host's address.
pub const LANE_ENDED_HOST_CHANGED: &str = "The host's identity changed: the machine now at \
     its address does not have this lane's terminal";

/// What a lane says that ended because its host's rex server started again. The server
/// brings each terminal back as an empty shell; nothing is started in it from here.
pub const LANE_ENDED_SERVER_RESTARTED: &str =
    "The host's rex server restarted; the agent is no longer running";

/// Why an ended lane ended; `None` for one that has not.
fn ended_why(lane: &StoredLane) -> Option<&'static str> {
    match (lane.ended, lane.server_restarted, lane.host_changed) {
        (false, _, _) => None,
        (true, true, _) => Some(LANE_ENDED_SERVER_RESTARTED),
        (true, false, true) => Some(LANE_ENDED_HOST_CHANGED),
        (true, false, false) => Some(LANE_ENDED),
    }
}

/// How long a host has to answer the small question each look asks it. Past this the host
/// reads as reconnecting, though its connection may still be open.
pub const PROBE_WAIT: Duration = Duration::from_secs(4);

/// How long a host that stopped answering still counts as reconnecting. The server keeps a
/// dropped client for about a minute; this is that and a margin, so a host is called
/// unreachable only once nothing of the old connection can come back.
pub const RECONNECT_GRACE: Duration = Duration::from_secs(70);

/// The waits of the hosts; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct RemoteTuning {
    /// How long one call to a server may take.
    pub call_wait: Duration,
    /// [`PROBE_WAIT`].
    pub probe_wait: Duration,
    /// [`RECONNECT_GRACE`].
    pub reconnect_grace: Duration,
}

impl Default for RemoteTuning {
    fn default() -> RemoteTuning {
        RemoteTuning {
            call_wait: Duration::from_secs(20),
            probe_wait: PROBE_WAIT,
            reconnect_grace: RECONNECT_GRACE,
        }
    }
}

/// What a host that did not answer reads as: `error` is why, `down_for` how long it has not
/// answered. A machine that refuses the connection outright has no server to wait for, so it
/// is unreachable at once; a silence may be a network that comes back, so it is
/// reconnecting until `grace` has passed.
fn down_state(error: &ControlError, down_for: Duration, grace: Duration) -> HostState {
    match error {
        ControlError::WrongHost { found, .. } => HostState::IdentityChanged {
            found: found.clone(),
        },
        ControlError::Refused(_) => HostState::Unreachable,
        _ if down_for < grace => HostState::Reconnecting,
        _ => HostState::Unreachable,
    }
}

struct Seen {
    state: HostState,
    down_since: Option<Instant>,
    /// The saved panes were asked for once since this run began.
    adopted: bool,
    /// The agents last read, their panes addressed with the host.
    agents: Vec<AgentInfo>,
}

/// One used host: its record, and the session host on its server.
struct Remote {
    used: UsedHost,
    host: Arc<RexHost>,
    port: Option<Arc<dyn StreamPort>>,
    seen: Mutex<Seen>,
}

impl Remote {
    fn new(used: UsedHost, tag: &str) -> Result<Remote, String> {
        let endpoint = Endpoint::parse_host(&used.endpoint).map_err(|e| e.to_string())?;
        let host = Arc::new(RexHost::remote(endpoint, &used.host_id, tag)?);
        let port = host.stream_port();
        Ok(Remote {
            used,
            host,
            port,
            seen: Mutex::new(Seen {
                state: HostState::Reconnecting,
                down_since: None,
                adopted: false,
                agents: Vec::new(),
            }),
        })
    }
}

/// `pane`, its address naming `host_id`.
fn addressed(host_id: &str, pane: &HostPane) -> HostPane {
    HostPane {
        pane_id: format!("{host_id}{AT}{}", pane.pane_id),
        terminal_id: format!("{host_id}{AT}{}", pane.terminal_id),
    }
}

/// The host an address names and the rest of it; `None` for an address of this machine's.
fn split(address: &str) -> Option<(&str, &str)> {
    address.split_once(AT)
}

struct Inner {
    stored: Stored,
    remotes: HashMap<String, Arc<Remote>>,
    /// Why a used host has no connection at all (its address is none this version reads).
    broken: HashMap<String, String>,
}

/// The hosts a home uses and its lanes on them.
pub struct RemoteHosts {
    path: PathBuf,
    tag: String,
    /// This machine's own server, which keeps the host list.
    local: RexClient,
    inner: Mutex<Inner>,
    tuning: RemoteTuning,
}

impl std::fmt::Debug for RemoteHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RemoteHosts({})", self.path.display())
    }
}

fn call_error(what: &str, e: &ControlError) -> String {
    format!("{what}: {e}")
}

impl RemoteHosts {
    /// The remote hosts of the home whose data folder is `data_dir`, read from its file.
    /// `local` is this machine's rex server. Nothing is connected until asked.
    pub fn open(data_dir: &Path, local: Endpoint) -> Result<RemoteHosts, String> {
        RemoteHosts::open_with(data_dir, local, RemoteTuning::default())
    }

    /// The remote hosts of the home `settings` run: its data folder's file, and the rex server
    /// its own sessions run on for the host list.
    pub fn for_home(settings: &keitora_core::run::RunSettings) -> Result<RemoteHosts, String> {
        let homes = settings
            .homes
            .as_ref()
            .ok_or("a run without a home has no hosts")?;
        let local = crate::rex_host::rex_home_endpoint(homes)?;
        RemoteHosts::open(&homes.data_dir, local)
    }

    pub fn open_with(
        data_dir: &Path,
        local: Endpoint,
        tuning: RemoteTuning,
    ) -> Result<RemoteHosts, String> {
        let path = data_dir.join(store::STORE_FILE);
        let stored = store::load(&path)?;
        let tag = home_tag(data_dir);
        let mut inner = Inner {
            stored,
            remotes: HashMap::new(),
            broken: HashMap::new(),
        };
        for used in inner.stored.hosts.clone() {
            let id = used.host_id.clone();
            match Remote::new(used, &tag) {
                Ok(remote) => drop(inner.remotes.insert(id, Arc::new(remote))),
                Err(why) => drop(inner.broken.insert(id, why)),
            }
        }
        Ok(RemoteHosts {
            path,
            tag,
            local: RexClient::new(local),
            inner: Mutex::new(inner),
            tuning,
        })
    }

    fn save(&self, inner: &Inner) -> Result<(), String> {
        store::save(&self.path, &inner.stored)
    }

    fn remote(&self, host_id: &str) -> Option<Arc<Remote>> {
        lock(&self.inner).remotes.get(host_id).cloned()
    }

    /// This machine's own `host_id`, asked of its server.
    fn local_host_id(&self) -> Result<Option<String>, String> {
        let status = self
            .local
            .call("server.status", json!({}), self.tuning.call_wait)
            .map_err(|e| call_error("ask this machine's rex server", &e))?;
        Ok(status["host_id"].as_str().map(str::to_owned))
    }

    /// Rex's host list, as this machine's server gives it.
    fn listed(&self) -> Result<Vec<Value>, String> {
        let reply = self
            .local
            .call("hosts.list", json!({}), self.tuning.call_wait)
            .map_err(|e| call_error("read rex's host list", &e))?;
        Ok(reply["hosts"].as_array().cloned().unwrap_or_default())
    }

    /// The first address of a listed host that this version connects to, and why not when
    /// there is none.
    fn endpoint_of(listed: &Value) -> Result<(Endpoint, String), String> {
        let addresses: Vec<&str> = listed["endpoints"]
            .as_array()
            .map(|all| all.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut why = "rex lists no address for it".to_owned();
        for address in addresses {
            match Endpoint::parse_host(address) {
                Ok(endpoint) => {
                    let text = endpoint.address();
                    return Ok((endpoint, text));
                }
                Err(e) => why = e.to_string(),
            }
        }
        Err(why)
    }

    /// Looks at one host: its connection's state, and, when it answers, its lanes.
    fn look(&self, remote: &Remote) {
        let probed = remote.host.run_within(self.tuning.probe_wait);
        let state = {
            let mut seen = lock(&remote.seen);
            seen.state = match &probed {
                Ok(_) => {
                    seen.down_since = None;
                    HostState::Connected
                }
                Err(e) => {
                    let since = *seen.down_since.get_or_insert_with(Instant::now);
                    down_state(e, since.elapsed(), self.tuning.reconnect_grace)
                }
            };
            seen.state.clone()
        };
        if state != HostState::Connected {
            return;
        }
        let host_id = remote.used.host_id.as_str();
        if let Ok(Some(run)) = &probed {
            if self.server_ran_anew(remote, run) {
                return;
            }
        }
        let saved: Vec<HostPane> = {
            let inner = lock(&self.inner);
            (inner.stored.lanes.iter())
                .filter(|l| l.host_id == host_id && !l.ended)
                .filter_map(|l| {
                    Some(HostPane {
                        pane_id: l.pane_id.clone()?,
                        terminal_id: l.terminal_id.clone()?,
                    })
                })
                .collect()
        };
        // The panes of this home the server still has. Asked once a run for the saved ones,
        // which also makes the host know them; a later look lists what is there.
        let adopted = lock(&remote.seen).adopted;
        let there = match adopted {
            false => remote.host.adopt(&saved),
            true => remote.host.list(),
        };
        let (Ok(there), Ok(agents)) = (there, remote.host.agents()) else {
            // The connection went between the probe and here: the next look says so.
            return;
        };
        let agents: Vec<AgentInfo> = (agents.into_iter())
            .map(|mut a| {
                a.pane_id = format!("{host_id}{AT}{}", a.pane_id);
                a.terminal_id = format!("{host_id}{AT}{}", a.terminal_id);
                a
            })
            .collect();
        let now = now_secs();
        let mut inner = lock(&self.inner);
        let before = inner.stored.clone();
        for lane in (inner.stored.lanes.iter_mut()).filter(|l| l.host_id == host_id) {
            let Some(pane_id) = lane.pane_id.as_deref() else {
                continue;
            };
            if lane.ended {
                continue;
            }
            if !there.iter().any(|p| p.pane_id == pane_id) {
                lane.ended = true;
                continue;
            }
            lane.last_seen = Some(now);
            let address = format!("{host_id}{AT}{pane_id}");
            if let Some(agent) = agents.iter().find(|a| a.pane_id == address) {
                lane.last_status = Some(agent.agent_status.clone());
            }
        }
        // The time alone is not worth a write on every look.
        let mut timeless = (before.clone(), inner.stored.clone());
        for stored in [&mut timeless.0, &mut timeless.1] {
            for lane in &mut stored.lanes {
                lane.last_seen = None;
            }
        }
        if timeless.0 != timeless.1 {
            let _ = self.save(&inner);
        }
        drop(inner);
        let mut seen = lock(&remote.seen);
        seen.adopted = true;
        seen.agents = agents;
    }

    /// Notes that `remote`'s server answers as the run `run`. When the home last saw another
    /// run, the server started again in between: it has brought this home's terminals back
    /// under their ids as empty shells, with nothing of the agents that ran in them. Those are
    /// closed (never typed into, and no agent is started again from here: the user decides
    /// that on a machine that is not theirs to script), and the host's lanes end saying why.
    /// Gives whether that happened; a failure to close leaves the note as it was, so the next
    /// look tries again.
    ///
    /// A host with no run noted (a file from before the note, or a server that named none)
    /// is only noted: a restart before this look is not seen. Its restored shell cannot be
    /// told from the shell of a lane whose agent left by itself (both are a bare prompt with
    /// no program and no status), and that one is the user's to keep, so nothing is closed
    /// on a guess.
    fn server_ran_anew(&self, remote: &Remote, run: &str) -> bool {
        let host_id = remote.used.host_id.as_str();
        let (before, saved) = {
            let inner = lock(&self.inner);
            let before = (inner.stored.hosts.iter())
                .find(|u| u.host_id == host_id)
                .and_then(|u| u.server_run.clone());
            let saved: Vec<HostPane> = (inner.stored.lanes.iter())
                .filter(|l| l.host_id == host_id && !l.ended)
                .filter_map(|l| {
                    Some(HostPane {
                        pane_id: l.pane_id.clone()?,
                        terminal_id: l.terminal_id.clone()?,
                    })
                })
                .collect();
            (before, saved)
        };
        if before.as_deref() == Some(run) {
            return false;
        }
        let restarted = before.is_some();
        if restarted {
            // Only this home's own panes come back from the adopt, so only those are closed.
            let Ok(back) = remote.host.adopt(&saved) else {
                return true;
            };
            for pane in &back {
                if remote.host.close(pane).is_err() {
                    return true;
                }
            }
        }
        let mut inner = lock(&self.inner);
        for used in (inner.stored.hosts.iter_mut()).filter(|u| u.host_id == host_id) {
            used.server_run = Some(run.to_owned());
        }
        if restarted {
            for lane in (inner.stored.lanes.iter_mut()).filter(|l| l.host_id == host_id) {
                if !lane.ended {
                    lane.ended = true;
                    lane.server_restarted = true;
                }
            }
        }
        let _ = self.save(&inner);
        drop(inner);
        if restarted {
            let mut seen = lock(&remote.seen);
            seen.adopted = true;
            seen.agents.clear();
        }
        restarted
    }

    /// Looks at every used host. An interface calls this on its poll.
    pub fn refresh(&self) {
        let remotes: Vec<Arc<Remote>> = lock(&self.inner).remotes.values().cloned().collect();
        for remote in remotes {
            self.look(&remote);
        }
    }

    fn state_of(&self, inner: &Inner, host_id: &str) -> HostState {
        match inner.remotes.get(host_id) {
            Some(remote) => lock(&remote.seen).state.clone(),
            None => HostState::Unreachable,
        }
    }

    /// Every host: this machine first, then rex's list by label, then the used ones rex no
    /// longer lists (their lanes still run). Fails when this machine's server gives no list;
    /// [`RemoteHosts::lanes`] still answers then.
    pub fn hosts(&self) -> Result<Vec<HostView>, String> {
        let local_id = self.local_host_id()?;
        let listed = self.listed()?;
        let inner = lock(&self.inner);
        let mut out = vec![HostView {
            label: "this machine".to_owned(),
            host_id: local_id.clone(),
            endpoint: Some(self.local.endpoint().address()),
            used: true,
            local: true,
            listed: false,
            state: Some(HostState::Connected),
        }];
        let mut shown: Vec<&str> = Vec::new();
        for host in &listed {
            let label = host["label"].as_str().unwrap_or_default().to_owned();
            let used = (inner.stored.hosts.iter()).find(|u| u.label.eq_ignore_ascii_case(&label));
            let recorded = host["host_id"].as_str().filter(|id| !id.is_empty());
            if recorded.is_some() && recorded == local_id.as_deref() {
                // Rex lists this machine's own server too: it is the first row.
                continue;
            }
            if let Some(used) = used {
                shown.push(&used.host_id);
            }
            out.push(HostView {
                label,
                host_id: used
                    .map(|u| u.host_id.clone())
                    .or(recorded.map(str::to_owned)),
                endpoint: match used {
                    Some(used) => Some(used.endpoint.clone()),
                    None => RemoteHosts::endpoint_of(host).ok().map(|(_, text)| text),
                },
                used: used.is_some(),
                local: false,
                listed: true,
                state: used.map(|u| self.state_of(&inner, &u.host_id)),
            });
        }
        for used in &inner.stored.hosts {
            if shown.contains(&used.host_id.as_str()) {
                continue;
            }
            out.push(HostView {
                label: used.label.clone(),
                host_id: Some(used.host_id.clone()),
                endpoint: Some(used.endpoint.clone()),
                used: true,
                local: false,
                listed: false,
                state: Some(self.state_of(&inner, &used.host_id)),
            });
        }
        Ok(out)
    }

    /// Starts using the host rex lists as `label`: its server is asked who it is, and that
    /// `host_id` is kept. Adding a host lets Keitora run programs on it; only the user's own
    /// act calls this. Refused for a host that is this machine, one whose server names
    /// another id than rex recorded for it, and one already used.
    pub fn add_host(&self, label: &str) -> Result<HostView, String> {
        let listed = self.listed()?;
        let host = (listed.iter())
            .find(|h| {
                h["label"]
                    .as_str()
                    .is_some_and(|l| l.eq_ignore_ascii_case(label))
            })
            .ok_or_else(|| format!("rex lists no host named {label}"))?;
        let label = host["label"].as_str().unwrap_or(label).to_owned();
        let (endpoint, address) =
            RemoteHosts::endpoint_of(host).map_err(|why| format!("{label}: {why}"))?;
        // Asked on a connection of its own, which expects nobody yet.
        let asked = RexClient::new(endpoint);
        let status = asked
            .call("server.status", json!({}), self.tuning.call_wait)
            .map_err(|e| call_error(&format!("ask {label} who it is"), &e))?;
        let host_id = (status["host_id"].as_str())
            .filter(|id| !id.is_empty() && !id.contains(AT) && id.len() <= 128)
            .ok_or_else(|| format!("{label}'s server names no host id"))?
            .to_owned();
        if let Some(recorded) = host["host_id"].as_str().filter(|id| !id.is_empty()) {
            if recorded != host_id {
                return Err(format!(
                    "{label}'s server is not the one rex recorded for it; check the host \
                     with `rex hosts` before using it"
                ));
            }
        }
        if self.local_host_id()?.as_deref() == Some(host_id.as_str()) {
            return Err(format!("{label} is this machine's own server"));
        }
        let used = UsedHost {
            host_id: host_id.clone(),
            label: label.clone(),
            endpoint: address.clone(),
            // The run that answered, so a restart before the first look is still seen.
            server_run: (status["instance_id"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
        };
        let remote = Arc::new(Remote::new(used.clone(), &self.tag)?);
        {
            let mut inner = lock(&self.inner);
            if inner.stored.hosts.iter().any(|u| u.host_id == host_id) {
                return Err(format!("{label} is already used"));
            }
            inner.stored.hosts.push(used);
            if let Err(e) = self.save(&inner) {
                inner.stored.hosts.pop();
                return Err(e);
            }
            inner.remotes.insert(host_id.clone(), remote.clone());
        }
        self.look(&remote);
        let state = lock(&remote.seen).state.clone();
        Ok(HostView {
            label,
            host_id: Some(host_id),
            endpoint: Some(address),
            used: true,
            local: false,
            listed: true,
            state: Some(state),
        })
    }

    /// Stops using a host. Refused while the home has a lane on it that has not ended: its
    /// agent would be left running with nothing showing it.
    pub fn remove_host(&self, host_id: &str) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        if !inner.stored.hosts.iter().any(|u| u.host_id == host_id) {
            return Err("no such host is used".to_owned());
        }
        if (inner.stored.lanes.iter()).any(|l| l.host_id == host_id && !l.ended) {
            return Err("the host still has lanes; end them first".to_owned());
        }
        let before = inner.stored.clone();
        inner.stored.hosts.retain(|u| u.host_id != host_id);
        inner.stored.lanes.retain(|l| l.host_id != host_id);
        if let Err(e) = self.save(&inner) {
            inner.stored = before;
            return Err(e);
        }
        inner.remotes.remove(host_id);
        inner.broken.remove(host_id);
        Ok(())
    }

    /// Accepts that the host kept as `host_id` now names another id: the one its server gave
    /// when the change was found. Only the user's own act calls this; nothing accepts a
    /// change by itself. The host's lanes stay with it, and those the new server does not
    /// have show as ended once it answers, saying that the host's identity changed.
    pub fn accept_identity(&self, host_id: &str) -> Result<String, String> {
        let remote = self.remote(host_id).ok_or("no such host is used")?;
        let found = match lock(&remote.seen).state.clone() {
            HostState::IdentityChanged { found: Some(found) } => found,
            HostState::IdentityChanged { found: None } => {
                return Err("the server at the host's address names no host id".to_owned())
            }
            _ => return Err("the host's identity has not changed".to_owned()),
        };
        if found.contains(AT) || found.len() > 128 {
            return Err("the server at the host's address names no usable host id".to_owned());
        }
        if self.local_host_id()?.as_deref() == Some(found.as_str()) {
            return Err("the host's address now leads to this machine".to_owned());
        }
        let mut inner = lock(&self.inner);
        if inner.stored.hosts.iter().any(|u| u.host_id == found) {
            return Err("the server at the host's address is another host already used".to_owned());
        }
        let before = inner.stored.clone();
        let mut used = None;
        for host in (inner.stored.hosts.iter_mut()).filter(|u| u.host_id == host_id) {
            host.host_id.clone_from(&found);
            // Another machine: whatever run its server is on is its first here.
            host.server_run = None;
            used = Some(host.clone());
        }
        for lane in (inner.stored.lanes.iter_mut()).filter(|l| l.host_id == host_id) {
            lane.host_id.clone_from(&found);
            // A lane running until now ran on the machine that is no longer the host.
            lane.host_changed = !lane.ended;
        }
        let made = used
            .ok_or_else(|| "no such host is used".to_owned())
            .and_then(|used| Remote::new(used, &self.tag))
            .and_then(|remote| self.save(&inner).map(|()| remote));
        let remote = match made {
            Ok(remote) => Arc::new(remote),
            Err(e) => {
                inner.stored = before;
                return Err(e);
            }
        };
        inner.remotes.remove(host_id);
        inner.remotes.insert(found.clone(), remote.clone());
        drop(inner);
        self.look(&remote);
        Ok(found)
    }

    fn view(&self, inner: &Inner, lane: &StoredLane) -> LaneView {
        let pane = match (&lane.pane_id, &lane.terminal_id) {
            (Some(pane_id), Some(terminal_id)) => Some(addressed(
                &lane.host_id,
                &HostPane {
                    pane_id: pane_id.clone(),
                    terminal_id: terminal_id.clone(),
                },
            )),
            _ => None,
        };
        LaneView {
            id: lane.id.clone(),
            host_id: lane.host_id.clone(),
            host_label: (inner.stored.hosts.iter())
                .find(|u| u.host_id == lane.host_id)
                .map(|u| u.label.clone())
                .unwrap_or_default(),
            folder: lane.folder.clone(),
            agent: lane.agent,
            pane,
            status: lane.last_status.clone(),
            last_seen: lane.last_seen,
            host_state: self.state_of(inner, &lane.host_id),
            ended: lane.ended,
            ended_why: ended_why(lane),
            unavailable: &Feature::ALL,
        }
    }

    /// The hosts the home uses, as kept: `(host_id, label, state)`. Asks no server.
    pub fn used(&self) -> Vec<(String, String, HostState)> {
        let inner = lock(&self.inner);
        (inner.stored.hosts.iter())
            .map(|u| {
                (
                    u.host_id.clone(),
                    u.label.clone(),
                    self.state_of(&inner, &u.host_id),
                )
            })
            .collect()
    }

    /// The home's remote lanes, as last looked at ([`RemoteHosts::refresh`]).
    pub fn lanes(&self) -> Vec<LaneView> {
        let inner = lock(&self.inner);
        (inner.stored.lanes.iter())
            .map(|lane| self.view(&inner, lane))
            .collect()
    }

    /// Opens a terminal in `folder` on the host and starts `agent` in it. `folder` is a path
    /// in the host's own form; it is sent as it is and never looked at here.
    pub fn create_lane(
        &self,
        host_id: &str,
        folder: &str,
        agent: CliKind,
    ) -> Result<LaneView, HostError> {
        let remote = self
            .remote(host_id)
            .ok_or_else(|| HostError::Refused("no such host is used".into()))?;
        self.look(&remote);
        let state = lock(&remote.seen).state.clone();
        if state != HostState::Connected {
            return Err(HostError::Down(match state {
                HostState::IdentityChanged { .. } => format!(
                    "another machine answers at {}'s address; nothing is started there",
                    remote.used.label
                ),
                _ => format!("{} does not answer", remote.used.label),
            }));
        }
        let pane = remote.host.create_remote(folder, agent)?;
        let lane = StoredLane {
            id: format!("lane-{:016x}", rand::random::<u64>()),
            host_id: host_id.to_owned(),
            folder: folder.to_owned(),
            agent,
            pane_id: Some(pane.pane_id.clone()),
            terminal_id: Some(pane.terminal_id.clone()),
            last_status: None,
            last_seen: Some(now_secs()),
            ended: false,
            host_changed: false,
            server_restarted: false,
        };
        // Kept before the agent starts: a lane that runs is never one the home forgot.
        {
            let mut inner = lock(&self.inner);
            inner.stored.lanes.push(lane.clone());
            if let Err(e) = self.save(&inner) {
                inner.stored.lanes.pop();
                drop(inner);
                let _ = remote.host.close(&pane);
                return Err(HostError::Failed(e));
            }
        }
        remote.host.run_remote_agent(&pane)?;
        self.look(&remote);
        let inner = lock(&self.inner);
        let lane = (inner.stored.lanes.iter())
            .find(|l| l.id == lane.id)
            .unwrap_or(&lane);
        Ok(self.view(&inner, lane))
    }

    /// Ends a lane: its terminal on the host is closed and the lane forgotten. A lane that
    /// already ended is only forgotten. While its host does not answer, a running lane is
    /// kept and this fails: the agent is still there.
    pub fn close_lane(&self, lane_id: &str) -> Result<(), HostError> {
        let lane = (lock(&self.inner).stored.lanes.iter())
            .find(|l| l.id == lane_id)
            .cloned()
            .ok_or_else(|| HostError::Refused("no such lane".into()))?;
        if let (false, Some(pane_id), Some(terminal_id)) =
            (lane.ended, &lane.pane_id, &lane.terminal_id)
        {
            let remote = self
                .remote(&lane.host_id)
                .ok_or_else(|| HostError::Down("the lane's host cannot be reached".into()))?;
            remote.host.close(&HostPane {
                pane_id: pane_id.clone(),
                terminal_id: terminal_id.clone(),
            })?;
        }
        let mut inner = lock(&self.inner);
        inner.stored.lanes.retain(|l| l.id != lane_id);
        self.save(&inner).map_err(HostError::Failed)
    }

    /// The session seams over this machine's host (`local`, when the run has one) and every
    /// used host.
    pub fn router(self: &Arc<Self>, local: Option<HostParts>) -> HostRouter {
        HostRouter {
            hosts: Arc::clone(self),
            local,
            local_port: None,
        }
    }
}

/// This machine's session host and the hosts on other machines behind the session seams.
/// A pane whose address names a host goes to that host; any other is this machine's.
/// Everything that is not about one pane (start, stop, create in a worktree) is this
/// machine's alone: a remote lane is made through [`RemoteHosts::create_lane`].
pub struct HostRouter {
    hosts: Arc<RemoteHosts>,
    local: Option<HostParts>,
    local_port: Option<Arc<dyn StreamPort>>,
}

impl HostRouter {
    /// The port this machine's own panes open through.
    #[must_use]
    pub fn with_local_port(mut self, port: Arc<dyn StreamPort>) -> HostRouter {
        self.local_port = Some(port);
        self
    }

    fn no_local() -> HostError {
        HostError::Refused("this run has no session host of its own".into())
    }

    fn local(&self) -> Result<&HostParts, HostError> {
        self.local.as_ref().ok_or_else(HostRouter::no_local)
    }

    /// The host `pane` names and the pane as that host knows it.
    fn remote_of(&self, pane: &HostPane) -> Option<Result<(Arc<Remote>, HostPane), HostError>> {
        let (host_id, pane_id) = split(&pane.pane_id)?;
        let terminal_id = match split(&pane.terminal_id) {
            Some((host, terminal)) if host == host_id => terminal,
            _ => return Some(Err(HostError::Refused("the pane's address is torn".into()))),
        };
        let inner = HostPane {
            pane_id: pane_id.to_owned(),
            terminal_id: terminal_id.to_owned(),
        };
        Some(match self.hosts.remote(host_id) {
            Some(remote) => Ok((remote, inner)),
            None => Err(HostError::Refused("the pane's host is not used".into())),
        })
    }
}

impl SessionHost for HostRouter {
    fn rules(&self) -> &'static dyn PlatformRules {
        match &self.local {
            Some(local) => local.host.rules(),
            None => crate::sessions::rules::platform::current(),
        }
    }

    fn start(&self) -> Result<HostStatus, HostError> {
        self.local()?.host.start()
    }

    fn status(&self) -> Result<HostStatus, HostError> {
        self.local()?.host.status()
    }

    fn no_agent_shell(&self) -> Option<String> {
        self.local.as_ref()?.host.no_agent_shell()
    }

    fn login_path(&self) -> Option<crate::login_env::LoginPath> {
        self.local.as_ref()?.host.login_path()
    }

    fn create(
        &self,
        cwd: &Path,
        env: &[(String, OsString)],
        agent: Option<&Path>,
    ) -> Result<HostPane, HostError> {
        self.local()?.host.create(cwd, env, agent)
    }

    fn run_agent(&self, pane: &HostPane, exe: &Path, args: AgentArgs) -> Result<(), HostError> {
        match self.remote_of(pane) {
            // A path of this machine's is never run on another.
            Some(_) => Err(unavailable(Feature::Resume)),
            None => self.local()?.host.run_agent(pane, exe, args),
        }
    }

    fn close(&self, pane: &HostPane) -> Result<(), HostError> {
        match self.remote_of(pane) {
            Some(found) => {
                let (remote, inner) = found?;
                remote.host.close(&inner)
            }
            None => self.local()?.host.close(pane),
        }
    }

    /// This machine's panes, then every remote lane's that has not ended, a host that does
    /// not answer included: its panes are not gone.
    fn list(&self) -> Result<Vec<HostPane>, HostError> {
        let mut out = match &self.local {
            Some(local) => local.host.list()?,
            None => Vec::new(),
        };
        let lanes = self.hosts.lanes();
        out.extend(
            lanes
                .into_iter()
                .filter(|l| !l.ended)
                .filter_map(|l| l.pane),
        );
        Ok(out)
    }

    /// This machine's agents, then each host's as last read: a host that does not answer
    /// keeps the status it last gave.
    fn agents(&self) -> Result<Vec<AgentInfo>, HostError> {
        let mut out = match &self.local {
            Some(local) => local.host.agents()?,
            None => Vec::new(),
        };
        self.hosts.refresh();
        let remotes: Vec<Arc<Remote>> = lock(&self.hosts.inner).remotes.values().cloned().collect();
        for remote in remotes {
            out.extend(lock(&remote.seen).agents.iter().cloned());
        }
        Ok(out)
    }

    fn adopt(&self, saved: &[HostPane]) -> Result<Vec<HostPane>, HostError> {
        let (far, near): (Vec<HostPane>, Vec<HostPane>) = saved
            .iter()
            .cloned()
            .partition(|p| split(&p.pane_id).is_some());
        let mut kept = match &self.local {
            Some(local) => local.host.adopt(&near)?,
            None => Vec::new(),
        };
        // A remote pane is kept unless its host answered that it is gone.
        self.hosts.refresh();
        let alive: Vec<HostPane> = (self.hosts.lanes().into_iter())
            .filter(|l| !l.ended)
            .filter_map(|l| l.pane)
            .collect();
        kept.extend(far.into_iter().filter(|p| alive.contains(p)));
        Ok(kept)
    }

    fn stop(&self) -> Result<(), HostError> {
        // The lanes on other machines outlive the app: only this machine's are stopped.
        match &self.local {
            Some(local) => local.host.stop(),
            None => Ok(()),
        }
    }

    fn exited(&self) -> Option<mpsc::Receiver<String>> {
        self.local.as_ref()?.host.exited()
    }

    fn changes(&self) -> Option<mpsc::Receiver<()>> {
        self.local.as_ref()?.host.changes()
    }
}

impl PaneIo for HostRouter {
    fn send_text(&self, pane: &HostPane, text: &str) -> Result<(), HostError> {
        match self.remote_of(pane) {
            Some(found) => {
                let (remote, inner) = found?;
                remote.host.send_text(&inner, text)
            }
            None => self.local()?.io.send_text(pane, text),
        }
    }

    fn send_keys(&self, pane: &HostPane, key: PaneKey) -> Result<(), HostError> {
        match self.remote_of(pane) {
            Some(found) => {
                let (remote, inner) = found?;
                remote.host.send_keys(&inner, key)
            }
            None => self.local()?.io.send_keys(pane, key),
        }
    }

    fn read(&self, pane: &HostPane, lines: u32) -> Result<String, HostError> {
        match self.remote_of(pane) {
            Some(found) => {
                let (remote, inner) = found?;
                remote.host.read(&inner, lines)
            }
            None => self.local()?.io.read(pane, lines),
        }
    }

    fn processes(&self, pane: &HostPane) -> Result<PaneProcesses, HostError> {
        match self.remote_of(pane) {
            Some(found) => {
                let (remote, inner) = found?;
                remote.host.processes(&inner)
            }
            None => self.local()?.io.processes(pane),
        }
    }

    /// A process id is this machine's: one a host named is never looked up here.
    fn image_of(&self, pid: u32) -> Option<ProcessImage> {
        self.local.as_ref()?.io.image_of(pid)
    }
}

impl StreamPort for HostRouter {
    fn open(
        &self,
        pane: &PaneId,
        size: Size,
        history_rows: u16,
    ) -> Result<Box<dyn Link>, LinkError> {
        match split(&pane.0) {
            Some((host_id, terminal)) => {
                let remote = self.hosts.remote(host_id).ok_or(LinkError::NotFound)?;
                let port = remote.port.as_ref().ok_or(LinkError::NotFound)?;
                port.open(&PaneId(terminal.to_owned()), size, history_rows)
            }
            None => (self.local_port.as_ref()).ok_or(LinkError::NotFound)?.open(
                pane,
                size,
                history_rows,
            ),
        }
    }
}

#[cfg(test)]
mod tests;
