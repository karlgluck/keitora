//! The home's sessions on the user's own rex terminal server.
//!
//! [`RexHost`] is a [`SessionHost`] and a [`PaneIo`] over a rex server that already runs: it
//! connects, and never starts, stops or reconfigures that server. Each pane is one rex session
//! with one window and one shell terminal in it. A session is this home's when its label starts
//! with `keitora/<home tag>/`; nothing else on the server is read past its label or changed.
//!
//! rex reports no agent the way herdr does, so [`RexHost::agents`] builds each pane's entry from
//! what the terminal says runs in it (`terminal.process`) and the status its program last
//! reported (`terminal.program_status`, which Keitora's hooks write).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use keitora_core::herdr_agents::AgentInfo;
use keitora_rex::{ControlError, Endpoint, RexClient, RexPane, RexPort};
use keitora_tasks::CliKind;
use keitora_term::stream::{Link, LinkError, PaneId, Size, StreamPort};
use serde_json::{json, Map, Value};

use crate::server::agent::{live_tail_ok, vet_live_agent, CliDir, LIVE_AGENT_STEMS};
use crate::server::lifecycle::{
    check_pane_env_against, AGENT_MARKER, READ_LINES_MAX, SEND_TEXT_MAX,
};
use crate::server::platform::PlatformRules;
use crate::sessions::host::{AgentArgs, HostStart};
use crate::sessions::pane_io::{image_is_binary, PaneKey, PaneProcesses, ProcessImage};
use crate::sessions::{HostError, HostPane, HostStatus, PaneIo, SessionHost};

/// The block flavor of a pane's terminal.
const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
/// What a terminal method's name starts with.
const TERMINAL: &str = "com.superlogical.terminal.";
/// The longest session label rex takes, in characters.
const LABEL_MAX: usize = 128;
/// What every label of Keitora's starts with.
const LABEL_ROOT: &str = "keitora";
/// How long one call may take: a little over the connection's own wait for an answer.
const CALL_WAIT: Duration = Duration::from_secs(20);
/// How long a connect may take.
const CONNECT_WAIT: Duration = Duration::from_secs(8);
/// The first part of a screen read, and the size of each later part.
const READ_PART: u64 = 256 * 1024;
/// The most of a long screen's end that a read fetches.
const READ_TAIL: u64 = 768 * 1024;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The rex calls the host makes. The server's client implements it; tests script one.
pub(crate) trait RexApi: Send + Sync {
    /// Open the connection if there is none; the server's API revision (0 when it says none).
    fn connect(&self) -> Result<u32, ControlError>;
    fn call(&self, method: &str, payload: Value) -> Result<Value, ControlError>;
    /// Whether the connection ended within `wait` (or none was ever opened).
    fn closed_within(&self, wait: Duration) -> bool;
}

impl RexApi for RexClient {
    fn connect(&self) -> Result<u32, ControlError> {
        RexClient::connect(self, CONNECT_WAIT)
    }

    fn call(&self, method: &str, payload: Value) -> Result<Value, ControlError> {
        RexClient::call(self, method, payload, CALL_WAIT)
    }

    fn closed_within(&self, wait: Duration) -> bool {
        RexClient::closed_within(self, wait)
    }
}

/// A stable tag for the home whose data folder is `data_dir`: two homes never share one, so
/// neither sees the other's sessions. The folder's text decides (separators and letter case
/// folded), never what is on disk.
pub fn home_tag(data_dir: &Path) -> String {
    let text = data_dir.to_string_lossy().replace('\\', "/").to_lowercase();
    let text = text.trim_end_matches('/');
    // FNV-1a, 64 bits.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("h{hash:016x}")
}

/// Whether `tag` can stand in a label: letters, digits, `-`, `_` and `.`, 1 to 40 of them.
fn tag_ok(tag: &str) -> bool {
    (1..=40).contains(&tag.len())
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// What the labels of the home tagged `tag` start with.
fn label_prefix(tag: &str) -> String {
    format!("{LABEL_ROOT}/{tag}/")
}

/// The label of the session for a pane in `cwd`: the prefix, then the folder's name (control
/// characters and `/` replaced), cut to what rex takes.
fn session_label(prefix: &str, cwd: &Path) -> String {
    let name = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = name
        .chars()
        .map(|c| if c.is_control() || c == '/' { '_' } else { c })
        .collect();
    let name = if name.is_empty() { "pane" } else { &name };
    let room = LABEL_MAX.saturating_sub(prefix.chars().count());
    let cut: String = name.chars().take(room).collect();
    format!("{prefix}{cut}")
}

/// Whether the server said the session or terminal is not there.
fn gone(e: &ControlError) -> bool {
    matches!(e, ControlError::Api(api) if api.code.ends_with("not_found"))
}

/// Whether the server could not be reached at all.
fn unreachable(e: &ControlError) -> bool {
    matches!(e, ControlError::Io(_) | ControlError::Closed)
}

fn host_error(what: &str, e: ControlError) -> HostError {
    let text = format!("{what}: {e}");
    match e {
        ControlError::Io(_) | ControlError::Closed => HostError::Down(text),
        _ => HostError::Failed(text),
    }
}

fn refused(text: impl Into<String>) -> HostError {
    HostError::Refused(text.into())
}

/// What a home gives its rex host.
pub struct RexSpec {
    /// The system rules the panes are judged by.
    pub rules: &'static dyn PlatformRules,
    /// The home's tag ([`home_tag`]).
    pub tag: String,
    /// The shell every pane starts ([`PlatformRules::shell`]), so the typed run line fits it.
    pub shell: PathBuf,
    /// The environment says UTF-8 (a Mac's agents need it).
    pub utf8: bool,
    /// The worktrees a pane may open in.
    pub allowed: Vec<PathBuf>,
    /// The user's home, where a plain shell may open too (an agent CLI's update).
    pub update_home: Option<PathBuf>,
    /// The folders an agent may not lie in.
    pub forbidden: Vec<PathBuf>,
    /// The variables every pane is given on top of the rex server's own environment.
    pub base_env: Vec<(String, String)>,
    /// What every pane carries: the home's Keitora variables. A create gives exactly these.
    pub pane_vars: Vec<(String, OsString)>,
    /// The managed `keitora` CLI's folder, first on a pane's `PATH`.
    pub cli_dir: Option<CliDir>,
}

/// The waits of a host; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RexTuning {
    /// How long one look at the connection waits for it to end.
    pub(crate) poll: Duration,
    /// How many times a lost connection is tried again before the server counts as gone.
    pub(crate) retries: u32,
    pub(crate) retry_wait: Duration,
    /// How long after an agent's line was typed a pane counts as launching without one seen.
    pub(crate) launch_grace: Duration,
    /// The least time between text typed into a pane and an Enter that follows it. An
    /// agent reads an Enter that arrives with the text as part of a paste, and does not
    /// submit; the calls to this server return in about a millisecond, so nothing else
    /// keeps the two apart.
    pub(crate) enter_gap: Duration,
}

impl Default for RexTuning {
    fn default() -> RexTuning {
        RexTuning {
            poll: Duration::from_secs(1),
            retries: 5,
            retry_wait: Duration::from_secs(1),
            launch_grace: Duration::from_secs(15),
            enter_gap: Duration::from_millis(300),
        }
    }
}

/// What the host remembers of one pane.
#[derive(Debug, Default)]
struct Tracked {
    cwd: Option<PathBuf>,
    /// The agent the pane was made for: its path and its kind's name.
    agent: Option<(String, String)>,
    /// When the agent's line was typed, until the agent is seen.
    launched: Option<Instant>,
    /// The agent and status last reported.
    last: Option<(Option<String>, String)>,
    /// Bumped whenever `last` changes.
    seq: u64,
    /// The agent has been seen at work since its last finished work. A wait that follows
    /// no work (a question an agent asks as it starts) finishes none.
    worked: bool,
    /// The host-wide stamp of this pane's last finished work.
    completion: Option<u64>,
    /// The programs the terminal last named, by pid.
    images: HashMap<u32, String>,
    /// When text was last typed into the pane, until a key follows it.
    typed: Option<Instant>,
}

#[derive(Default)]
struct State {
    panes: HashMap<String, Tracked>,
    /// The sessions this connection is attached to, as far as the host knows.
    attached: HashSet<String>,
    /// Each known session's terminal.
    blocks: HashMap<String, String>,
    /// Counts finished work across the panes.
    completions: u64,
}

/// Tells the sessions the server went away.
#[derive(Default)]
struct Watch {
    /// Bumped by every start, stop and drop: an older watcher ends without a word.
    epoch: AtomicU64,
    gone: Mutex<Option<String>>,
    listeners: Mutex<Vec<mpsc::Sender<String>>>,
}

type ImageReader = Box<dyn Fn(u32) -> Option<String> + Send + Sync>;

/// The home's sessions on a rex server.
pub struct RexHost {
    api: Arc<dyn RexApi>,
    endpoint: Option<Endpoint>,
    spec: RexSpec,
    prefix: String,
    state: Mutex<State>,
    watch: Arc<Watch>,
    /// Reads a running process's image from the system; without one the terminal's own last
    /// answer is used.
    images: Option<ImageReader>,
    tuning: RexTuning,
}

impl std::fmt::Debug for RexHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RexHost({})", self.prefix)
    }
}

impl Drop for RexHost {
    fn drop(&mut self) {
        self.watch.epoch.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(windows)]
fn os_images() -> Option<ImageReader> {
    use crate::server::lifecycle::RealServerOps;
    use crate::server::ops::ServerOps;
    Some(Box::new(|pid| {
        RealServerOps
            .process(pid)
            .filter(|f| f.alive)
            .map(|f| f.image)
    }))
}

#[cfg(not(windows))]
fn os_images() -> Option<ImageReader> {
    None
}

impl RexHost {
    /// A host for the rex server at `endpoint`. Nothing is connected until the first call.
    pub fn new(endpoint: Endpoint, spec: RexSpec) -> Result<RexHost, String> {
        let api = Arc::new(RexClient::new(endpoint.clone()));
        let mut host = RexHost::with_api(api, spec, os_images(), RexTuning::default())?;
        host.endpoint = Some(endpoint);
        Ok(host)
    }

    pub(crate) fn with_api(
        api: Arc<dyn RexApi>,
        spec: RexSpec,
        images: Option<ImageReader>,
        tuning: RexTuning,
    ) -> Result<RexHost, String> {
        if !tag_ok(&spec.tag) {
            return Err(format!("`{}` is no home tag", spec.tag));
        }
        let prefix = label_prefix(&spec.tag);
        Ok(RexHost {
            api,
            endpoint: None,
            spec,
            prefix,
            state: Mutex::default(),
            watch: Arc::default(),
            images,
            tuning,
        })
    }

    /// Where the server listens; `None` for a host built over a scripted API.
    pub fn endpoint(&self) -> Option<&Endpoint> {
        self.endpoint.as_ref()
    }

    /// What this home's session labels start with.
    pub fn label_prefix(&self) -> &str {
        &self.prefix
    }

    /// Whether the server went away since the last start (not by a stop).
    pub fn gone(&self) -> Option<String> {
        lock(&self.watch.gone).clone()
    }

    fn attach(&self, session: &str) -> Result<(), ControlError> {
        self.api
            .call("session.attach", json!({"session_id": session}))?;
        lock(&self.state).attached.insert(session.to_owned());
        Ok(())
    }

    /// Call `method`, which names `session` in `payload`, on a connection attached to it. A
    /// connection made anew has lost its attachments, so a call that fails is tried once more
    /// after attaching again, unless the server said the session or terminal is not there.
    fn in_session(
        &self,
        session: &str,
        method: &str,
        payload: Value,
    ) -> Result<Value, ControlError> {
        if lock(&self.state).attached.contains(session) {
            match self.api.call(method, payload.clone()) {
                Ok(v) => return Ok(v),
                Err(e) if gone(&e) => return Err(e),
                Err(_) => {
                    lock(&self.state).attached.remove(session);
                }
            }
        }
        self.attach(session)?;
        self.api.call(method, payload)
    }

    fn terminal(&self, pane: &RexPane, name: &str, args: Value) -> Result<Value, ControlError> {
        let payload = json!({
            "session_id": pane.session(),
            "block_id": pane.block(),
            "args": args,
        });
        self.in_session(pane.session(), &format!("{TERMINAL}{name}"), payload)
    }

    /// Every session on the server: its id, and whether its label makes it this home's.
    fn all_sessions(&self) -> Result<Vec<(String, bool)>, ControlError> {
        let reply = self.api.call("session.list", json!({}))?;
        let all = reply["sessions"].as_array().cloned().unwrap_or_default();
        Ok(all
            .iter()
            .filter_map(|s| {
                let ours = s["label"]
                    .as_str()
                    .is_some_and(|l| l.starts_with(&self.prefix));
                Some((s["session_id"].as_str()?.to_owned(), ours))
            })
            .collect())
    }

    /// The ids of this home's sessions.
    fn sessions(&self) -> Result<Vec<String>, ControlError> {
        let all = self.all_sessions()?;
        Ok(all
            .into_iter()
            .filter_map(|(id, ours)| ours.then_some(id))
            .collect())
    }

    /// The terminal of `session`, asked of the server: `None` when it has none left (its shell
    /// ended).
    fn block_of(&self, session: &str) -> Result<Option<String>, ControlError> {
        let reply = self.in_session(
            session,
            "session.list_blocks",
            json!({"session_id": session}),
        )?;
        let blocks = reply["blocks"].as_array().cloned().unwrap_or_default();
        let block = blocks
            .iter()
            .find(|b| b["flavor"].as_str() == Some(SHELL_FLAVOR))
            .and_then(|b| b["block_id"].as_str())
            .map(str::to_owned);
        let mut st = lock(&self.state);
        match &block {
            Some(b) => st.blocks.insert(session.to_owned(), b.clone()),
            None => st.blocks.remove(session),
        };
        Ok(block)
    }

    /// End `session`; one already gone counts as ended.
    fn destroy(&self, session: &str) -> Result<(), ControlError> {
        let payload = json!({"session_id": session, "undoable": false});
        let out = self
            .attach(session)
            .and_then(|()| self.api.call("session.destroy", payload));
        let mut st = lock(&self.state);
        st.attached.remove(session);
        st.blocks.remove(session);
        st.panes
            .retain(|id, _| RexPane::parse(id).is_none_or(|p| p.session() != session));
        match out {
            Err(e) if !gone(&e) => Err(e),
            _ => Ok(()),
        }
    }

    fn pane(session: &str, block: &str) -> Option<HostPane> {
        let pane = RexPane::new(session, block)?;
        Some(HostPane {
            pane_id: pane.pane_id().0,
            terminal_id: block.to_owned(),
        })
    }

    /// This home's panes, each session asked for its terminal. A session of ours whose shell
    /// ended has no terminal left: it is ended, and not listed.
    fn listed(&self) -> Result<Vec<HostPane>, ControlError> {
        let mut out = Vec::new();
        for session in self.sessions()? {
            match self.block_of(&session) {
                Ok(Some(block)) => out.extend(RexHost::pane(&session, &block)),
                Ok(None) => {
                    if let Err(e) = self.destroy(&session) {
                        eprintln!("keitora-app: an ended rex session was not removed: {e}");
                    }
                }
                Err(e) if gone(&e) => {}
                Err(e) => return Err(e),
            }
        }
        let mut st = lock(&self.state);
        st.panes
            .retain(|id, _| out.iter().any(|p| &p.pane_id == id));
        Ok(out)
    }

    /// `pane` as a rex terminal, refused unless it is one of this home's.
    fn owned(&self, pane: &HostPane) -> Result<RexPane, HostError> {
        let not_ours = || refused(format!("pane `{}` is not ours", pane.pane_id));
        let rex = RexPane::parse(&pane.pane_id).ok_or_else(not_ours)?;
        if lock(&self.state).panes.contains_key(&pane.pane_id) {
            return Ok(rex);
        }
        let ours = self
            .sessions()
            .map_err(|e| host_error("list the rex sessions", e))?;
        if !ours.iter().any(|s| s == rex.session()) {
            return Err(not_ours());
        }
        lock(&self.state)
            .panes
            .entry(pane.pane_id.clone())
            .or_default();
        Ok(rex)
    }

    /// Watch the connection made by a start: one message to the listeners once it is lost and
    /// can't be made again.
    fn watch_connection(&self) {
        let epoch = self.watch.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&self.watch.gone) = None;
        let (api, watch, tuning) = (self.api.clone(), self.watch.clone(), self.tuning);
        let spawned = std::thread::Builder::new()
            .name("keitora-rex-watch".into())
            .spawn(move || {
                let current = || watch.epoch.load(Ordering::SeqCst) == epoch;
                while current() {
                    if !api.closed_within(tuning.poll) {
                        continue;
                    }
                    let mut back = false;
                    for _ in 0..tuning.retries {
                        if !current() {
                            return;
                        }
                        if api.connect().is_ok() {
                            back = true;
                            break;
                        }
                        std::thread::sleep(tuning.retry_wait);
                    }
                    if back {
                        continue;
                    }
                    if !current() {
                        return;
                    }
                    let why = "the rex server went away".to_owned();
                    *lock(&watch.gone) = Some(why.clone());
                    for tx in lock(&watch.listeners).drain(..) {
                        let _ = tx.send(why.clone());
                    }
                    return;
                }
            });
        if let Err(e) = spawned {
            eprintln!("keitora-app: the rex server is not watched: {e}");
        }
    }

    /// The variables a pane's shell is given: the home's own first, then the pane's, then the
    /// terminal server's name (so `keitora status` in the lane names rex) and the agent
    /// marker. A later one replaces an earlier one of the same name.
    fn pane_env(&self, pane: Vec<(String, String)>, agent: bool) -> Map<String, Value> {
        let fold = self.spec.rules.flavor() == crate::server::agent::Flavor::Windows;
        let mut out: Vec<(String, String)> = Vec::new();
        let marker = agent.then(|| (AGENT_MARKER.0.to_owned(), AGENT_MARKER.1.to_owned()));
        let server = (
            keitora_core::run::env_names::TERMINAL.to_owned(),
            keitora_core::run::TerminalBackend::Rex.name().to_owned(),
        );
        let given = self.spec.base_env.iter().cloned().chain(pane);
        for (k, v) in given.chain(Some(server)).chain(marker) {
            if !env_name_ok(&k) {
                continue;
            }
            let same = |o: &str| match fold {
                true => o.eq_ignore_ascii_case(&k),
                false => o == k,
            };
            match out.iter_mut().find(|(o, _)| same(o)) {
                Some(slot) => slot.1 = v,
                None => out.push((k, v)),
            }
        }
        out.into_iter().map(|(k, v)| (k, Value::from(v))).collect()
    }

    /// The whole screen and scrollback as plain text, or the end of a long one.
    fn screen(&self, pane: &RexPane) -> Result<String, ControlError> {
        let args = json!({"format": "text", "trim": true, "max_bytes": READ_PART});
        let first = self.terminal(pane, "format", args)?;
        let content = first["content"].as_str().unwrap_or_default().to_owned();
        let Some(id) = first["id"].as_u64() else {
            return Ok(content);
        };
        let total = first["total"].as_u64().unwrap_or(0);
        let mut offset = (content.len() as u64).max(total.saturating_sub(READ_TAIL));
        let whole = offset == content.len() as u64;
        let mut text = String::new();
        loop {
            let args = json!({"id": id, "offset": offset, "max_bytes": READ_PART});
            let part = self.terminal(pane, "blob_read", args)?;
            let data = part["data"].as_str().unwrap_or_default();
            offset += data.len() as u64;
            text.push_str(data);
            if part["eof"].as_bool().unwrap_or(true) || data.is_empty() {
                break;
            }
        }
        Ok(match whole {
            true => content + &text,
            // The read began mid-line: start at the next whole one.
            false => text
                .split_once('\n')
                .map(|(_, rest)| rest.to_owned())
                .unwrap_or(text),
        })
    }
}

/// Opens the stream of one of the host's panes, named by its terminal's id as the sessions
/// record it. Any other terminal on the server is not found.
struct RexPanePort {
    host: Arc<RexHost>,
    inner: Arc<dyn StreamPort>,
}

impl StreamPort for RexPanePort {
    fn open(
        &self,
        pane: &PaneId,
        size: Size,
        history_rows: u16,
    ) -> Result<Box<dyn Link>, LinkError> {
        let rex = self
            .host
            .pane_of_terminal(&pane.0)
            .ok_or(LinkError::NotFound)?;
        self.inner.open(&rex.pane_id(), size, history_rows)
    }
}

impl RexHost {
    /// The port the panes' streams open through: each pane by its terminal's id, and only
    /// this home's. `None` for a host built over a scripted API.
    pub fn stream_port(self: &Arc<Self>) -> Option<Arc<dyn StreamPort>> {
        let inner = Arc::new(RexPort::new(self.endpoint.clone()?));
        Some(self.port_over(inner))
    }

    fn port_over(self: &Arc<Self>, inner: Arc<dyn StreamPort>) -> Arc<dyn StreamPort> {
        Arc::new(RexPanePort {
            host: Arc::clone(self),
            inner,
        })
    }

    /// The pane of this home whose terminal is `block`; the server is asked when the host
    /// does not know it.
    fn pane_of_terminal(&self, block: &str) -> Option<RexPane> {
        let known = |host: &RexHost| {
            let st = lock(&host.state);
            let found = st.blocks.iter().find(|(_, b)| b.as_str() == block);
            found.and_then(|(session, b)| RexPane::new(session, b))
        };
        known(self).or_else(|| {
            self.listed().ok()?;
            known(self)
        })
    }
}

/// Whether `name` can be set in a pane: not empty, no `=` and no NUL (Windows keeps per-drive
/// folders under names that start with `=`).
fn env_name_ok(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

/// Text a pane may be typed: not empty, at most [`SEND_TEXT_MAX`] bytes, no control character
/// and no leading `-` (the rule every host's panes keep).
fn typed_text(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= SEND_TEXT_MAX
        && !s.starts_with('-')
        && !s.chars().any(char::is_control)
}

/// The last `lines` lines of `text`, blank lines at its end left out.
fn last_lines(text: &str, lines: u32) -> String {
    let text = text.trim_end();
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines as usize);
    all[from..].join("\n")
}

fn pid_of(process: &Value) -> Option<u32> {
    process["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
}

/// A process's program as the terminal names it: its path, else its name.
fn image_of_process(process: &Value) -> Option<&str> {
    ["path", "name", "argv0"]
        .iter()
        .find_map(|k| process[*k].as_str().filter(|s| !s.is_empty()))
}

/// The processes between the terminal's foreground one and its shell, the foreground first.
fn foreground_chain(process: &Value) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::new();
    if process["foreground"].is_object() {
        out.push(&process["foreground"]);
    }
    out.extend(process["ancestors"].as_array().into_iter().flatten());
    out
}

/// A terminal's shell and foreground processes (`terminal.process`'s answer).
fn pane_processes(process: &Value) -> PaneProcesses {
    let mut pids: Vec<u32> = Vec::new();
    for pid in foreground_chain(process).into_iter().filter_map(pid_of) {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    PaneProcesses {
        shell_pid: pid_of(&process["child"]),
        pids,
    }
}

/// The agent kind a program name stands for, as herdr names kinds (`claude`, `codex`, `agy`).
fn kind_named(name: &str) -> Option<&'static str> {
    CliKind::ALL.into_iter().find_map(|cli| {
        let spec = cli.spec();
        let known = spec.binary.eq_ignore_ascii_case(name)
            || spec.herdr_kind.eq_ignore_ascii_case(name)
            || spec
                .herdr_agent_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(name));
        known.then_some(spec.herdr_kind)
    })
}

/// The status record of the terminal's own program: the one with no id, else the first.
fn root_record(status: &Value) -> Option<&Value> {
    let records = status["records"].as_array()?;
    records
        .iter()
        .find(|r| r["id"].is_null())
        .or_else(|| records.first())
}

/// The agent in a terminal and its status, from what the terminal says runs in it and what
/// its program last reported. `made_for` is the kind the pane was made for, when known.
///
/// An agent is there when a foreground process is an agent CLI's program; else, when
/// something besides the shell is in the foreground, the kind the pane was made for or the
/// one the status record names. The status is the record's (`error` counts as `idle`, as
/// the agent waits for the user again); an agent that has reported nothing yet is `idle`.
fn observe(process: &Value, status: &Value, made_for: Option<&str>) -> (Option<String>, String) {
    let chain = foreground_chain(process);
    let shell = pid_of(&process["child"]);
    let by_image = chain.iter().find_map(|p| {
        let image = image_of_process(p)?;
        CliKind::ALL
            .into_iter()
            .find(|cli| image_is_binary(image, cli.spec().binary))
            .map(|cli| cli.spec().herdr_kind)
    });
    let busy = chain
        .first()
        .and_then(|p| pid_of(p))
        .is_some_and(|pid| Some(pid) != shell);
    let record = root_record(status);
    let by_record = record.and_then(|r| {
        ["effective_app", "app"]
            .iter()
            .find_map(|k| r[*k].as_str().and_then(kind_named))
    });
    let agent = by_image.or(match busy {
        true => made_for.and_then(kind_named).or(by_record),
        false => None,
    });
    let state = match (&agent, record.and_then(|r| r["state"].as_str())) {
        (Some(_), Some("working")) => "working",
        (Some(_), Some("blocked")) => "blocked",
        (Some(_), Some("done")) => "done",
        _ => "idle",
    };
    (agent.map(str::to_owned), state.to_owned())
}

impl SessionHost for RexHost {
    fn rules(&self) -> &'static dyn PlatformRules {
        self.spec.rules
    }

    fn backend(&self) -> keitora_core::run::TerminalBackend {
        keitora_core::run::TerminalBackend::Rex
    }

    /// Connect to the running server. Nothing is started: with no server the start fails and
    /// says how to start one.
    fn start(&self) -> Result<HostStatus, HostError> {
        let revision = self.api.connect().map_err(|e| match unreachable(&e) {
            true => HostError::Down(format!(
                "no rex server answers ({e}); start it with `rex server start` and try again"
            )),
            false => HostError::Failed(format!("connect to the rex server: {e}")),
        })?;
        let ours = self
            .sessions()
            .map_err(|e| host_error("list the rex sessions", e))?;
        {
            let mut st = lock(&self.state);
            st.attached.clear();
            st.blocks.clear();
        }
        self.watch_connection();
        Ok(HostStatus {
            running: true,
            pid: self.server_pid(),
            version: Some(version_text(revision)),
            how: match ours.is_empty() {
                true => HostStart::Started,
                false => HostStart::Adopted,
            },
            restart_advised: false,
        })
    }

    fn status(&self) -> Result<HostStatus, HostError> {
        match self.api.connect() {
            Ok(revision) => Ok(HostStatus {
                running: true,
                pid: self.server_pid(),
                version: Some(version_text(revision)),
                how: HostStart::default(),
                restart_advised: false,
            }),
            Err(e) if unreachable(&e) => Ok(HostStatus::default()),
            Err(e) => Err(host_error("ask the rex server", e)),
        }
    }

    fn no_agent_shell(&self) -> Option<String> {
        self.spec
            .rules
            .agent_shell(&self.spec.shell, None, self.spec.utf8)
            .err()
    }

    fn create(
        &self,
        cwd: &Path,
        env: &[(String, OsString)],
        agent: Option<&Path>,
    ) -> Result<HostPane, HostError> {
        let rules = self.spec.rules;
        let cwd_s = cwd
            .to_str()
            .ok_or_else(|| refused("the cwd is not UTF-8"))?;
        if crate::server::agent::has_relative_part(cwd_s) {
            return Err(refused(format!("the cwd {cwd_s} has a relative part")));
        }
        let same = |p: &PathBuf| rules.same_path(&p.to_string_lossy(), cwd_s);
        if !self.spec.allowed.iter().any(same) {
            let home = self.spec.update_home.as_ref();
            if agent.is_some() || !home.is_some_and(same) {
                return Err(refused(format!("{cwd_s} is not the lane's worktree")));
            }
        }
        let pane_env =
            check_pane_env_against(&self.spec.pane_vars, env).map_err(crate::host::host_error)?;
        let mut front: Vec<String> = Vec::new();
        if let Some(dir) = self.spec.cli_dir.as_ref().and_then(|d| d.get(rules)) {
            front.push(dir.to_owned());
        }
        let made_for = match agent {
            None => None,
            Some(exe) => {
                let vetted =
                    vet_live_agent(rules.flavor(), &LIVE_AGENT_STEMS, exe, &self.spec.forbidden)
                        .map_err(|why| refused(format!("the agent {why}")))?;
                rules
                    .agent_shell(&self.spec.shell, Some(vetted.path), self.spec.utf8)
                    .map_err(refused)?;
                let dir = Path::new(vetted.path)
                    .parent()
                    .and_then(Path::to_str)
                    .ok_or_else(|| refused(format!("the agent {} has no folder", vetted.path)))?;
                front.push(dir.to_owned());
                Some((vetted.path.to_owned(), vetted.stem))
            }
        };
        let shell = self
            .spec
            .shell
            .to_str()
            .ok_or_else(|| refused("the shell's path is not UTF-8"))?;
        let mut options = json!({
            "shell": shell,
            "cwd": cwd_s,
            "env": self.pane_env(pane_env, agent.is_some()),
        });
        if !front.is_empty() {
            options["path_prepend"] = json!(front);
        }
        let label = session_label(&self.prefix, cwd);
        let payload = json!({
            "label": label,
            "initial_windows": [{"layout": {"block": {"flavor": SHELL_FLAVOR, "options": options}}}],
        });
        let reply = self
            .api
            .call("session.create", payload)
            .map_err(|e| host_error("create a rex session", e))?;
        let session = reply["session_id"].as_str().unwrap_or_default();
        let block = reply
            .pointer("/initial_windows/0/block_ids/0")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(pane) = RexHost::pane(session, block) else {
            if !session.is_empty() {
                let _ = self.destroy(session);
            }
            return Err(HostError::Failed("session.create named no terminal".into()));
        };
        let mut st = lock(&self.state);
        st.blocks.insert(session.to_owned(), block.to_owned());
        st.panes.insert(
            pane.pane_id.clone(),
            Tracked {
                cwd: Some(cwd.to_path_buf()),
                agent: made_for,
                ..Tracked::default()
            },
        );
        Ok(pane)
    }

    /// Type the agent's run line and Enter into the pane made for it.
    fn run_agent(&self, pane: &HostPane, exe: &Path, args: AgentArgs) -> Result<(), HostError> {
        let rules = self.spec.rules;
        let tail: Vec<&str> = args.words().iter().map(String::as_str).collect();
        let vetted = vet_live_agent(rules.flavor(), &LIVE_AGENT_STEMS, exe, &self.spec.forbidden)
            .map_err(|why| refused(format!("the agent {why}")))?;
        if !live_tail_ok(&vetted.stem, &tail) {
            return Err(refused(format!(
                "`{}` is not a tail {} takes",
                tail.join(" "),
                vetted.stem
            )));
        }
        rules
            .agent_shell(&self.spec.shell, Some(vetted.path), self.spec.utf8)
            .map_err(refused)?;
        let typed = rules.run_line(vetted.path, &tail).map_err(refused)?;
        let rex = RexPane::parse(&pane.pane_id)
            .ok_or_else(|| refused(format!("pane `{}` is not ours", pane.pane_id)))?;
        let same = lock(&self.state)
            .panes
            .get(&pane.pane_id)
            .and_then(|t| t.agent.as_ref())
            .is_some_and(|(path, _)| rules.same_path(path, vetted.path));
        if !same {
            return Err(refused(format!(
                "pane `{}` was not made for the agent {}",
                pane.pane_id, vetted.path
            )));
        }
        self.terminal(&rex, "write", json!({"data": format!("{typed}\r")}))
            .map_err(|e| host_error("type the agent's line", e))?;
        if let Some(t) = lock(&self.state).panes.get_mut(&pane.pane_id) {
            t.launched = Some(Instant::now());
        }
        Ok(())
    }

    fn close(&self, pane: &HostPane) -> Result<(), HostError> {
        let not_ours = || refused(format!("pane `{}` is not ours", pane.pane_id));
        let rex = RexPane::parse(&pane.pane_id).ok_or_else(not_ours)?;
        // The label is read again before anything ends: only a session of this home's does.
        let all = self
            .all_sessions()
            .map_err(|e| host_error("list the rex sessions", e))?;
        match all.iter().find(|(id, _)| id == rex.session()) {
            Some((_, true)) => self
                .destroy(rex.session())
                .map_err(|e| host_error("end the rex session", e)),
            Some((_, false)) => Err(not_ours()),
            // One the server no longer has counts as closed.
            None => {
                lock(&self.state).panes.remove(&pane.pane_id);
                Ok(())
            }
        }
    }

    fn list(&self) -> Result<Vec<HostPane>, HostError> {
        self.listed()
            .map_err(|e| host_error("list the rex sessions", e))
    }

    fn agents(&self) -> Result<Vec<AgentInfo>, HostError> {
        let fail = |e| host_error("read the rex terminals", e);
        let mut out = Vec::new();
        let mut present: Vec<String> = Vec::new();
        for session in self.sessions().map_err(fail)? {
            let known = lock(&self.state).blocks.get(&session).cloned();
            let block = match known {
                Some(b) => Some(b),
                None => match self.block_of(&session) {
                    Ok(b) => b,
                    Err(e) if gone(&e) => None,
                    Err(e) => return Err(fail(e)),
                },
            };
            let Some(rex) = block.and_then(|b| RexPane::new(&session, &b)) else {
                continue;
            };
            let read = self.terminal(&rex, "process", json!({})).and_then(|p| {
                let s = self.terminal(&rex, "program_status", json!({}))?;
                Ok((p, s))
            });
            let (process, status) = match read {
                Ok(both) => both,
                // The server answered and refused: the terminal is not what the host
                // remembers. The next pass asks the session for it again.
                Err(ControlError::Api(_)) => {
                    lock(&self.state).blocks.remove(&session);
                    continue;
                }
                Err(e) => return Err(fail(e)),
            };
            let pane_id = rex.pane_id().0;
            present.push(pane_id.clone());
            let mut st = lock(&self.state);
            let st = &mut *st;
            let t = st.panes.entry(pane_id.clone()).or_default();
            let made_for = t.agent.as_ref().map(|(_, stem)| stem.as_str());
            let now = observe(&process, &status, made_for);
            t.images = foreground_chain(&process)
                .into_iter()
                .chain([&process["child"]])
                .filter_map(|p| Some((pid_of(p)?, image_of_process(p)?.to_owned())))
                .collect();
            if now.0.is_some() {
                t.launched = None;
            }
            let launch_pending = t
                .launched
                .is_some_and(|at| at.elapsed() < self.tuning.launch_grace);
            if t.last.as_ref() != Some(&now) {
                if now.0.is_some() && now.1 == "working" {
                    t.worked = true;
                }
                let rests = now.0.is_some() && matches!(now.1.as_str(), "idle" | "done");
                // An agent that says it is done finished work even when no look caught it
                // working: a short turn fits between two looks.
                let says_done = now.1 == "done"
                    && t.last
                        .as_ref()
                        .is_some_and(|(agent, state)| agent.is_some() && state != "done");
                if rests && (t.worked || says_done) {
                    st.completions += 1;
                    t.completion = Some(st.completions);
                }
                if rests || now.0.is_none() {
                    t.worked = false;
                }
                t.seq += 1;
                t.last = Some(now.clone());
            }
            let cwd = t
                .cwd
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| process["child"]["cwd"].as_str().map(str::to_owned));
            out.push(AgentInfo {
                pane_id,
                terminal_id: rex.block().to_owned(),
                agent: now.0,
                agent_status: now.1,
                launch_pending,
                interactive_ready: None,
                screen_detection_skipped: false,
                completion_seq: t.completion,
                state_change_seq: t.seq,
                agent_session: None,
                revision: t.seq,
                name: None,
                cwd,
            });
        }
        lock(&self.state)
            .panes
            .retain(|id, t| present.contains(id) || t.last.is_none());
        Ok(out)
    }

    /// The saved panes this home still has on the server.
    fn adopt(&self, saved: &[HostPane]) -> Result<Vec<HostPane>, HostError> {
        let listed = self.list()?;
        let kept: Vec<HostPane> = saved
            .iter()
            .filter(|s| listed.contains(s))
            .cloned()
            .collect();
        let mut st = lock(&self.state);
        for pane in &kept {
            st.panes.entry(pane.pane_id.clone()).or_default();
        }
        Ok(kept)
    }

    /// End every session of this home's. The server itself is the user's and stays.
    fn stop(&self) -> Result<(), HostError> {
        self.watch.epoch.fetch_add(1, Ordering::SeqCst);
        let ours = match self.sessions() {
            Ok(ours) => ours,
            // No server, no sessions.
            Err(e) if unreachable(&e) => Vec::new(),
            Err(e) => return Err(host_error("list the rex sessions", e)),
        };
        let mut failed = None;
        for session in &ours {
            if let Err(e) = self.destroy(session) {
                failed.get_or_insert(e);
            }
        }
        *lock(&self.state) = State::default();
        match failed {
            Some(e) => Err(host_error("end a rex session", e)),
            None => Ok(()),
        }
    }

    fn exited(&self) -> Option<mpsc::Receiver<String>> {
        let (tx, rx) = mpsc::channel();
        let mut listeners = lock(&self.watch.listeners);
        match lock(&self.watch.gone).clone() {
            Some(why) => {
                let _ = tx.send(why);
            }
            None => listeners.push(tx),
        }
        Some(rx)
    }
}

impl RexHost {
    fn server_pid(&self) -> Option<u32> {
        let status = self.api.call("server.status", json!({})).ok()?;
        pid_of(&status)
    }
}

/// What the server says of its version: rex's welcome names its API revision, nothing else.
fn version_text(revision: u32) -> String {
    match revision {
        0 => "rex".to_owned(),
        n => format!("rex (API revision {n})"),
    }
}

impl PaneIo for RexHost {
    fn send_text(&self, pane: &HostPane, text: &str) -> Result<(), HostError> {
        if !typed_text(text) {
            return Err(refused("that text can't be typed into a pane"));
        }
        let rex = self.owned(pane)?;
        self.terminal(&rex, "write", json!({"data": text}))
            .map_err(|e| host_error("type into the pane", e))?;
        if let Some(t) = lock(&self.state).panes.get_mut(&pane.pane_id) {
            t.typed = Some(Instant::now());
        }
        Ok(())
    }

    fn send_keys(&self, pane: &HostPane, key: PaneKey) -> Result<(), HostError> {
        let data = match key {
            PaneKey::Enter => "\r",
            PaneKey::Escape => "\x1b",
            PaneKey::CtrlC => "\x03",
        };
        let rex = self.owned(pane)?;
        let typed = lock(&self.state)
            .panes
            .get_mut(&pane.pane_id)
            .and_then(|t| t.typed.take());
        if let (PaneKey::Enter, Some(at)) = (key, typed) {
            std::thread::sleep(self.tuning.enter_gap.saturating_sub(at.elapsed()));
        }
        self.terminal(&rex, "write", json!({"data": data}))
            .map(drop)
            .map_err(|e| host_error("press a key in the pane", e))
    }

    fn read(&self, pane: &HostPane, lines: u32) -> Result<String, HostError> {
        if !(1..=READ_LINES_MAX).contains(&lines) {
            return Err(refused(format!("{lines} is no line count to read")));
        }
        let rex = self.owned(pane)?;
        let text = self
            .screen(&rex)
            .map_err(|e| host_error("read the pane", e))?;
        Ok(last_lines(&text, lines))
    }

    fn processes(&self, pane: &HostPane) -> Result<PaneProcesses, HostError> {
        let rex = self.owned(pane)?;
        let process = self
            .terminal(&rex, "process", json!({}))
            .map_err(|e| host_error("read the pane's processes", e))?;
        if let Some(t) = lock(&self.state).panes.get_mut(&pane.pane_id) {
            t.images = foreground_chain(&process)
                .into_iter()
                .chain([&process["child"]])
                .filter_map(|p| Some((pid_of(p)?, image_of_process(p)?.to_owned())))
                .collect();
        }
        Ok(pane_processes(&process))
    }

    fn image_of(&self, pid: u32) -> Option<ProcessImage> {
        let image = match &self.images {
            Some(read) => read(pid),
            None => lock(&self.state)
                .panes
                .values()
                .find_map(|t| t.images.get(&pid).cloned()),
        };
        image.map(|image| ProcessImage { image })
    }
}

/// The rex host of the home `settings` run, for the lanes `lanes`: its panes start in this
/// system's shell and carry the home's variables. The server's address is the one the run was
/// given, else asked of `rex server status`, which starts nothing: with no server running
/// this fails.
pub fn rex_home_host(
    lanes: &crate::ServerLanes,
    settings: &keitora_core::run::RunSettings,
    exe: Option<&Path>,
) -> Result<RexHost, String> {
    let given = settings
        .homes
        .as_ref()
        .and_then(|h| h.rex_endpoint.as_deref());
    let endpoint = match given {
        Some(address) => Endpoint::parse(address).ok_or_else(|| {
            format!(
                "{} is no local rex address: {address}",
                keitora_core::run::env_names::REX_ENDPOINT
            )
        })?,
        None => Endpoint::local().map_err(|e| {
            format!("no rex server found ({e}); start it with `rex server start` and try again")
        })?,
    };
    RexHost::new(endpoint, rex_home_spec(lanes, settings, exe)?)
}

/// What [`rex_home_host`] gives its host.
pub(crate) fn rex_home_spec(
    lanes: &crate::ServerLanes,
    settings: &keitora_core::run::RunSettings,
    exe: Option<&Path>,
) -> Result<RexSpec, String> {
    let homes = settings
        .homes
        .as_ref()
        .ok_or("a run without a home has no terminal server")?;
    let rules = crate::server::platform::current();
    let vars = settings.spawn_env.pairs();
    let shell = rules.shell(vars)?;
    // A home whose panes take this process's environment (a Test home) gives it to each
    // pane: the rex server's own environment is the user's, which names their real home.
    let base_env = match homes.pane_env {
        keitora_core::run::PaneEnv::Stock => Vec::new(),
        keitora_core::run::PaneEnv::Process => vars
            .iter()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned())))
            .collect(),
    };
    #[cfg(windows)]
    let cli_dir = {
        let base = homes.managed_cli_base.clone();
        Some(CliDir::new(move || {
            crate::managed_cli::pane_cli_dir(base.clone())
        }))
    };
    #[cfg(not(windows))]
    let cli_dir = None;
    Ok(RexSpec {
        rules,
        tag: home_tag(&homes.data_dir),
        shell,
        utf8: crate::server::agent::says_utf8(vars),
        allowed: lanes.lanes.iter().map(|l| l.dir.clone()).collect(),
        update_home: Some(homes.user.home.clone()),
        // A lane runs the user's own CLI, never one in the app's install folder.
        forbidden: exe
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .into_iter()
            .collect(),
        base_env,
        pane_vars: lanes
            .pane_vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
        cli_dir,
    })
}

#[cfg(test)]
#[path = "rex_host_tests.rs"]
mod tests;
