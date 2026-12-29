//! The home's sessions on the user's own rex terminal server.
//!
//! [`RexHost`] is a [`SessionHost`] and a [`PaneIo`] over a rex server that already runs: it
//! connects, and never starts, stops or reconfigures that server. Each pane is one rex session
//! with one window and one shell terminal in it. A session is this home's when its label starts
//! with `keitora/<home tag>/`; nothing else on the server is read past its label or changed.
//!
//! rex reports no agent the way rex does, so [`RexHost::agents`] builds each pane's entry from
//! what the terminal says runs in it (`terminal.process`) and the status its program last
//! reported (`terminal.program_status`, which Keitora's hooks write).
//!
//! Those two answers are kept per pane and read again only when the server says they may have
//! changed: the connection is attached to each of the home's sessions, so it hears the
//! terminal's events (a status report, a change of foreground process, its program's exit) and
//! the session's end. A new connection, and events the client had to drop, put every pane in
//! doubt; so does [`RexTuning::refresh`] passing, which bounds how long a change the server
//! sent no event for can go unseen. Each change is passed on through
//! [`SessionHost::changes`], so the poll looks at once.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use keitora_core::agent_list::AgentInfo;
use keitora_rex::{ClientEvent, ControlError, Endpoint, RexClient, RexPane, RexPort};
use keitora_tasks::CliKind;
use keitora_term::stream::{Link, LinkError, PaneId, Size, StreamPort};
use serde_json::{json, Map, Value};

use crate::sessions::host::{AgentArgs, HostStart};
use crate::sessions::pane_io::{image_is_binary, PaneKey, PaneProcesses, ProcessImage};
use crate::sessions::rules::agent::{live_tail_ok, vet_live_agent, CliDir, LIVE_AGENT_STEMS};
use crate::sessions::rules::pane::{
    check_pane_env_against, AGENT_MARKER, READ_LINES_MAX, SEND_TEXT_MAX,
};
use crate::sessions::rules::platform::PlatformRules;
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
    /// [`RexApi::call`] that waits at most `wait` for the answer, where the API can.
    fn call_within(
        &self,
        method: &str,
        payload: Value,
        _wait: Duration,
    ) -> Result<Value, ControlError> {
        self.call(method, payload)
    }
    /// Whether the connection ended within `wait` (or none was ever opened).
    fn closed_within(&self, wait: Duration) -> bool;
    /// What the connection brings from now on: each connection made and every event the
    /// server sends on it. `None` from an API that tells nothing: every pane is then read
    /// again each time it is asked about.
    fn events(&self) -> Option<mpsc::Receiver<ClientEvent>> {
        None
    }
}

impl RexApi for RexClient {
    fn connect(&self) -> Result<u32, ControlError> {
        RexClient::connect(self, CONNECT_WAIT)
    }

    fn call(&self, method: &str, payload: Value) -> Result<Value, ControlError> {
        RexClient::call(self, method, payload, CALL_WAIT)
    }

    fn call_within(
        &self,
        method: &str,
        payload: Value,
        wait: Duration,
    ) -> Result<Value, ControlError> {
        RexClient::call(self, method, payload, wait)
    }

    fn closed_within(&self, wait: Duration) -> bool {
        RexClient::closed_within(self, wait)
    }

    fn events(&self) -> Option<mpsc::Receiver<ClientEvent>> {
        Some(RexClient::events(self))
    }
}

/// The file in a home's data folder that keeps its tag.
const HOME_ID_FILE: &str = "home-id";

/// The file in a home's data folder that names the run of the rex server the home last
/// connected to: the `instance_id` of its `server.status`.
pub const SERVER_MARK_FILE: &str = "rex-server";

/// The tag of the home whose data folder is `data_dir`: made at random the first time and
/// kept in the folder, so no two homes share one, whatever machines and folders they are on.
/// A home whose folder cannot keep it falls back to the tag its folder's text gives
/// ([`path_tag`]), which is the same on every run.
///
/// A file with nothing in it is a write that never finished (a full disk, a run ended
/// between making the file and filling it): it is filled now. A file that holds something
/// else is not believed and not touched, and the folder's tag stands in. Either way the
/// sessions made under the tag the file once held belong to no home any more: nothing lists
/// or ends them, since no home may claim sessions by a tag it cannot show is its own.
pub fn home_tag(data_dir: &Path) -> String {
    let file = data_dir.join(HOME_ID_FILE);
    let stored = |file: &Path| {
        let text = std::fs::read_to_string(file).ok()?;
        let tag = text.trim();
        tag_ok(tag).then(|| tag.to_owned())
    };
    if let Some(tag) = stored(&file) {
        return tag;
    }
    let fresh = format!("r{:024x}", rand::random::<u128>() >> 32);
    let _ = std::fs::create_dir_all(data_dir);
    let empty = std::fs::read(&file).is_ok_and(|b| b.iter().all(u8::is_ascii_whitespace));
    if empty {
        // Filled through a file of its own and a rename, so no run reads half a tag. Two
        // runs filling it at once both end with the one the file then holds.
        let part = data_dir.join(format!("{HOME_ID_FILE}.{}.part", std::process::id()));
        let filled = std::fs::write(&part, &fresh).and_then(|()| std::fs::rename(&part, &file));
        if filled.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        return stored(&file).unwrap_or_else(|| path_tag(data_dir));
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, fresh.as_bytes()));
    match written {
        Ok(()) => fresh,
        // Another run of this home wrote it first, or the folder takes no file.
        Err(_) => stored(&file).unwrap_or_else(|| path_tag(data_dir)),
    }
}

/// The tag a home had before it kept one of its own: its data folder's text decides
/// (separators and letter case folded), never what is on disk. Sessions an earlier version
/// made on this machine carry it, and are still this home's.
pub fn path_tag(data_dir: &Path) -> String {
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
    matches!(
        e,
        ControlError::Io(_) | ControlError::Refused(_) | ControlError::Closed
    )
}

/// Whether the server may have carried the call out though no answer to it came.
fn maybe_done(e: &ControlError) -> bool {
    matches!(e, ControlError::Closed | ControlError::TimedOut)
}

fn host_error(what: &str, e: ControlError) -> HostError {
    let text = format!("{what}: {e}");
    match e {
        ControlError::Io(_) | ControlError::Refused(_) | ControlError::Closed => {
            HostError::Down(text)
        }
        _ => HostError::Failed(text),
    }
}

/// What a create says when the host answered `status` for the lane's folder: a line for a
/// folder that is not there or is a file, nothing for any other answer.
pub(crate) fn folder_refusal(folder: &str, status: &str) -> Option<String> {
    match status {
        "missing" => Some(format!(
            "{folder} does not exist on the host: nothing was started"
        )),
        "not_dir" => Some(format!(
            "{folder} is a file on the host, not a folder: nothing was started"
        )),
        _ => None,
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
    /// Tags this home's sessions on this server may also carry: the one an earlier version
    /// gave it ([`path_tag`]). Sessions under them are the home's; new ones get `tag`.
    pub earlier_tags: Vec<String>,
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
    /// Where the host notes which run of the server it last connected to
    /// ([`SERVER_MARK_FILE`] in the home's data folder), so a server that started again is
    /// told from one that kept running. `None` notes nothing and every server found with
    /// this home's sessions counts as the one that made them.
    pub server_mark: Option<PathBuf>,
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
    /// How long a pane's terminal and what it said of itself are believed without an event:
    /// after it they are read again. The server sends an event for every change the host
    /// reads (found by trying it), so this only bounds the harm of one that never arrived;
    /// at two calls a pane it costs nothing worth saving.
    pub(crate) refresh: Duration,
}

impl Default for RexTuning {
    fn default() -> RexTuning {
        RexTuning {
            poll: Duration::from_secs(1),
            retries: 5,
            retry_wait: Duration::from_secs(1),
            launch_grace: Duration::from_secs(15),
            enter_gap: Duration::from_millis(300),
            refresh: Duration::from_secs(30),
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

/// What a session's terminal last said of itself.
#[derive(Clone, Debug)]
struct Facts {
    process: Value,
    status: Value,
    at: Instant,
    /// [`State::mark`] of the session, taken before the two were asked for.
    mark: (u64, u64),
}

#[derive(Default)]
struct State {
    panes: HashMap<String, Tracked>,
    /// The sessions this connection is attached to, as far as the host knows.
    attached: HashSet<String>,
    /// Each known session's terminal.
    blocks: HashMap<String, String>,
    /// When each session was last asked for its terminal.
    verified: HashMap<String, Instant>,
    /// This home's sessions as last listed, and when; `None` once the list is in doubt.
    ours: Vec<String>,
    listed_at: Option<Instant>,
    /// What each session's terminal last said of itself.
    facts: HashMap<String, Facts>,
    /// Bumped, by session, by each event that may have changed its terminal's answers.
    changed: HashMap<String, u64>,
    /// Bumped by whatever may have changed every session's.
    changed_all: u64,
    /// Counts the sessions this host made: a list asked for before one was made lacks it.
    made: u64,
    /// Counts finished work across the panes.
    completions: u64,
}

impl State {
    /// A session's place in the stream of changes: its facts hold while this does.
    fn mark(&self, session: &str) -> (u64, u64) {
        (
            self.changed.get(session).copied().unwrap_or(0),
            self.changed_all,
        )
    }

    fn knows(&self, session: &str) -> bool {
        self.blocks.contains_key(session) || self.ours.iter().any(|s| s == session)
    }

    /// Forget everything kept of `session`.
    fn drop_session(&mut self, session: &str) {
        self.attached.remove(session);
        self.blocks.remove(session);
        self.verified.remove(session);
        self.facts.remove(session);
        self.changed.remove(session);
        self.ours.retain(|s| s != session);
        self.panes
            .retain(|id, _| RexPane::parse(id).is_none_or(|p| p.session() != session));
    }

    /// Put everything in doubt: a new connection is attached to nothing, and what the
    /// server sent meanwhile was not heard.
    fn doubt_all(&mut self) {
        self.changed_all += 1;
        self.listed_at = None;
        self.verified.clear();
    }

    /// Take in one thing the connection brought. `true` when the host's answers may have
    /// changed by it.
    fn hear(&mut self, event: &ClientEvent) -> bool {
        let event = match event {
            ClientEvent::Connected => {
                self.attached.clear();
                self.doubt_all();
                return true;
            }
            // The server kept this client through the drop, attachments and all; only what
            // it sent meanwhile was not heard.
            ClientEvent::Resumed | ClientEvent::Missed => {
                self.doubt_all();
                return true;
            }
            ClientEvent::Event(event) => event,
        };
        let Some(session) = event.payload["session_id"].as_str() else {
            return false;
        };
        if !self.knows(session) {
            // A session another client made may be this home's: the list is asked again.
            if event.kind == "session_created" {
                self.listed_at = None;
            }
            return false;
        }
        match event.kind.as_str() {
            "session_destroyed" => {
                self.drop_session(session);
                self.listed_at = None;
                true
            }
            "session_event" => {
                let inner = &event.payload["event"];
                match inner["type"].as_str() {
                    // A terminal's own event. Three change what the host reads: what its
                    // program reported, its foreground process, and its shell's exit. The
                    // rest (a title an agent redraws many times a second, a bell, a copy)
                    // change nothing, and must not have the pane read again.
                    Some("block_event") => {
                        let name = inner["payload"]["name"].as_str().unwrap_or_default();
                        let told = ["program_status_changed", "process_changed", "child_exited"];
                        if !told.contains(&name) {
                            return false;
                        }
                        *self.changed.entry(session.to_owned()).or_default() += 1;
                        // A shell that ended takes its terminal with it.
                        if name == "child_exited" {
                            self.verified.remove(session);
                        }
                        true
                    }
                    // The terminal is gone: the session is asked for it again.
                    Some("block_closed") => {
                        self.blocks.remove(session);
                        self.verified.remove(session);
                        self.facts.remove(session);
                        self.listed_at = None;
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// The receivers of [`SessionHost::changes`].
type Wakers = Arc<Mutex<Vec<mpsc::Sender<()>>>>;

/// Hear `events` into `state` until the host is gone, telling `wakers` of each change.
fn listen(
    events: mpsc::Receiver<ClientEvent>,
    state: std::sync::Weak<Mutex<State>>,
    wakers: Wakers,
    look: Duration,
) {
    loop {
        let event = match events.recv_timeout(look) {
            Ok(event) => Some(event),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let Some(state) = state.upgrade() else {
            return;
        };
        let Some(event) = event else {
            continue;
        };
        let changed = lock(&state).hear(&event);
        if changed {
            lock(&wakers).retain(|tx| tx.send(()).is_ok());
        }
    }
}

/// Whether the server that answers is another run than the one the note in `mark` names.
/// Nothing is written: the start that follows notes the new run. No note, a note that cannot
/// be read, a server that does not answer and one that names no run all say no.
fn another_run(api: &dyn RexApi, mark: Option<&Path>) -> bool {
    let Some(before) = mark
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
    else {
        return false;
    };
    api.call("server.status", json!({}))
        .ok()
        .and_then(|status| status["instance_id"].as_str().map(str::to_owned))
        .filter(|id| !id.is_empty())
        .is_some_and(|now| now != before)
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
    /// Every prefix that makes a session this home's: `prefix`, then the earlier tags'.
    prefixes: Vec<String>,
    /// The `host_id` the server must name; `None` for this machine's own.
    expected_host: Option<String>,
    state: Arc<Mutex<State>>,
    /// Whether the server's events are heard: without them nothing kept is believed.
    hears: bool,
    wakers: Wakers,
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
    Some(Box::new(crate::sessions::rules::winproc::running_image))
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
        let tags = || std::iter::once(&spec.tag).chain(&spec.earlier_tags);
        if let Some(bad) = tags().find(|t| !tag_ok(t)) {
            return Err(format!("`{bad}` is no home tag"));
        }
        let prefix = label_prefix(&spec.tag);
        let prefixes = tags().map(|tag| label_prefix(tag)).collect();
        let state: Arc<Mutex<State>> = Arc::default();
        let wakers = Wakers::default();
        // Listening from before the first connection, so nothing it brings is missed.
        let hears = match api.events() {
            None => false,
            Some(events) => {
                let (weak, tell, look) = (Arc::downgrade(&state), wakers.clone(), tuning.poll);
                std::thread::Builder::new()
                    .name("keitora-rex-events".into())
                    .spawn(move || listen(events, weak, tell, look))
                    .map_err(|e| format!("start the rex event listener: {e}"))?;
                true
            }
        };
        Ok(RexHost {
            api,
            endpoint: None,
            spec,
            prefix,
            prefixes,
            expected_host: None,
            state,
            hears,
            wakers,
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
                    .is_some_and(|l| self.prefixes.iter().any(|p| l.starts_with(p)));
                Some((s["session_id"].as_str()?.to_owned(), ours))
            })
            .collect())
    }

    /// The ids of this home's sessions, asked of the server.
    fn sessions(&self) -> Result<Vec<String>, ControlError> {
        let (asked, made) = (Instant::now(), lock(&self.state).made);
        let all = self.all_sessions()?;
        let ours: Vec<String> = all
            .into_iter()
            .filter_map(|(id, ours)| ours.then_some(id))
            .collect();
        let mut st = lock(&self.state);
        if st.made != made {
            // A session made meanwhile may be missing from this list: nothing is kept or
            // forgotten by it, and the next look asks again.
            st.listed_at = None;
            return Ok(ours);
        }
        let gone: Vec<String> = (st.blocks.keys())
            .filter(|s| !ours.contains(s))
            .cloned()
            .collect();
        for session in gone {
            st.drop_session(&session);
        }
        st.ours = ours.clone();
        st.listed_at = Some(asked);
        Ok(ours)
    }

    /// Whether something read at `at` is still believed.
    fn fresh(&self, at: Instant) -> bool {
        self.hears && at.elapsed() < self.tuning.refresh
    }

    /// This home's sessions: the last list while it is believed, else asked again.
    fn known_sessions(&self) -> Result<Vec<String>, ControlError> {
        {
            let st = lock(&self.state);
            if st.listed_at.is_some_and(|at| self.fresh(at)) {
                return Ok(st.ours.clone());
            }
        }
        self.sessions()
    }

    /// The terminal of `session`: the one last found while that is believed, else asked
    /// again. Asking attaches the connection to the session, so its events are heard.
    fn known_block(&self, session: &str) -> Result<Option<String>, ControlError> {
        {
            let st = lock(&self.state);
            let believed = (st.verified.get(session)).is_some_and(|&at| self.fresh(at))
                && st.attached.contains(session);
            if let (true, Some(block)) = (believed, st.blocks.get(session)) {
                return Ok(Some(block.clone()));
            }
        }
        self.block_of(session)
    }

    /// What `pane`'s terminal says runs in it and what its program reported: the answers
    /// last read while no event has put them in doubt, else read again.
    fn facts(&self, pane: &RexPane) -> Result<(Value, Value), ControlError> {
        let mark = {
            let st = lock(&self.state);
            let mark = st.mark(pane.session());
            if let Some(f) = st.facts.get(pane.session()) {
                if f.mark == mark && self.fresh(f.at) && st.attached.contains(pane.session()) {
                    return Ok((f.process.clone(), f.status.clone()));
                }
            }
            mark
        };
        let at = Instant::now();
        let process = self.terminal(pane, "process", json!({}))?;
        let status = self.terminal(pane, "program_status", json!({}))?;
        lock(&self.state).facts.insert(
            pane.session().to_owned(),
            Facts {
                process: process.clone(),
                status: status.clone(),
                at,
                mark,
            },
        );
        Ok((process, status))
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
            Some(b) => {
                st.blocks.insert(session.to_owned(), b.clone());
                st.verified.insert(session.to_owned(), Instant::now());
            }
            None => {
                st.blocks.remove(session);
                st.verified.remove(session);
                st.facts.remove(session);
            }
        };
        Ok(block)
    }

    /// End `session`; one already gone counts as ended.
    fn destroy(&self, session: &str) -> Result<(), ControlError> {
        let payload = json!({"session_id": session, "undoable": false});
        let out = self
            .attach(session)
            .and_then(|()| self.api.call("session.destroy", payload));
        lock(&self.state).drop_session(session);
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
        let made = lock(&self.state).made;
        let mut out = Vec::new();
        for session in self.sessions()? {
            match self.known_block(&session) {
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
        // A pane made while the list was asked for is not in it, and is not forgotten.
        if st.made == made {
            st.panes
                .retain(|id, _| out.iter().any(|p| &p.pane_id == id));
        }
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
        let mark = self.spec.server_mark.clone();
        let spawned = std::thread::Builder::new()
            .name("keitora-rex-watch".into())
            .spawn(move || {
                let current = || watch.epoch.load(Ordering::SeqCst) == epoch;
                let tell = |why: &str| {
                    *lock(&watch.gone) = Some(why.to_owned());
                    for tx in lock(&watch.listeners).drain(..) {
                        let _ = tx.send(why.to_owned());
                    }
                };
                while current() {
                    let closed = api.closed_within(tuning.poll);
                    // A server that stopped and started again answers at the same address
                    // with the sessions back as empty shells. To the sessions that is a
                    // server that went away: the start that follows ends what it restored
                    // and every lane resumes once. It is looked for whether or not the
                    // connection was seen to close, since the client takes a new one up
                    // by itself.
                    if current() && another_run(api.as_ref(), mark.as_deref()) {
                        tell("the rex server started again");
                        return;
                    }
                    if !closed {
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
                    tell("the rex server went away");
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
        let fold = self.spec.rules.flavor() == crate::sessions::rules::agent::Flavor::Windows;
        let mut out: Vec<(String, String)> = Vec::new();
        let marker = agent.then(|| (AGENT_MARKER.0.to_owned(), AGENT_MARKER.1.to_owned()));
        let server = (
            keitora_core::run::env_names::TERMINAL.to_owned(),
            "rex".to_owned(),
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
        let endpoint = self.endpoint.clone()?;
        let inner = Arc::new(match &self.expected_host {
            Some(host_id) => RexPort::for_host(endpoint, host_id),
            None => RexPort::new(endpoint),
        });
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

/// The agent kind a program name stands for, as rex names kinds (`claude`, `codex`, `agy`).
fn kind_named(name: &str) -> Option<&'static str> {
    CliKind::ALL.into_iter().find_map(|cli| {
        let spec = cli.spec();
        let known = spec.binary.eq_ignore_ascii_case(name)
            || spec.agent_name.eq_ignore_ascii_case(name)
            || spec
                .reported_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(name));
        known.then_some(spec.agent_name)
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
            .map(|cli| cli.spec().agent_name)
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

    /// Connect to the running server. Nothing is started: with no server the start fails and
    /// says how to start one.
    fn start(&self) -> Result<HostStatus, HostError> {
        let revision = self.api.connect().map_err(|e| match unreachable(&e) {
            true => HostError::Down(format!(
                "no rex server answers ({e}); start it with `rex server start` and try again"
            )),
            false => HostError::Failed(format!("connect to the rex server: {e}")),
        })?;
        let mut ours = self
            .sessions()
            .map_err(|e| host_error("list the rex sessions", e))?;
        if self.server_ran_anew() {
            // A rex server that starts again restores its sessions under the ids they had,
            // each as a new shell in the old folder with no program in it. Kept, they would
            // pass for panes whose agents still run and nothing would resume. They are
            // ended here, so the start reads as a new server's and every lane resumes in a
            // pane of its own: one agent a conversation, whatever the server brought back.
            for session in &ours {
                self.destroy(session).map_err(|e| {
                    host_error("end a session the restarted rex server restored", e)
                })?;
            }
            ours.clear();
        }
        {
            let mut st = lock(&self.state);
            st.attached.clear();
            st.blocks.clear();
            st.facts.clear();
            st.doubt_all();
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
        if crate::sessions::rules::agent::has_relative_part(cwd_s) {
            return Err(refused(format!("the cwd {cwd_s} has a relative part")));
        }
        let same = |p: &PathBuf| rules.same_path(&p.to_string_lossy(), cwd_s);
        if !self.spec.allowed.iter().any(same) {
            let home = self.spec.update_home.as_ref();
            if agent.is_some() || !home.is_some_and(same) {
                return Err(refused(format!("{cwd_s} is not the lane's worktree")));
            }
        }
        let pane_env = check_pane_env_against(&self.spec.pane_vars, env)
            .map_err(|why| HostError::Refused(format!("refused: {why}")))?;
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
            "idempotency_key": self.launch_key(),
            "initial_windows": [{"layout": {"block": {"flavor": SHELL_FLAVOR, "options": options}}}],
        });
        let reply = match self.api.call("session.create", payload.clone()) {
            // The answer was lost, and the server may have made the session all the same.
            // Sent again with its key, the call makes nothing new and brings the answer the
            // first one had; a server that never got the first makes the session now.
            Err(e) if maybe_done(&e) => self.api.call("session.create", payload),
            other => other,
        }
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
        st.made += 1;
        st.blocks.insert(session.to_owned(), block.to_owned());
        if !st.ours.iter().any(|s| s == session) {
            st.ours.push(session.to_owned());
        }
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
        for session in self.known_sessions().map_err(fail)? {
            let block = match self.known_block(&session) {
                Ok(b) => b,
                Err(e) if gone(&e) => None,
                Err(e) => return Err(fail(e)),
            };
            let Some(rex) = block.and_then(|b| RexPane::new(&session, &b)) else {
                continue;
            };
            let (process, status) = match self.facts(&rex) {
                Ok(both) => both,
                // The server answered and refused: the terminal is not what the host
                // remembers. The next pass asks the session for it again.
                Err(ControlError::Api(_)) => {
                    let mut st = lock(&self.state);
                    st.blocks.remove(&session);
                    st.verified.remove(&session);
                    st.facts.remove(&session);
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

    fn changes(&self) -> Option<mpsc::Receiver<()>> {
        if !self.hears {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        lock(&self.wakers).push(tx);
        Some(rx)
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

/// The folder's own name in `folder`, a path in another machine's form: what follows its last
/// `/` or `\`.
fn remote_folder_name(folder: &str) -> &str {
    let trimmed = folder.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
}

/// Whether `folder` can be a terminal's folder on another machine: an absolute path in either
/// system's form, of printable characters, with no relative part.
fn remote_folder_ok(folder: &str) -> bool {
    let bytes = folder.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    (folder.starts_with('/') || folder.starts_with("\\\\") || drive)
        && folder.len() <= 1024
        && !folder.chars().any(char::is_control)
        && !folder
            .split(['/', '\\'])
            .any(|part| part == "." || part == "..")
}

impl RexHost {
    /// A host for this home's sessions on another machine's rex server: the one at `endpoint`
    /// that names `host_id`, and no other. Its panes start in that machine's own shell and
    /// environment; nothing of this machine's (a path, a shell, a variable) is given to it.
    pub fn remote(endpoint: Endpoint, host_id: &str, tag: &str) -> Result<RexHost, String> {
        let api = Arc::new(RexClient::for_host(endpoint.clone(), host_id));
        let spec = RexSpec {
            rules: crate::sessions::rules::platform::current(),
            tag: tag.to_owned(),
            earlier_tags: Vec::new(),
            server_mark: None,
            shell: PathBuf::new(),
            utf8: false,
            allowed: Vec::new(),
            update_home: None,
            forbidden: Vec::new(),
            base_env: Vec::new(),
            pane_vars: Vec::new(),
            cli_dir: None,
        };
        // No program on another machine is read from this one's process table.
        let mut host = RexHost::with_api(api, spec, None, RexTuning::default())?;
        host.endpoint = Some(endpoint);
        host.expected_host = Some(host_id.to_owned());
        Ok(host)
    }

    /// Asks for the connection, making it when there is none: the server's API revision, or
    /// why it cannot be talked to (another machine answering among the reasons).
    pub fn probe(&self) -> Result<u32, ControlError> {
        self.api.connect()
    }

    /// [`RexHost::probe`], and then one small question the server must answer within `wait`.
    /// A connection that is still open and has gone silent fails this long before its own
    /// pings give it up.
    pub fn answers_within(&self, wait: Duration) -> Result<u32, ControlError> {
        let revision = self.api.connect()?;
        self.api.call_within("server.status", json!({}), wait)?;
        Ok(revision)
    }

    /// [`RexHost::answers_within`] that also gives which run of the server answered: the
    /// `instance_id` of its status, `None` from a server that names none.
    pub fn run_within(&self, wait: Duration) -> Result<Option<String>, ControlError> {
        self.api.connect()?;
        let status = self.api.call_within("server.status", json!({}), wait)?;
        Ok(status["instance_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned))
    }

    /// Whether this host's server is another machine's.
    pub fn is_remote(&self) -> bool {
        self.expected_host.is_some()
    }

    /// A pane in `folder` on the host's machine, a path in that machine's own form, for the
    /// agent `agent` to run in. The server opens a terminal in its own default folder when
    /// `folder` does not exist, and says nothing: so the host is asked whether the folder is
    /// there, and a terminal that started somewhere else is closed and the create refused.
    /// A host that cannot say (an earlier server) keeps the terminal.
    pub fn create_remote(&self, folder: &str, agent: CliKind) -> Result<HostPane, HostError> {
        if !self.is_remote() {
            return Err(refused("this host is this machine's own"));
        }
        if !remote_folder_ok(folder) {
            return Err(refused(format!("{folder} is no folder on a host")));
        }
        let label = {
            let name: String = remote_folder_name(folder)
                .chars()
                .map(|c| if c.is_control() || c == '/' { '_' } else { c })
                .collect();
            let name = if name.is_empty() { "pane" } else { &name };
            let room = LABEL_MAX.saturating_sub(self.prefix.chars().count());
            let cut: String = name.chars().take(room).collect();
            format!("{}{cut}", self.prefix)
        };
        let env = json!({ keitora_core::run::env_names::TERMINAL: "rex" });
        let payload = json!({
            "label": label,
            "idempotency_key": self.launch_key(),
            "initial_windows": [{"layout": {"block": {"flavor": SHELL_FLAVOR,
                "options": {"cwd": folder, "env": env}}}}],
        });
        let reply = match self.api.call("session.create", payload.clone()) {
            Err(e) if maybe_done(&e) => self.api.call("session.create", payload),
            other => other,
        }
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
        if let Some(why) = self.folder_absent(&pane, folder) {
            let _ = self.destroy(session);
            return Err(refused(why));
        }
        let command = agent.spec().binary.to_owned();
        let mut st = lock(&self.state);
        st.made += 1;
        st.blocks.insert(session.to_owned(), block.to_owned());
        if !st.ours.iter().any(|s| s == session) {
            st.ours.push(session.to_owned());
        }
        st.panes.insert(
            pane.pane_id.clone(),
            Tracked {
                agent: Some((command, agent.spec().agent_name.to_owned())),
                ..Tracked::default()
            },
        );
        Ok(pane)
    }

    /// Why `folder` is no folder on the host, as the host's own terminal sees it; `None`
    /// when it is one, and when the host does not say.
    fn folder_absent(&self, pane: &HostPane, folder: &str) -> Option<String> {
        let rex = RexPane::parse(&pane.pane_id)?;
        let reply = self
            .terminal(&rex, "list_dir", json!({"path": folder, "limit": 1}))
            .ok()?;
        folder_refusal(folder, reply["status"].as_str()?)
    }

    /// Type the agent's command and Enter into the pane [`RexHost::create_remote`] made for
    /// it: the agent's own name alone, which the host's shell finds on its `PATH`. No path
    /// and no argument of this machine's goes with it.
    pub fn run_remote_agent(&self, pane: &HostPane) -> Result<(), HostError> {
        let not_ours = || refused(format!("pane `{}` is not ours", pane.pane_id));
        let rex = RexPane::parse(&pane.pane_id).ok_or_else(not_ours)?;
        let command = lock(&self.state)
            .panes
            .get(&pane.pane_id)
            .and_then(|t| t.agent.as_ref())
            .map(|(command, _)| command.clone())
            .ok_or_else(|| refused(format!("pane `{}` was made for no agent", pane.pane_id)))?;
        self.terminal(&rex, "write", json!({"data": format!("{command}\r")}))
            .map_err(|e| host_error("type the agent's line", e))?;
        if let Some(t) = lock(&self.state).panes.get_mut(&pane.pane_id) {
            t.launched = Some(Instant::now());
        }
        Ok(())
    }

    /// A key no other create of any home has: the server takes a repeat of a create for the
    /// same create by it.
    fn launch_key(&self) -> String {
        static CREATES: AtomicU64 = AtomicU64::new(0);
        let n = CREATES.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let nanos = now.map_or(0, |d| d.as_nanos());
        format!("{}{}-{nanos}-{n}", self.prefix, std::process::id())
    }

    /// Whether the server is another run than the one this home last connected to, by the
    /// note in [`RexSpec::server_mark`]; the note then names this run. A home with no note
    /// yet, a server that names no run and a note that cannot be read or written all say no:
    /// the sessions found are then taken as they are.
    fn server_ran_anew(&self) -> bool {
        let Some(file) = &self.spec.server_mark else {
            return false;
        };
        let Some(now) = self
            .api
            .call("server.status", json!({}))
            .ok()
            .and_then(|status| status["instance_id"].as_str().map(str::to_owned))
            .filter(|id| !id.is_empty())
        else {
            return false;
        };
        let before = std::fs::read_to_string(file)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        if before.as_deref() == Some(now.as_str()) {
            return false;
        }
        let tmp = file.with_extension("tmp");
        let noted = std::fs::write(&tmp, &now).and_then(|()| std::fs::rename(&tmp, file));
        if let Err(e) = noted {
            eprintln!("keitora-app: could not note the rex server's run: {e}");
            return false;
        }
        before.is_some()
    }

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
        // Counted from the server's answer, not from when the text was sent: the gap an
        // Enter keeps is then one between two writes at the server, however long the way
        // there is.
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

/// Where the rex server of the home `homes` listens: the address the run was given, else the
/// one `rex server status` names, which starts nothing. A home that may not ask
/// ([`keitora_core::run::Homes::rex_lookup`]) and was given no address has none.
pub fn rex_home_endpoint(homes: &keitora_core::run::Homes) -> Result<Endpoint, String> {
    Ok(match homes.rex_endpoint.as_deref() {
        Some(address) => Endpoint::parse(address).ok_or_else(|| {
            format!(
                "{} is no local rex address: {address}",
                keitora_core::run::env_names::REX_ENDPOINT
            )
        })?,
        // A home under a root of its own (a Test home) never finds the machine's server by
        // itself: its sessions go only where its launch says.
        None if !homes.rex_lookup => {
            return Err(format!(
                "this home's launch names no rex server: set {} to the address `rex server \
                 status` prints",
                keitora_core::run::env_names::REX_ENDPOINT
            ))
        }
        // With no server running this is where one would listen: the host connects once it
        // starts.
        None => Endpoint::local_or_expected().map_err(|e| {
            format!("no rex server found ({e}); start it with `rex server start` and try again")
        })?,
    })
}

/// The rex host of the home `settings` run, for the lanes `lanes`: its panes start in this
/// system's shell and carry the home's variables. The server's address is the one the run was
/// given, else asked of `rex server status`, which starts nothing: with no server running
/// the host is for the address one would listen at, and connects once it does. A home that may not ask ([`keitora_core::run::Homes::rex_lookup`]) and was
/// given no address fails too.
pub fn rex_home_host(
    lanes: &crate::ServerLanes,
    settings: &keitora_core::run::RunSettings,
    exe: Option<&Path>,
) -> Result<RexHost, String> {
    let homes = settings
        .homes
        .as_ref()
        .ok_or("a run without a home has no terminal server")?;
    let endpoint = rex_home_endpoint(homes)?;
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
    let rules = crate::sessions::rules::platform::current();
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
    // On a Mac the folder is the run's own, whose `keitora` links to the shipped CLI.
    #[cfg(target_os = "macos")]
    let cli_dir = {
        let data_dir = homes.data_dir.clone();
        Some(CliDir::new(move || {
            crate::managed_cli::pane_cli_dir_for_data(&data_dir)
        }))
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let cli_dir = None;
    Ok(RexSpec {
        rules,
        tag: home_tag(&homes.data_dir),
        earlier_tags: vec![path_tag(&homes.data_dir)],
        server_mark: Some(homes.data_dir.join(SERVER_MARK_FILE)),
        shell,
        utf8: crate::sessions::rules::agent::says_utf8(vars),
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
