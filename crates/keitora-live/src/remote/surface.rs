//! The hosts and their lanes behind the app's Surfaces.
//!
//! A used host shows as a group of its own in the rail, keyed by
//! [`keitora_surfaces::hosts::host_key`], and each remote lane as a lane of that group. The
//! wrappers here sit over the home's own Surfaces: a call that names a host's group is
//! answered from [`RemoteHosts`], or refused with [`unavailable`] when it needs the host's
//! disk; every other call goes on to the home unchanged. No call for a host's group reaches
//! the registry, git, the task store or a local file.
//!
//! This has been run only against a test server on the same machine, never over a network.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{self, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use keitora_surfaces::diff::{DiffBase, DiffBaseInfo, DiffFileSummary, FileDiff, FileDiffQuery};
use keitora_surfaces::hosts::{check_folder, host_key, is_host_key};
use keitora_surfaces::tasks::{
    BoardSnapshot, ClaimResult, DispatchOutcome, DoneResult, MergedDoneResult, Pending, PrStatus,
    Priority, Task, TaskDetail, TaskUpdatePatch,
};
use keitora_surfaces::transfer::{TransferMode, TransferOutcome, TransferPreview};
use keitora_surfaces::updates::Subscribers;
use keitora_surfaces::{
    ActiveTask, AgentPresence, BackendError, BackendFuture, BindingFeed, CliKind, DaemonInfo,
    DaemonRecovery, DaemonStats, Diff, DiffWatch, Event, HostLink, HostRow, Hosts, Keitora,
    PaneBinding, ProjectOverview, ProjectSummary, ProjectWorktrees, Projects, RemoteLane,
    SessionHint, SessionState, Sessions, StickyNote, Tasks, WorktreeActivity, WorktreeCandidate,
    WorktreeEntry, WorktreeInfo, WorktreeSession, WorktreeStatus,
};

use super::{unavailable, Feature, HostState, HostView, LaneView, RemoteHosts};
use crate::sessions::HostError;

/// How often the hosts are looked at.
pub const HOSTS_POLL: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn err(e: HostError) -> BackendError {
    match e {
        HostError::Refused(m) | HostError::Down(m) => BackendError::Unavailable(m),
        HostError::Failed(m) => BackendError::Failed(m),
    }
}

/// The refusal a remote lane gives for `feature`, as a Surface answers it.
pub fn refusal(feature: Feature) -> BackendError {
    err(unavailable(feature))
}

fn refused<T: Send + 'static>(feature: Feature) -> BackendFuture<T> {
    future::ready(Err(refusal(feature))).boxed()
}

fn ready<T: Send + 'static>(v: T) -> BackendFuture<T> {
    future::ready(Ok(v)).boxed()
}

/// Runs `f`, which waits on a server, off the caller's thread.
fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, BackendError> + Send + 'static,
) -> BackendFuture<T> {
    let (tx, rx) = oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("keitora-remote-call".into())
        .spawn(move || {
            let _ = tx.send(f());
        });
    if let Err(e) = spawned {
        return future::ready(Err(BackendError::Failed(e.to_string()))).boxed();
    }
    async move {
        rx.await
            .unwrap_or_else(|_| Err(BackendError::Failed("the call was dropped".into())))
    }
    .boxed()
}

fn link(state: &HostState) -> HostLink {
    match state {
        HostState::Connected => HostLink::Connected,
        HostState::Reconnecting => HostLink::Reconnecting,
        HostState::Unreachable => HostLink::Unreachable,
        HostState::IdentityChanged { found } => HostLink::IdentityChanged {
            found: found.clone(),
        },
    }
}

/// A lane's name in its host's group: the folder's last part and a few digits of the lane's
/// own id, so two lanes in one folder differ and a name never changes.
pub fn lane_name(lane: &LaneView) -> String {
    let leaf = (lane.folder.rsplit(['/', '\\']).find(|p| !p.is_empty())).unwrap_or("lane");
    let leaf: String = (leaf.chars())
        .map(|c| if c.is_control() || c == '/' { '_' } else { c })
        .collect();
    let digits = lane.id.rsplit('-').next().unwrap_or(&lane.id);
    format!("{leaf}-{}", &digits[..digits.len().min(4)])
}

fn session_state(lane: &LaneView) -> SessionState {
    if lane.ended {
        return SessionState::Offline;
    }
    match lane.status.as_deref() {
        Some("working") => SessionState::Busy,
        Some("blocked") => SessionState::Waiting,
        _ => SessionState::Idle,
    }
}

fn session_row(key: &str, lane: &LaneView) -> WorktreeSession {
    WorktreeSession {
        project: key.to_owned(),
        worktree: lane_name(lane),
        state: session_state(lane),
        current_task_id: None,
        pid: None,
        // The time the host last answered for the lane, in the place of a hook's heartbeat.
        last_heartbeat: (lane.last_seen)
            .map(|s| keitora_surfaces::format::format_utc(s as i64 * 1_000))
            .unwrap_or_default(),
        agent: Some(if lane.ended {
            AgentPresence::Absent
        } else {
            AgentPresence::Present
        }),
        herdr_status: lane.status.clone(),
        // A host that does not answer leaves the lane as last seen, never ended.
        stale: lane.host_state != HostState::Connected,
    }
}

fn worktree_row(lane: &LaneView) -> WorktreeInfo {
    WorktreeInfo {
        name: lane_name(lane),
        // The folder on the host, in the host's own form: shown, never opened here.
        path: lane.folder.clone(),
        status: WorktreeStatus::Available,
        cli: model_cli(lane.agent),
        terminated: lane.ended,
        dispatch: false,
    }
}

fn activity_row(key: &str, lane: &LaneView) -> WorktreeActivity {
    let mut a = WorktreeActivity::new(key, &lane_name(lane));
    a.cli = model_cli(lane.agent).as_str().to_owned();
    a.working = !lane.ended && lane.status.as_deref() == Some("working");
    a
}

/// The provider as the Surfaces name it.
fn model_cli(cli: keitora_tasks::CliKind) -> CliKind {
    match cli {
        keitora_tasks::CliKind::Claude => CliKind::Claude,
        keitora_tasks::CliKind::Codex => CliKind::Codex,
        keitora_tasks::CliKind::Antigravity => CliKind::Antigravity,
    }
}

/// The provider as the hosts name it.
fn core_cli(cli: CliKind) -> keitora_tasks::CliKind {
    match cli {
        CliKind::Claude => keitora_tasks::CliKind::Claude,
        CliKind::Codex => keitora_tasks::CliKind::Codex,
        CliKind::Antigravity => keitora_tasks::CliKind::Antigravity,
    }
}

/// What of the hosts the poll compares to tell a change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Seen {
    hosts: Vec<(String, String, HostState)>,
    lanes: Vec<(String, String, Option<String>, bool, bool)>,
}

/// The hosts as the Surfaces read them, and which host's group is the shown one.
pub struct RemoteWorld {
    hosts: Arc<RemoteHosts>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
    /// The `host_id` whose group is the active one, while a host's is.
    active: Mutex<Option<String>>,
    changes: Subscribers<(String, String)>,
    seen: Mutex<Seen>,
}

impl RemoteWorld {
    /// The hosts behind the Surfaces; `emit` sends an event on the home's stream. The hosts
    /// are looked at every [`HOSTS_POLL`] on a thread of their own until the world is
    /// dropped.
    pub fn start(
        hosts: Arc<RemoteHosts>,
        emit: impl Fn(Event) + Send + Sync + 'static,
    ) -> Arc<RemoteWorld> {
        let world = RemoteWorld::new(hosts, emit);
        let weak: Weak<RemoteWorld> = Arc::downgrade(&world);
        let _ = std::thread::Builder::new()
            .name("keitora-remote-hosts".into())
            .spawn(move || loop {
                std::thread::sleep(HOSTS_POLL);
                match weak.upgrade() {
                    Some(world) => world.poll(),
                    None => return,
                }
            });
        world
    }

    /// The same without the poll thread: a test calls [`RemoteWorld::poll`] itself.
    pub fn new(
        hosts: Arc<RemoteHosts>,
        emit: impl Fn(Event) + Send + Sync + 'static,
    ) -> Arc<RemoteWorld> {
        let world = Arc::new(RemoteWorld {
            hosts,
            emit: Box::new(emit),
            active: Mutex::default(),
            changes: Subscribers::default(),
            seen: Mutex::default(),
        });
        *lock(&world.seen) = world.look();
        world
    }

    fn look(&self) -> Seen {
        Seen {
            hosts: self.hosts.used(),
            lanes: (self.hosts.lanes().iter())
                .map(|l| {
                    (
                        l.host_id.clone(),
                        lane_name(l),
                        l.status.clone(),
                        l.ended,
                        l.pane.is_some(),
                    )
                })
                .collect(),
        }
    }

    /// Looks at every used host and tells what changed.
    pub fn poll(&self) {
        if self.hosts.used().is_empty() {
            return;
        }
        self.hosts.refresh();
        self.tell();
    }

    /// Tells the app and the panes what differs from the last look.
    fn tell(&self) {
        let now = self.look();
        let before = std::mem::replace(&mut *lock(&self.seen), now.clone());
        if before == now {
            return;
        }
        let labels: std::collections::HashMap<&str, &str> = (now.hosts.iter())
            .chain(before.hosts.iter())
            .map(|(id, label, _)| (id.as_str(), label.as_str()))
            .collect();
        let changed: Vec<(String, String)> = (now.lanes.iter())
            .filter(|l| !before.lanes.contains(l))
            .chain(before.lanes.iter().filter(|l| !now.lanes.contains(l)))
            .filter_map(|l| Some((host_key(labels.get(l.0.as_str())?), l.1.clone())))
            .collect();
        self.changes.emit(&changed);
        if before.hosts != now.hosts {
            (self.emit)(Event::HostsChanged);
            (self.emit)(Event::ProjectsChanged);
        }
        (self.emit)(Event::WorktreesChanged);
        (self.emit)(Event::SessionsChanged);
        (self.emit)(Event::ActivityChanged);
    }

    /// The used host whose group is `key`: `(host_id, label, state)`.
    fn host_of(&self, key: &str) -> Option<(String, String, HostState)> {
        (self.hosts.used().into_iter()).find(|(_, label, _)| host_key(label) == key)
    }

    fn lanes_of(&self, host_id: &str) -> Vec<LaneView> {
        (self.hosts.lanes().into_iter())
            .filter(|l| l.host_id == host_id)
            .collect()
    }

    /// The lane `name` of the host group `key`.
    fn lane(&self, key: &str, name: &str) -> Option<LaneView> {
        let (host_id, _, _) = self.host_of(key)?;
        (self.lanes_of(&host_id).into_iter()).find(|l| lane_name(l) == name)
    }

    fn active_host(&self) -> Option<(String, String, HostState)> {
        let id = lock(&self.active).clone()?;
        let found = (self.hosts.used().into_iter()).find(|(host_id, _, _)| *host_id == id);
        if found.is_none() {
            *lock(&self.active) = None;
        }
        found
    }

    fn summary(&self, host_id: &str, label: &str) -> ProjectSummary {
        let state = (self.hosts.used().into_iter())
            .find(|(id, _, _)| id == host_id)
            .map(|(_, _, state)| link(&state));
        let key = host_key(label);
        ProjectSummary {
            name: key.clone(),
            resolved_name: key,
            root: String::new(),
            active: lock(&self.active).as_deref() == Some(host_id),
            db_path: String::new(),
            worktrees: self.lanes_of(host_id).iter().map(lane_name).collect(),
            backend: "rex".into(),
            worktree_order: Vec::new(),
            worktree_emoji: Default::default(),
            host: Some(state.unwrap_or(HostLink::Unreachable)),
        }
    }

    fn summaries(&self) -> Vec<ProjectSummary> {
        (self.hosts.used().iter())
            .map(|(id, label, _)| self.summary(id, label))
            .collect()
    }

    fn overviews(&self) -> Vec<ProjectOverview> {
        (self.hosts.used().iter())
            .map(|(id, label, _)| {
                let key = host_key(label);
                let lanes = self.lanes_of(id);
                ProjectOverview {
                    resolved_name: key.clone(),
                    worktrees: lanes.iter().map(worktree_row).collect(),
                    sessions: lanes.iter().map(|l| session_row(&key, l)).collect(),
                    active_tasks: Vec::new(),
                    key,
                }
            })
            .collect()
    }

    fn rows(&self) -> Result<Vec<HostRow>, BackendError> {
        let lanes = self.hosts.lanes();
        let views: Vec<HostView> = self.hosts.hosts().map_err(BackendError::Unavailable)?;
        Ok(views
            .into_iter()
            .map(|v| HostRow {
                lanes: (lanes.iter())
                    .filter(|l| v.used && Some(&l.host_id) == v.host_id.as_ref())
                    .count() as u32,
                label: v.label,
                host_id: v.host_id,
                endpoint: v.endpoint,
                used: v.used,
                local: v.local,
                listed: v.listed,
                link: v.state.as_ref().map(link),
            })
            .collect())
    }
}

/// The home's Surfaces with the hosts' groups and lanes added, and the Hosts Surface.
pub fn keitora(home: Keitora, world: &Arc<RemoteWorld>) -> Keitora {
    Keitora {
        sessions: Arc::new(RemoteSessions {
            home: home.sessions,
            world: Arc::clone(world),
        }),
        projects: Arc::new(RemoteProjects {
            home: home.projects,
            world: Arc::clone(world),
        }),
        tasks: Arc::new(RemoteTasks {
            home: home.tasks,
            world: Arc::clone(world),
        }),
        diff: Arc::new(RemoteDiff { home: home.diff }),
        hosts: Arc::new(LiveHosts(Arc::clone(world))),
        ..home
    }
}

/// The home's sessions and the remote lanes as one feed for the pane source.
pub fn feed(home: Arc<dyn BindingFeed>, world: &Arc<RemoteWorld>) -> Arc<dyn BindingFeed> {
    Arc::new(RemoteFeed {
        home,
        world: Arc::clone(world),
    })
}

struct RemoteFeed {
    home: Arc<dyn BindingFeed>,
    world: Arc<RemoteWorld>,
}

impl BindingFeed for RemoteFeed {
    fn binding(&self, key: &str, worktree: &str) -> Option<PaneBinding> {
        if !is_host_key(key) {
            return self.home.binding(key, worktree);
        }
        let lane = self.world.lane(key, worktree)?;
        let pane = lane.pane.filter(|_| !lane.ended)?;
        Some(PaneBinding {
            // The address names the host, so the router's port opens it there.
            terminal_id: pane.terminal_id,
            generation: 1,
            // The lane's folder is on the host; nothing here is opened from it.
            cwd: PathBuf::new(),
        })
    }

    fn pending(&self, key: &str, worktree: &str) -> bool {
        !is_host_key(key) && self.home.pending(key, worktree)
    }

    fn failure(&self, key: &str, worktree: &str) -> Option<String> {
        if !is_host_key(key) {
            return self.home.failure(key, worktree);
        }
        let lane = self.world.lane(key, worktree)?;
        lane.ended
            .then(|| "The lane's terminal on the host has ended".to_owned())
    }

    fn changes(&self) -> BoxStream<'static, (String, String)> {
        stream::select(self.home.changes(), self.world.changes.subscribe()).boxed()
    }
}

struct LiveHosts(Arc<RemoteWorld>);

impl Hosts for LiveHosts {
    fn hosts_list(&self) -> BackendFuture<Vec<HostRow>> {
        let world = Arc::clone(&self.0);
        blocking(move || world.rows())
    }

    fn host_add(&self, label: &str) -> BackendFuture<HostRow> {
        let (world, label) = (Arc::clone(&self.0), label.to_owned());
        blocking(move || {
            let added = world
                .hosts
                .add_host(&label)
                .map_err(BackendError::Invalid)?;
            world.tell();
            (world.emit)(Event::HostsChanged);
            Ok(HostRow {
                label: added.label,
                host_id: added.host_id,
                endpoint: added.endpoint,
                used: added.used,
                local: added.local,
                listed: added.listed,
                link: added.state.as_ref().map(link),
                lanes: 0,
            })
        })
    }

    fn host_remove(&self, host_id: &str) -> BackendFuture<()> {
        let (world, host_id) = (Arc::clone(&self.0), host_id.to_owned());
        blocking(move || {
            world
                .hosts
                .remove_host(&host_id)
                .map_err(BackendError::Invalid)?;
            let _ = world.active_host();
            world.tell();
            (world.emit)(Event::HostsChanged);
            Ok(())
        })
    }

    fn host_accept_identity(&self, host_id: &str) -> BackendFuture<String> {
        let (world, host_id) = (Arc::clone(&self.0), host_id.to_owned());
        blocking(move || {
            let was_active = lock(&world.active).as_deref() == Some(host_id.as_str());
            let found = world
                .hosts
                .accept_identity(&host_id)
                .map_err(BackendError::Invalid)?;
            if was_active {
                *lock(&world.active) = Some(found.clone());
            }
            world.tell();
            (world.emit)(Event::HostsChanged);
            Ok(found)
        })
    }

    fn remote_lane_create(
        &self,
        host_id: &str,
        folder: &str,
        cli: CliKind,
    ) -> BackendFuture<RemoteLane> {
        let folder = match check_folder(folder) {
            Ok(f) => f.to_owned(),
            Err(e) => return future::ready(Err(e)).boxed(),
        };
        let (world, host_id) = (Arc::clone(&self.0), host_id.to_owned());
        blocking(move || {
            let lane = (world.hosts)
                .create_lane(&host_id, &folder, core_cli(cli))
                .map_err(err)?;
            world.tell();
            Ok(RemoteLane {
                key: host_key(&lane.host_label),
                name: lane_name(&lane),
            })
        })
    }
}

struct RemoteProjects {
    home: Arc<dyn Projects>,
    world: Arc<RemoteWorld>,
}

const HOST_GROUP: &str = "This group is a host, not a project. Hosts are kept in Settings.";

fn not_a_project<T: Send + 'static>() -> BackendFuture<T> {
    future::ready(Err(BackendError::Invalid(HOST_GROUP.into()))).boxed()
}

impl Projects for RemoteProjects {
    fn list_projects(&self) -> BackendFuture<Vec<ProjectSummary>> {
        let (home, world) = (self.home.list_projects(), Arc::clone(&self.world));
        async move {
            let mut all = home.await?;
            if world.active_host().is_some() {
                all.iter_mut().for_each(|p| p.active = false);
            }
            all.extend(world.summaries());
            Ok(all)
        }
        .boxed()
    }

    fn current_project(&self) -> BackendFuture<Option<ProjectSummary>> {
        match self.world.active_host() {
            Some((id, label, _)) => ready(Some(self.world.summary(&id, &label))),
            None => self.home.current_project(),
        }
    }

    fn projects_overview(&self) -> BackendFuture<Vec<ProjectOverview>> {
        let (home, world) = (self.home.projects_overview(), Arc::clone(&self.world));
        async move {
            let mut all = home.await?;
            all.extend(world.overviews());
            Ok(all)
        }
        .boxed()
    }

    fn worktrees(&self) -> BackendFuture<ProjectWorktrees> {
        match self.world.active_host() {
            Some((id, label, _)) => ready(ProjectWorktrees {
                project: Some(host_key(&label)),
                worktrees: (self.world.lanes_of(&id).iter())
                    .map(worktree_row)
                    .collect(),
                // A host's group has no dispatch pool.
                dispatch_workflow_off: true,
            }),
            None => self.home.worktrees(),
        }
    }

    fn reorder_projects(&self, order: &[String]) -> BackendFuture<()> {
        // The hosts' groups follow the projects; only the projects have an order to keep.
        let order: Vec<String> = (order.iter())
            .filter(|k| !is_host_key(k))
            .cloned()
            .collect();
        self.home.reorder_projects(&order)
    }

    fn set_active_project(&self, key: &str) -> BackendFuture<()> {
        let world = Arc::clone(&self.world);
        if is_host_key(key) {
            let Some((host_id, _, _)) = world.host_of(key) else {
                return future::ready(Err(BackendError::NotFound(key.to_owned()))).boxed();
            };
            *lock(&world.active) = Some(host_id);
            (world.emit)(Event::ProjectsChanged);
            return ready(());
        }
        let was_host = lock(&world.active).take().is_some();
        let home = self.home.set_active_project(key);
        async move {
            let done = home.await;
            if was_host {
                // The registry's active project may be the same as before the host's group
                // was shown, so the home tells nothing: tell it here.
                (world.emit)(Event::ProjectsChanged);
            }
            done
        }
        .boxed()
    }

    fn remove_project(&self, key: &str) -> BackendFuture<()> {
        if is_host_key(key) {
            return not_a_project();
        }
        self.home.remove_project(key)
    }

    fn reveal_project_root(&self, key: &str) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.reveal_project_root(key)
    }

    fn open_worktree_folder(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return refused(Feature::Worktrees);
        }
        self.home.open_worktree_folder(project, worktree)
    }

    fn open_worktree_shell(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return refused(Feature::Worktrees);
        }
        self.home.open_worktree_shell(project, worktree)
    }

    fn onboard_project(&self, path: &str) -> BackendFuture<ProjectSummary> {
        self.home.onboard_project(path)
    }

    fn git_init_folder(&self, path: &str) -> BackendFuture<()> {
        self.home.git_init_folder(path)
    }

    fn detect_legacy(&self) -> BackendFuture<Option<String>> {
        self.home.detect_legacy()
    }

    fn migrate_legacy(&self) -> BackendFuture<Option<ProjectSummary>> {
        self.home.migrate_legacy()
    }

    fn discover_worktrees(&self, root: &str) -> BackendFuture<Vec<WorktreeCandidate>> {
        self.home.discover_worktrees(root)
    }

    fn set_worktrees(&self, key: &str, entries: Vec<WorktreeEntry>) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.set_worktrees(key, entries)
    }

    fn create_worktree(&self, key: &str, name: &str) -> BackendFuture<String> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.create_worktree(key, name)
    }

    fn set_worktree_dispatch(
        &self,
        key: &str,
        worktree: &str,
        dispatch: bool,
    ) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::TaskStore);
        }
        self.home.set_worktree_dispatch(key, worktree, dispatch)
    }

    fn set_worktree_order(&self, key: &str, order: &[String]) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.set_worktree_order(key, order)
    }

    fn set_worktree_emoji(
        &self,
        key: &str,
        worktree: &str,
        emoji: Option<String>,
    ) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.set_worktree_emoji(key, worktree, emoji)
    }

    fn sticky_note(&self, key: &str, worktree: &str) -> BackendFuture<Option<StickyNote>> {
        if is_host_key(key) {
            return ready(None);
        }
        self.home.sticky_note(key, worktree)
    }

    fn save_sticky_note(&self, key: &str, worktree: &str, note: StickyNote) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Worktrees);
        }
        self.home.save_sticky_note(key, worktree, note)
    }
}

struct RemoteSessions {
    home: Arc<dyn Sessions>,
    world: Arc<RemoteWorld>,
}

impl Sessions for RemoteSessions {
    fn sessions_list(&self) -> BackendFuture<Vec<WorktreeSession>> {
        match self.world.active_host() {
            Some((id, label, _)) => {
                let key = host_key(&label);
                ready(
                    (self.world.lanes_of(&id).iter())
                        .map(|l| session_row(&key, l))
                        .collect(),
                )
            }
            None => self.home.sessions_list(),
        }
    }

    fn worktree_activity(&self) -> BackendFuture<Vec<WorktreeActivity>> {
        let (home, world) = (self.home.worktree_activity(), Arc::clone(&self.world));
        async move {
            let mut all = home.await?;
            for (id, label, _) in world.hosts.used() {
                let key = host_key(&label);
                all.extend(world.lanes_of(&id).iter().map(|l| activity_row(&key, l)));
            }
            Ok(all)
        }
        .boxed()
    }

    fn daemon_status(&self) -> BackendFuture<DaemonInfo> {
        self.home.daemon_status()
    }

    fn daemon_stats(&self) -> BackendFuture<DaemonStats> {
        self.home.daemon_stats()
    }

    fn daemon_recovery(&self) -> BackendFuture<DaemonRecovery> {
        self.home.daemon_recovery()
    }

    fn daemon_list_sessions(&self) -> BackendFuture<Vec<SessionHint>> {
        let (home, world) = (self.home.daemon_list_sessions(), Arc::clone(&self.world));
        async move {
            let mut all = home.await?;
            for (id, label, _) in world.hosts.used() {
                let key = host_key(&label);
                all.extend((world.lanes_of(&id).iter()).filter(|l| !l.ended).map(|l| {
                    SessionHint {
                        project: key.clone(),
                        worktree: lane_name(l),
                        gen: 1,
                    }
                }));
            }
            Ok(all)
        }
        .boxed()
    }

    /// A remote lane's agent was started when the lane was made. Launching it again is a
    /// resume, which needs the host's disk.
    fn session_launch(&self, project: &str, worktree: &str, fresh: bool) -> BackendFuture<u64> {
        if !is_host_key(project) {
            return self.home.session_launch(project, worktree, fresh);
        }
        match self.world.lane(project, worktree) {
            Some(lane) if !lane.ended => ready(1),
            Some(_) => refused(Feature::Resume),
            None => future::ready(Err(BackendError::NotFound(worktree.to_owned()))).boxed(),
        }
    }

    fn session_restart(&self, project: &str, worktree: &str, fresh: bool) -> BackendFuture<u64> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.session_restart(project, worktree, fresh)
    }

    /// Ends a remote lane: its terminal on the host is closed and the lane forgotten. While
    /// the host does not answer, the lane is kept and this fails.
    fn session_terminate(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if !is_host_key(project) {
            return self.home.session_terminate(project, worktree);
        }
        let Some(lane) = self.world.lane(project, worktree) else {
            return future::ready(Err(BackendError::NotFound(worktree.to_owned()))).boxed();
        };
        let world = Arc::clone(&self.world);
        blocking(move || {
            world.hosts.close_lane(&lane.id).map_err(err)?;
            world.tell();
            Ok(())
        })
    }

    fn session_park(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.session_park(project, worktree)
    }

    /// The home's own sessions only: a lane on a host is never stopped by this machine
    /// quitting.
    fn stop_all_sessions(&self) -> BackendFuture<()> {
        self.home.stop_all_sessions()
    }

    fn daemon_shutdown(&self) -> BackendFuture<()> {
        self.home.daemon_shutdown()
    }

    fn reveal_daemon_log(&self) -> BackendFuture<()> {
        self.home.reveal_daemon_log()
    }

    fn recovery_resume_now(&self) -> BackendFuture<()> {
        self.home.recovery_resume_now()
    }

    fn recovery_focus(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return ready(());
        }
        self.home.recovery_focus(project, worktree)
    }

    fn recovery_start_fresh(&self, project: &str, worktree: &str) -> BackendFuture<bool> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.recovery_start_fresh(project, worktree)
    }

    fn transfer(
        &self,
        project: &str,
        worktree: &str,
        to: CliKind,
        mode: TransferMode,
        jsonl: Option<String>,
    ) -> BackendFuture<TransferOutcome> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.transfer(project, worktree, to, mode, jsonl)
    }

    fn transfer_preview(&self, project: &str, worktree: &str) -> BackendFuture<TransferPreview> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.transfer_preview(project, worktree)
    }

    fn transfer_diagnostics(&self, project: &str, worktree: &str) -> BackendFuture<Option<String>> {
        if is_host_key(project) {
            return ready(None);
        }
        self.home.transfer_diagnostics(project, worktree)
    }

    fn cancel_transfer(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return ready(());
        }
        self.home.cancel_transfer(project, worktree)
    }

    fn transfer_settled(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        if is_host_key(project) {
            return ready(());
        }
        self.home.transfer_settled(project, worktree)
    }

    fn inject_handoff_summary(&self, project: &str, worktree: &str) -> BackendFuture<bool> {
        if is_host_key(project) {
            return refused(Feature::Resume);
        }
        self.home.inject_handoff_summary(project, worktree)
    }
}

struct RemoteDiff {
    home: Arc<dyn Diff>,
}

impl Diff for RemoteDiff {
    fn diff_summary(
        &self,
        key: &str,
        worktree: &str,
        ignore_ws: bool,
    ) -> BackendFuture<Vec<DiffFileSummary>> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.diff_summary(key, worktree, ignore_ws)
    }

    fn diff_committed(
        &self,
        key: &str,
        worktree: &str,
        ignore_ws: bool,
    ) -> BackendFuture<Vec<DiffFileSummary>> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.diff_committed(key, worktree, ignore_ws)
    }

    fn file_diff(
        &self,
        key: &str,
        worktree: &str,
        query: &FileDiffQuery,
    ) -> BackendFuture<Arc<FileDiff>> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.file_diff(key, worktree, query)
    }

    fn diff_revision(&self, key: &str, worktree: &str) -> BackendFuture<String> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.diff_revision(key, worktree)
    }

    fn diff_base(&self, key: &str, worktree: &str) -> BackendFuture<DiffBaseInfo> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.diff_base(key, worktree)
    }

    fn set_diff_base(
        &self,
        key: &str,
        worktree: &str,
        base: Option<DiffBase>,
    ) -> BackendFuture<()> {
        if is_host_key(key) {
            return refused(Feature::Diff);
        }
        self.home.set_diff_base(key, worktree, base)
    }

    /// Nothing on this machine is watched for a remote lane.
    fn diff_watch(&self, key: &str, worktree: &str) -> DiffWatch {
        if is_host_key(key) {
            return DiffWatch::none();
        }
        self.home.diff_watch(key, worktree)
    }
}

/// The task board is the active project's. While a host's group is the active one there is
/// no board: reads answer an empty one and every change is refused, so nothing is written
/// to the project that was active before.
struct RemoteTasks {
    home: Arc<dyn Tasks>,
    world: Arc<RemoteWorld>,
}

impl RemoteTasks {
    fn host(&self) -> Option<String> {
        (self.world.active_host()).map(|(_, label, _)| host_key(&label))
    }
}

macro_rules! unless_host {
    ($self:ident, $call:expr) => {{
        if $self.host().is_some() {
            return refused(Feature::TaskStore);
        }
        $call
    }};
}

impl Tasks for RemoteTasks {
    fn board_snapshot(&self) -> BackendFuture<BoardSnapshot> {
        match self.host() {
            Some(key) => ready(BoardSnapshot {
                project: key,
                ..BoardSnapshot::default()
            }),
            None => self.home.board_snapshot(),
        }
    }

    fn board_snapshot_in(&self, project: &str) -> BackendFuture<BoardSnapshot> {
        if is_host_key(project) {
            return ready(BoardSnapshot {
                project: project.to_owned(),
                ..BoardSnapshot::default()
            });
        }
        self.home.board_snapshot_in(project)
    }

    fn active_tasks(&self) -> BackendFuture<Vec<ActiveTask>> {
        match self.host() {
            Some(_) => ready(Vec::new()),
            None => self.home.active_tasks(),
        }
    }

    fn task_get(&self, id: i64) -> BackendFuture<Option<TaskDetail>> {
        match self.host() {
            Some(_) => ready(None),
            None => self.home.task_get(id),
        }
    }

    fn task_new(
        &self,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        unless_host!(self, self.home.task_new(title, description, priority, tags))
    }

    fn task_new_in(
        &self,
        project: &str,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        if is_host_key(project) {
            return refused(Feature::TaskStore);
        }
        (self.home).task_new_in(project, title, description, priority, tags)
    }

    fn task_update(&self, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        unless_host!(self, self.home.task_update(id, patch))
    }

    fn task_update_in(&self, project: &str, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        if is_host_key(project) {
            return refused(Feature::TaskStore);
        }
        self.home.task_update_in(project, id, patch)
    }

    fn task_add_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_add_dep(id, depends_on))
    }

    fn task_remove_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_remove_dep(id, depends_on))
    }

    fn task_done(&self, id: i64, actor: &str) -> BackendFuture<DoneResult> {
        unless_host!(self, self.home.task_done(id, actor))
    }

    fn task_unclaim(&self, id: i64, actor: &str) -> BackendFuture<()> {
        unless_host!(self, self.home.task_unclaim(id, actor))
    }

    fn task_delete(&self, id: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_delete(id))
    }

    fn task_claim(&self, id: i64, actor: &str) -> BackendFuture<ClaimResult> {
        unless_host!(self, self.home.task_claim(id, actor))
    }

    fn task_release(&self, id: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_release(id))
    }

    fn dispatch_apply(&self, worktree: &str, task_id: i64) -> BackendFuture<DispatchOutcome> {
        unless_host!(self, self.home.dispatch_apply(worktree, task_id))
    }

    fn task_backlog(&self, id: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_backlog(id))
    }

    fn task_reopen(&self, id: i64) -> BackendFuture<()> {
        unless_host!(self, self.home.task_reopen(id))
    }

    fn task_ready(&self, id: i64, pending: Option<Pending>) -> BackendFuture<()> {
        unless_host!(self, self.home.task_ready(id, pending))
    }

    fn pr_statuses(&self, urls: Vec<String>) -> BackendFuture<Vec<PrStatus>> {
        self.home.pr_statuses(urls)
    }

    fn task_mark_done(&self, id: i64) -> BackendFuture<DoneResult> {
        unless_host!(self, self.home.task_mark_done(id))
    }

    fn task_mark_merged_done(&self, id: i64) -> BackendFuture<MergedDoneResult> {
        unless_host!(self, self.home.task_mark_merged_done(id))
    }

    fn task_suggest_title(&self, description: &str) -> BackendFuture<String> {
        self.home.task_suggest_title(description)
    }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
