//! The board's task calls on the real backend: the active project's task store, read
//! read-only, and written through [`State::task_store_for_write`].
//!
//! A write creates a missing task DB, opens one on this build's schema, and migrates one on
//! another schema only when this build owns the managed `keitora` CLI (the CLI on PATH is
//! then this build's, so the migration locks no one out); otherwise it is refused in the
//! schema check's words ([`write_open`]).
//!
//! Dispatch always assigns the task to the lane at once (a lane is its queue), and types the
//! lane's front pending card into the lane's session only when the lane is free: that
//! session runs on the home's own server, its pane runs the worktree's agent, it can take
//! input now (see [`dispatch_gate`]), and the lane has no active task and no sent card
//! waiting for its claim (`keitora_tasks::dispatch::lane_hold`). Otherwise the task waits
//! there, pending, and the lane pump ([`pump_lanes`]) sends it once the lane frees up. A
//! lane outside the project's dispatch pool takes nothing; an empty lane name auto-picks
//! one from the pool. Typing into a bare shell would run the text, so a shell alone never
//! takes one (`sessions::pane_io`). The rendering, the step loop and the outcome mapping are
//! shared (`keitora_tasks::dispatch`). Writes run one at a time on the
//! backend's worker, so the reserve, the typing and the audit row are one critical section.
//!
//! The CLI's dispatch requests (`keitora task dispatch` rows in a project's task DB) go
//! through the same apply in request mode, served by the poll on the worker
//! ([`serve_dispatch_requests`]). They are served
//! only while no other Keitora app holds the `status.db`; a request is taken
//! only for a lane whose pane runs an agent (or none named, to auto-pick), and one older
//! than [`REQUEST_MAX_AGE_SECS`] is refused as expired. A request for a bare-shell lane is
//! left as filed.
//!
//! All of the above is the fork's dispatch workflow. With it off (`[fork]
//! dispatch_workflow = false` in the user registry) dispatch runs as upstream Keitora's
//! does ([`apply_upstream`]): a board drop types the task into an idle session or leaves it
//! queued on the lane, a CLI request is refused unless the session is idle (and a request
//! that sends nothing leaves nothing reserved), nothing auto-picks a lane, there is no
//! pool, and no lane sends by itself.

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use keitora_core::locks::lock;
use keitora_core::session::SessionKey;
use keitora_core::transfer::PaneError;
use keitora_surfaces::rules::{dispatch_gate, Gate, WORKFLOW_OFF_AUTO};
use keitora_surfaces::tasks::{
    BoardSnapshot, ClaimOutcome, ClaimResult, DispatchOutcome, DoneResult, ParkOutcome, Pending,
    PrStatus, Priority, Task, TaskDetail, TaskUpdatePatch, ALREADY_DISPATCHED,
};
use keitora_surfaces::ActiveTask;
use keitora_surfaces::{BackendError, APP_ACTOR};
use keitora_tasks::{
    dispatch::{
        auto_pick, board_refusal, collapse, dispatch_failures, failed_send_reason,
        file_finished_line, file_turn_ended, inject_steps, injection_outcome, lane_hold,
        lane_queue, last_dispatched, not_ready_refusal, pending_reason, pool_refusal,
        queued_reason, render_steps_for, request_miss_reason, request_outcome, request_refusal,
        transfer_refusal, unknown_worktree_refusal, upstream_request_outcome,
        upstream_request_refusal, DispatchContext, Injection, LaneHold, PoolLane,
        EMPTY_POOL_REFUSAL, FAILURE_SCAN, INTER_STEP_DELAY, REQUEST_MAX_AGE_SECS, SUBMIT_DELAY,
        TERMINATED_DETAIL,
    },
    BackendError as StoreError, ClaimOutcome as StoreClaim, ListFilter, LocalStore, ProjectConfig,
    ReserveOutcome, SqliteBackend, TaskBackend, TaskUpdate, TaskWithDeps, WorktreeSession,
    TASK_DETAIL_LOG_LIMIT,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::poll::Parsed;
use crate::real::{active_config, map_one, open_task_db, resolve_unique, State};

/// A store error as the board's: a refusal is `Invalid`, in the store's own words.
fn err(e: StoreError) -> BackendError {
    match e {
        StoreError::NotFound(id) => BackendError::NotFound(format!("task #{id}")),
        StoreError::Conflict(m) => BackendError::Invalid(m),
        StoreError::Unavailable(m) => BackendError::Unavailable(m),
        other => BackendError::Failed(other.to_string()),
    }
}

/// A store value as the model's. A value that doesn't map fails the call: a task never
/// silently drops off the board.
fn map<T: DeserializeOwned>(v: &impl Serialize) -> Result<T, BackendError> {
    map_one(v).ok_or_else(|| BackendError::Failed("a task value the board can't read".into()))
}

/// How a write opens a task DB, by what is at its path now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteOpen {
    /// Nothing there yet: the write creates it.
    Create,
    /// A DB on this build's schema.
    Current,
    /// A DB on another schema, migrated in place: this build owns the managed `keitora`
    /// CLI, so the CLI on PATH is this build's and reads the migrated DB.
    Migrate,
}

/// How a write opens the task DB at `db`: created when missing, opened on this build's
/// schema, migrated from another one only when this build owns the managed CLI
/// (`owns_cli`); otherwise refused in the schema check's own words, the DB left as it is.
pub(crate) fn write_open(db: &Path, owns_cli: bool) -> Result<WriteOpen, BackendError> {
    use keitora_tasks::existing::{probe_existing, ExistingDbError};
    match probe_existing(db) {
        Ok(()) => Ok(WriteOpen::Current),
        Err(ExistingDbError::Missing(_)) => Ok(WriteOpen::Create),
        Err(ExistingDbError::Schema { .. }) if owns_cli => Ok(WriteOpen::Migrate),
        Err(e @ ExistingDbError::Schema { .. }) => Err(BackendError::Unavailable(e.to_string())),
        Err(ExistingDbError::Sqlite(e)) => Err(BackendError::Failed(e.to_string())),
    }
}

/// The task store at `db` opened for writing, as [`write_open`] decides.
pub(crate) fn task_store_at(db: &Path, owns_cli: bool) -> Result<SqliteBackend, BackendError> {
    match write_open(db, owns_cli)? {
        WriteOpen::Current => SqliteBackend::open_existing(db).map_err(err),
        #[allow(clippy::disallowed_methods)] // creates or migrates only as write_open decided
        WriteOpen::Create | WriteOpen::Migrate => {
            SqliteBackend::open(&db.to_string_lossy()).map_err(err)
        }
    }
}

/// The request rows of the task DB at `db` opened for writing, as [`write_open`] decides.
pub(crate) fn request_store_at(db: &Path, owns_cli: bool) -> Result<LocalStore, BackendError> {
    match write_open(db, owns_cli)? {
        WriteOpen::Current => LocalStore::open_existing(db),
        #[allow(clippy::disallowed_methods)] // creates or migrates only as write_open decided
        WriteOpen::Create | WriteOpen::Migrate => LocalStore::open(&db.to_string_lossy()),
    }
    .map_err(|e| BackendError::Failed(e.to_string()))
}

fn empty_board(project: String, workflow: bool) -> BoardSnapshot {
    BoardSnapshot {
        project,
        tasks: Vec::new(),
        reservations: Vec::new(),
        backlog: Vec::new(),
        failures: Vec::new(),
        pool: None,
        dispatch_workflow_off: !workflow,
    }
}

impl State {
    /// Whether the fork's dispatch workflow is on: the user registry's `[fork]
    /// dispatch_workflow`, read afresh (on when unset, or when the registry can't be read).
    pub(crate) fn dispatch_workflow(&self) -> bool {
        self.load().map_or(true, |u| u.fork.dispatch_workflow())
    }

    /// The active project's config when its task store is one this backend serves
    /// (SQLite: a GitHub-backed store reaches the network); `None` with no active project.
    fn task_project(&self) -> Result<Option<ProjectConfig>, BackendError> {
        self.task_project_in(None)
    }

    /// [`State::task_project`] of the project registered as `project`, or of the active
    /// one when `None`. `NotFound` for a key the registry doesn't have.
    fn task_project_in(
        &self,
        project: Option<&str>,
    ) -> Result<Option<ProjectConfig>, BackendError> {
        let config = match project {
            None => active_config(&self.view, &self.load()?),
            Some(key) => Some(
                self.config_by_key(key)
                    .map(|(_, c)| c)
                    .ok_or_else(|| BackendError::NotFound(format!("unknown project: {key}")))?,
            ),
        };
        let Some(config) = config else {
            return Ok(None);
        };
        if config.tasks.backend != "sqlite" {
            return Err(BackendError::Unavailable(format!(
                "the {} task store is not served here",
                config.tasks.backend
            )));
        }
        Ok(Some(config))
    }

    /// The active project's task store opened read-only, with its config: the store is
    /// `None` before anything created the DB (no tasks).
    fn read_store(&self) -> Result<Option<(Option<SqliteBackend>, ProjectConfig)>, BackendError> {
        self.read_store_in(None)
    }

    /// [`State::read_store`] of the project registered as `project` (`None`: the active one).
    fn read_store_in(
        &self,
        project: Option<&str>,
    ) -> Result<Option<(Option<SqliteBackend>, ProjectConfig)>, BackendError> {
        let Some(config) = self.task_project_in(project)? else {
            return Ok(None);
        };
        let db = &config.tasks.db_path;
        let store = if db.exists() {
            Some(SqliteBackend::open_read_only(db).map_err(err)?)
        } else {
            None
        };
        Ok(Some((store, config)))
    }

    /// The active project's task store opened for writing ([`State::task_store_for_write`]).
    /// `NotFound` with no active project.
    fn writable_store(&self) -> Result<(SqliteBackend, ProjectConfig), BackendError> {
        self.writable_store_in(None)
    }

    /// [`State::writable_store`] of the project registered as `project` (`None`: the active
    /// one).
    fn writable_store_in(
        &self,
        project: Option<&str>,
    ) -> Result<(SqliteBackend, ProjectConfig), BackendError> {
        let config = self
            .task_project_in(project)?
            .ok_or_else(|| BackendError::NotFound("no active project".into()))?;
        let store = self.task_store_for_write(&config.tasks.db_path)?;
        Ok((store, config))
    }

    /// The task store at `db` opened for writing: created when missing, migrated only when
    /// this build owns the managed CLI ([`write_open`]).
    pub(crate) fn task_store_for_write(&self, db: &Path) -> Result<SqliteBackend, BackendError> {
        task_store_at(db, self.home().owns_cli())
    }

    /// The hook and request rows of the task DB at `db` opened for writing, as
    /// [`State::task_store_for_write`] opens its tasks.
    pub(crate) fn request_store_for_write(&self, db: &Path) -> Result<LocalStore, BackendError> {
        request_store_at(db, self.home().owns_cli())
    }

    /// `config`'s task store and its request rows, both opened for writing on the same DB.
    fn writable_request_stores(
        &self,
        config: &ProjectConfig,
    ) -> Result<(SqliteBackend, LocalStore), BackendError> {
        let db = &config.tasks.db_path;
        let store = self.task_store_for_write(db)?;
        let local = self.request_store_for_write(db)?;
        Ok((store, local))
    }

    /// The active project's task DB for a quick read through the backend's cached
    /// read-only handles; `None` with no active project.
    fn task_db(&self) -> Result<Option<PathBuf>, BackendError> {
        Ok(self.task_project()?.map(|c| c.tasks.db_path))
    }

    pub(crate) fn board(&self) -> Result<BoardSnapshot, BackendError> {
        self.board_in(None)
    }

    /// The board of the project registered as `project` (`None`: the active one).
    pub(crate) fn board_in(&self, project: Option<&str>) -> Result<BoardSnapshot, BackendError> {
        let workflow = self.dispatch_workflow();
        let Some((store, config)) = self.read_store_in(project)? else {
            return Ok(empty_board(String::new(), workflow));
        };
        let project = config.project.name.clone();
        let Some(store) = store else {
            return Ok(empty_board(project, workflow));
        };
        let filter = ListFilter::default().or_archive_days(config.tasks.archive_days);
        let snap = block_on(store.board_snapshot(&filter)).map_err(err)?;
        let backlog_filter = ListFilter {
            include_backlog: true,
            ..filter.clone()
        };
        let backlog: Vec<TaskWithDeps> = block_on(store.list(&backlog_filter))
            .map_err(err)?
            .into_iter()
            .filter(|t| t.task.status == "backlog")
            .collect();
        // Best-effort: a log read that fails shows no failures.
        let log = block_on(store.dispatch_log_list(FAILURE_SCAN)).unwrap_or_default();
        let failures = dispatch_failures(&snap.tasks, &log);
        Ok(BoardSnapshot {
            project,
            tasks: map(&snap.tasks)?,
            reservations: map(&snap.reservations)?,
            backlog: map(&backlog)?,
            failures: map(&failures)?,
            // No pool without the workflow: every worktree takes dispatches.
            pool: workflow.then(|| config.dispatch_pool()),
            dispatch_workflow_off: !workflow,
        })
    }

    pub(crate) fn active_tasks_now(&self) -> Result<Vec<ActiveTask>, BackendError> {
        let Some(db) = self.task_db()? else {
            return Ok(Vec::new());
        };
        if !db.exists() {
            return Ok(Vec::new());
        }
        let rows = self
            .stores
            .with(&db, |r| r.store.active_tasks())
            .map_err(|e| BackendError::Failed(e.to_string()))?;
        map(&rows)
    }

    pub(crate) fn task_detail(&self, id: i64) -> Result<Option<TaskDetail>, BackendError> {
        let Some((Some(store), _)) = self.read_store()? else {
            return Ok(None);
        };
        let Some(task) = block_on(store.get(id)).map_err(err)? else {
            return Ok(None);
        };
        let deps = block_on(store.deps_tree(id)).map_err(err)?;
        let logs = block_on(store.logs(id, TASK_DETAIL_LOG_LIMIT)).map_err(err)?;
        Ok(Some(TaskDetail {
            task: map(&task)?,
            deps: map(&deps)?,
            logs: map(&logs)?,
        }))
    }
}

// ── Writes, each on the writable store of the active project ─────────────────

/// Create a task in the project registered as `project` (`None`: the active one).
pub(crate) fn task_new(
    s: &State,
    project: Option<&str>,
    title: &str,
    description: &str,
    priority: Priority,
    tags: &[String],
) -> Result<Task, BackendError> {
    let (store, _) = s.writable_store_in(project)?;
    let task = block_on(store.create(APP_ACTOR, title, description, priority.as_str(), tags, None))
        .map_err(err)?;
    map(&task)
}

/// Update task `id` of the project registered as `project` (`None`: the active one).
pub(crate) fn task_update(
    s: &State,
    project: Option<&str>,
    id: i64,
    patch: TaskUpdatePatch,
) -> Result<(), BackendError> {
    let upd = TaskUpdate {
        title: patch.title,
        description: patch.description,
        priority: patch.priority.map(|p| p.as_str().to_string()),
        status: patch.status.map(|st| st.as_str().to_string()),
        branch: patch.branch,
        pr_url: patch.pr_url,
        pending: patch.pending,
        tags: patch.tags,
    };
    if upd.is_empty() {
        return Err(BackendError::Invalid("nothing to update".into()));
    }
    let (store, _) = s.writable_store_in(project)?;
    block_on(store.update(id, APP_ACTOR, &upd)).map_err(err)
}

/// Make `id` blocked by `depends_on`, as the app.
pub(crate) fn task_add_dep(s: &State, id: i64, depends_on: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    block_on(store.add_dep(id, depends_on, APP_ACTOR)).map_err(err)
}

/// Drop the edge that makes `id` blocked by `depends_on`, as the app.
pub(crate) fn task_remove_dep(s: &State, id: i64, depends_on: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    block_on(store.remove_dep(id, depends_on, APP_ACTOR)).map_err(err)
}

pub(crate) fn task_claim(s: &State, id: i64, actor: &str) -> Result<ClaimResult, BackendError> {
    let (store, _) = s.writable_store()?;
    let (outcome, task) = match block_on(store.claim(id, actor)).map_err(err)? {
        StoreClaim::Claimed(t) => (ClaimOutcome::Claimed, t),
        StoreClaim::AlreadyYours(t) => (ClaimOutcome::AlreadyYours, t),
        StoreClaim::ClaimedUnverified(t) => (ClaimOutcome::Unverified, t),
    };
    Ok(ClaimResult {
        outcome,
        task: map(&task)?,
    })
}

pub(crate) fn task_done(s: &State, id: i64, actor: &str) -> Result<DoneResult, BackendError> {
    let (store, _) = s.writable_store()?;
    let done = block_on(store.set_done(id, actor)).map_err(err)?;
    Ok(DoneResult {
        task: map(&done.task)?,
        unblocked: done.unblocked,
    })
}

pub(crate) fn task_unclaim(s: &State, id: i64, actor: &str) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    block_on(store.unclaim(id, actor)).map_err(err)
}

/// Force-release a task as the app, recording the decision in the dispatch audit trail
/// under the lane it was held on, so a "sent" mark for that lane never outlives it.
pub(crate) fn task_release(s: &State, id: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    let lane = block_on(store.require(id))
        .map_err(err)?
        .assigned_to
        .unwrap_or_else(|| APP_ACTOR.to_string());
    block_on(store.release(id, APP_ACTOR)).map_err(err)?;
    block_on(store.dispatch_log_add(id, &lane, "released", "")).map_err(err)
}

/// Move a task to the backlog: off its lane (recorded in the audit trail, so a "sent" mark
/// never outlives it), hidden from the board, never dispatched.
pub(crate) fn task_backlog(s: &State, id: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    let lane = block_on(store.require(id)).map_err(err)?.assigned_to;
    block_on(store.backlog(id, APP_ACTOR)).map_err(err)?;
    if let Some(lane) = lane {
        let _ = block_on(store.dispatch_log_add(id, &lane, "released", "moved to the backlog"));
    }
    Ok(())
}

/// Move a task to Ready as the app: off its lane (recorded in the audit trail, so a "sent"
/// mark never outlives it), the lane kept as where dispatching it again resumes.
pub(crate) fn task_ready(s: &State, id: i64, pending: Option<Pending>) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    let lane = block_on(store.require(id)).map_err(err)?.assigned_to;
    block_on(store.ready(id, APP_ACTOR, pending.map(Pending::as_str))).map_err(err)?;
    if let Some(lane) = lane {
        let _ = block_on(store.dispatch_log_add(id, &lane, "released", "moved to Ready"));
    }
    Ok(())
}

/// Each PR's live state, looked up with `gh`; one that can't be read is left out.
pub(crate) fn pr_statuses(urls: &[String]) -> Vec<PrStatus> {
    keitora_tasks::pr_status::fetch_all_blocking(urls)
        .into_iter()
        .map(|s| PrStatus {
            url: s.url,
            merge: s.merge.to_string(),
            ci: s.ci.to_string(),
        })
        .collect()
}

/// Bring a backlog, done or cancelled task back to `open`, unassigned. Refused (in the
/// store's words) for any other task.
pub(crate) fn task_reopen(s: &State, id: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    block_on(store.reopen(id, APP_ACTOR)).map_err(err).map(drop)
}

/// A human's Mark done: finish the task whoever holds it, as the app.
pub(crate) fn task_mark_done(s: &State, id: i64) -> Result<DoneResult, BackendError> {
    let (store, _) = s.writable_store()?;
    let done = block_on(store.force_done(id, APP_ACTOR)).map_err(err)?;
    Ok(DoneResult {
        task: map(&done.task)?,
        unblocked: done.unblocked,
    })
}

/// What Mark Done on a merged Ready card needs before it asks `gh`: the task's PR, the
/// worktree it came from, and its project (where that worktree is parked). A task without
/// a PR is refused.
pub(crate) struct MergedDoneTarget {
    pub(crate) url: String,
    pub(crate) worktree: Option<String>,
    pub(crate) config: ProjectConfig,
}

/// Read [`MergedDoneTarget`] of task `id` in the active project.
pub(crate) fn merged_done_target(s: &State, id: i64) -> Result<MergedDoneTarget, BackendError> {
    let (store, config) = s.writable_store()?;
    let task = block_on(store.require(id)).map_err(err)?;
    let url = task
        .pr_url
        .filter(|u| !u.is_empty())
        .ok_or_else(|| BackendError::Invalid(format!("task #{id} has no PR")))?;
    Ok(MergedDoneTarget {
        url,
        worktree: task.last_worktree,
        config,
    })
}

/// The PR at `url`'s head once it is merged; refused while it isn't, or when `gh` can't
/// tell.
pub(crate) fn merged_pr(url: &str) -> Result<keitora_tasks::park::MergedPr, BackendError> {
    keitora_tasks::park::merged_pr_blocking(url)
        .map_err(|e| BackendError::Unavailable(format!("could not read {url} with gh: {e}")))?
        .ok_or_else(|| BackendError::Invalid(format!("{url} is not merged")))
}

/// The agent that writes a task's title and its executable: the user's default CLI
/// (Claude for Antigravity), as the active project or the registry configures it, else as
/// the home finds it.
pub(crate) fn title_agent(
    s: &State,
) -> Result<
    (
        keitora_tasks::CliKind,
        String,
        Option<keitora_core::run::ToolEnv>,
    ),
    BackendError,
> {
    let user = s.load()?;
    let cli = keitora_core::auto_title::title_cli(user.default_cli);
    let project = active_config(&s.view, &user);
    keitora_tasks::resolve_provider_path(cli, project.as_ref(), &user)
        .filter(|p| !p.trim().is_empty())
        .or_else(|| s.discover()(cli))
        .map(|exe| (cli, exe, s.tool_env()))
        .ok_or_else(|| BackendError::Unavailable(format!("{} was not found", cli.spec().binary)))
}

/// Park `worktree` of `config` after `pr` merged; a failure is a skip, with its reason.
pub(crate) fn park_after_merge(
    config: &ProjectConfig,
    worktree: &str,
    pr: &keitora_tasks::park::MergedPr,
) -> ParkOutcome {
    match keitora_tasks::park::park_project_worktree(config, worktree, pr) {
        Ok(keitora_tasks::park::ParkOutcome::Parked { branch }) => ParkOutcome::Parked { branch },
        Ok(keitora_tasks::park::ParkOutcome::Skipped { reason }) | Err(reason) => {
            ParkOutcome::Skipped { reason }
        }
    }
}

pub(crate) fn task_delete(s: &State, id: i64) -> Result<(), BackendError> {
    let (store, _) = s.writable_store()?;
    block_on(store.delete(id)).map_err(err)
}

// ── Dispatch ─────────────────────────────────────────────────────────────────

/// How long a delivered dispatch holds its lane at most, waiting for the agent's turn to
/// show (the send settle timeout).
pub(crate) const SEND_SETTLE: Duration = Duration::from_secs(30);

/// A dispatch delivered to a lane: when, and the lane's hook row as it read then.
#[derive(Clone, Debug)]
pub(crate) struct Sent {
    at: Instant,
    state: String,
    heartbeat: String,
}

/// Pure: whether a dispatch `sent` into a lane still holds it at `now`, with the lane's row
/// reading `row`: until the agent's hook writes again (its row moves off the one read when
/// the dispatch was typed) or [`SEND_SETTLE`] passes. A later dispatch to the lane queues
/// meanwhile, so it never types into a turn that is just starting.
pub(crate) fn held(sent: &Sent, row: &WorktreeSession, now: Instant) -> bool {
    now.saturating_duration_since(sent.at) < SEND_SETTLE
        && row.state == sent.state
        && row.last_heartbeat == sent.heartbeat
}

/// The lanes a dispatch just typed into, by (resolved project, worktree).
#[derive(Default)]
pub(crate) struct SendHolds(Mutex<HashMap<(String, String), Sent>>);

impl SendHolds {
    /// Hold `worktree` of `project`, whose row read `row` when the dispatch was typed.
    pub(crate) fn mark(&self, project: &str, worktree: &str, row: &WorktreeSession, at: Instant) {
        let sent = Sent {
            at,
            state: row.state.clone(),
            heartbeat: row.last_heartbeat.clone(),
        };
        lock(&self.0).insert((project.to_string(), worktree.to_string()), sent);
    }

    /// Whether a dispatch still holds the lane at `now`; a hold that ended is forgotten.
    pub(crate) fn settling(
        &self,
        project: &str,
        worktree: &str,
        row: &WorktreeSession,
        now: Instant,
    ) -> bool {
        let key = (project.to_string(), worktree.to_string());
        let mut holds = lock(&self.0);
        match holds.get(&key) {
            Some(sent) if held(sent, row, now) => true,
            Some(_) => {
                holds.remove(&key);
                false
            }
            None => false,
        }
    }
}

/// A file dispatch typed into a lane: the lane's heartbeat as it read then, and whether
/// its agent has been seen in a turn since.
#[derive(Clone, Debug, Default)]
struct FileSend {
    heartbeat: String,
    turn_seen: bool,
}

/// The file dispatches typed into a lane and not yet closed, by (project, task id). In
/// memory only: after an app restart a sent note closes the next time its lane is free.
#[derive(Default)]
pub(crate) struct FileSends(Mutex<HashMap<(String, i64), FileSend>>);

impl FileSends {
    fn mark(&self, project: &str, task_id: i64, heartbeat: &str) {
        let sent = FileSend {
            heartbeat: heartbeat.to_string(),
            turn_seen: false,
        };
        lock(&self.0).insert((project.to_string(), task_id), sent);
    }

    /// The lane's agent was seen in a turn after the line was typed.
    fn saw_turn(&self, project: &str, task_id: i64) {
        if let Some(sent) = lock(&self.0).get_mut(&(project.to_string(), task_id)) {
            sent.turn_seen = true;
        }
    }

    fn sent(&self, project: &str, task_id: i64) -> Option<FileSend> {
        lock(&self.0).get(&(project.to_string(), task_id)).cloned()
    }

    fn clear(&self, project: &str, task_id: i64) {
        lock(&self.0).remove(&(project.to_string(), task_id));
    }
}

/// Pure: the detail recorded for an injection's final write result: empty on success; for
/// a terminated lane, how to recover; else the refusal's own words.
pub(crate) fn injection_detail(result: &Result<(), PaneError>, terminated: bool) -> String {
    match result {
        Ok(()) => String::new(),
        Err(_) if terminated => TERMINATED_DETAIL.to_string(),
        Err(e) => e.to_string(),
    }
}

/// A lane as a dispatch reads it, before anything is reserved.
pub(crate) struct Lane {
    pub(crate) gate: Gate,
    terminated: bool,
    /// Its session row, as the rail shows it.
    pub(crate) row: Option<WorktreeSession>,
}

impl State {
    /// `worktree` of the active project `config` as a dispatch reads it now. Only a home with
    /// its own shell lanes ever has a lane that may be typed into, and only one whose pane
    /// runs the worktree's agent.
    pub(crate) fn dispatch_lane(&self, config: &ProjectConfig, worktree: &str) -> Lane {
        let project = &config.project.name;
        let reg = self.project_by_name(project).map(|(key, _)| key);
        let terminated = reg
            .as_deref()
            .is_some_and(|k| self.is_terminated(k, worktree));
        let live = self.dispatch_may_type()
            && reg
                .as_deref()
                .is_some_and(|k| self.session_gen(k, worktree).is_some());
        let row = self
            .load()
            .ok()
            .and_then(|user| self.session_rows(&user, config).ok())
            .and_then(|rows| rows.into_iter().find(|r| r.worktree == worktree));
        let settling = row.as_ref().is_some_and(|r| {
            self.dispatch_holds
                .settling(project, worktree, r, Instant::now())
        });
        let agent = live
            && reg
                .as_deref()
                .is_some_and(|k| self.pane_runs_agent(k, worktree));
        // The gate reads the row as the rail shows it.
        let shown: Option<keitora_surfaces::WorktreeSession> = row.as_ref().and_then(map_one);
        let gate = dispatch_gate(shown.as_ref(), live, agent, settling);
        Lane {
            gate,
            terminated,
            row,
        }
    }

    /// Whether this home's sessions may ever be typed into: its own shell lanes.
    fn dispatch_may_type(&self) -> bool {
        self.home().real_projects()
    }

    /// Whether the app's own pane for `worktree` of the project resolved as `project`
    /// runs an agent now: a live binding whose foreground process is the worktree's registry
    /// CLI ([`State::pane_runs_agent`]). Real projects open a shell in every worktree, so a
    /// binding alone says nothing: a bare shell is not the app's to answer for.
    pub(crate) fn runs_agent_lane(&self, project: &str, worktree: &str) -> bool {
        self.project_by_name(project).is_some_and(|(key, _)| {
            self.session_gen(&key, worktree).is_some() && self.pane_runs_agent(&key, worktree)
        })
    }

    /// Type `task`'s dispatch steps into `worktree`'s session, rendered for the CLI the
    /// registry says it runs: the audit decision and the caller's answer, and the write's
    /// detail. The panes type only into a running session whose pane runs the worktree's
    /// agent CLI. With the fork's dispatch workflow off (`workflow` false) the built-in
    /// prompt is upstream's, which finishes with `task done`.
    fn inject(
        &self,
        config: &ProjectConfig,
        worktree: &str,
        task: &keitora_tasks::Task,
        workflow: bool,
    ) -> (Injection, String) {
        let project = &config.project.name;
        let cli = self
            .project_by_name(project)
            .and_then(|(key, _)| self.cli_of(&key, worktree))
            .unwrap_or(keitora_tasks::CliKind::Claude);
        let ctx = DispatchContext { task, worktree };
        let steps = render_steps_for(config.dispatch.steps_for(cli), &ctx, workflow);
        let key = SessionKey {
            project: project.clone(),
            worktree: worktree.to_string(),
        };
        let delay_ms = u32::try_from(SUBMIT_DELAY.as_millis()).unwrap_or(u32::MAX);
        let (result, sent_any) = inject_steps(&steps, INTER_STEP_DELAY, |line| {
            self.panes.write_line(&key, line, delay_ms)
        });
        let detail = injection_detail(&result, self.panes.is_terminated(&key));
        (
            injection_outcome(result.is_ok(), sent_any, worktree, &detail),
            detail,
        )
    }
}

/// Pure: why a board dispatch that types nothing stays queued on `worktree`: a bare shell
/// says no agent runs there (never "busy", which reads as a running
/// agent); anything else names the gate's reason.
pub(crate) fn queue_reason(gate: &Gate, worktree: &str, terminated: bool) -> String {
    match gate {
        Gate::NoAgent if !terminated => format!("no agent runs in {worktree} — reserved"),
        _ => queued_reason(worktree, terminated),
    }
}

/// Who is asking for a dispatch, which decides the up-front checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A board drag, the card's Dispatch or the card menu: a card pending (assigned, not
    /// yet sent) on another lane may move here.
    Board,
    /// A CLI dispatch request (`keitora task dispatch`): the worktree name is checked, and
    /// a card reserved to another lane is refused (release it first). Like a board drop it
    /// assigns the card at once, whatever the session state.
    Request,
}

/// What a lane did when asked to send its front pending card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrontSend {
    /// The lane isn't free, has nothing pending, or (the pump) its front card failed and
    /// the session hasn't reported since.
    Nothing,
    /// The card's prompt reached the session (`reason`: a partial-send note).
    Sent {
        task_id: i64,
        reason: Option<String>,
    },
    /// Nothing reached the pane; the card stays pending (logged `failed`).
    Failed { task_id: i64, reason: String },
}

/// Every lane input the rules read, loaded once per apply or pump.
pub(crate) struct Lanes {
    pub(crate) tasks: Vec<TaskWithDeps>,
    /// Ids of cards already typed into their lane's session and not yet claimed.
    pub(crate) sent: HashSet<i64>,
}

impl Lanes {
    fn load(store: &SqliteBackend, config: &ProjectConfig) -> Result<Self, BackendError> {
        let filter = ListFilter::default().or_archive_days(config.tasks.archive_days);
        let tasks = block_on(store.list(&filter)).map_err(err)?;
        let sent = block_on(store.dispatched_reservations())
            .map_err(err)?
            .into_iter()
            .map(|r| r.task_id)
            .collect();
        Ok(Lanes { tasks, sent })
    }

    /// What the lane's tasks hold it on (an active task, a sent card not yet claimed), or
    /// the gate's state when they don't; `None` when it is free.
    fn hold(&self, worktree: &str, gate: &Gate) -> Option<LaneHold> {
        lane_hold(&self.tasks, worktree, gate_state(gate), &self.sent)
    }

    /// The lane's pending card ids, in send order.
    fn queue(&self, worktree: &str) -> Vec<i64> {
        lane_queue(&self.tasks, worktree, &self.sent)
            .iter()
            .map(|t| t.task.id)
            .collect()
    }

    /// Record a fresh reserve so the rules see it without a re-read.
    fn upsert(&mut self, twd: TaskWithDeps) {
        match self.tasks.iter_mut().find(|t| t.task.id == twd.task.id) {
            Some(t) => *t = twd,
            None => self.tasks.push(twd),
        }
    }
}

/// Pure: the session state the lane rules read for a lane whose gate is `gate`: only `Go`
/// reads idle; a lane that can't take a send now reads as what keeps it.
pub(crate) fn gate_state(gate: &Gate) -> &str {
    match gate {
        Gate::Go => "idle",
        Gate::Offline => "offline",
        Gate::NotIdle(state) => state.as_str(),
        Gate::Starting => "starting",
        Gate::SendSettling => "taking a send",
        Gate::NoAgent => "running no agent",
    }
}

/// Pure: why a card left pending on `worktree` waits there, `ahead` cards behind its front:
/// what its tasks hold the lane on first, else the gate's own reason (as a queued board
/// dispatch says it), else its place in the queue.
pub(crate) fn pending_outcome_reason(
    worktree: &str,
    task_hold: Option<&LaneHold>,
    gate: &Gate,
    terminated: bool,
    ahead: usize,
) -> String {
    match task_hold {
        Some(h @ (LaneHold::Working(_) | LaneHold::AwaitingClaim(_))) => {
            pending_reason(worktree, Some(h), ahead)
        }
        _ if *gate != Gate::Go => {
            let why = queue_reason(gate, worktree, terminated);
            match ahead {
                0 => why,
                1 => format!("{why}, behind 1 card"),
                n => format!("{why}, behind {n} cards"),
            }
        }
        _ => pending_reason(worktree, None, ahead),
    }
}

/// What the lane pump remembers between passes: per `(project, worktree)`, the card whose
/// send last failed and the session heartbeat then. The pump doesn't retry that card until
/// the session reports again, so a failing pane can't spin it (each attempt writes the
/// dispatch log). A board dispatch always tries.
#[derive(Default)]
pub(crate) struct SendMisses(Mutex<HashMap<(String, String), (i64, String)>>);

impl SendMisses {
    fn key(project: &str, worktree: &str) -> (String, String) {
        (project.to_string(), worktree.to_string())
    }

    /// Whether the pump skips `task_id` on the lane, its session now at `heartbeat`.
    pub(crate) fn skip(
        &self,
        project: &str,
        worktree: &str,
        task_id: i64,
        heartbeat: &str,
    ) -> bool {
        lock(&self.0)
            .get(&Self::key(project, worktree))
            .is_some_and(|(id, hb)| *id == task_id && hb == heartbeat)
    }

    pub(crate) fn record(&self, project: &str, worktree: &str, task_id: i64, heartbeat: &str) {
        lock(&self.0).insert(
            Self::key(project, worktree),
            (task_id, heartbeat.to_string()),
        );
    }

    pub(crate) fn clear(&self, project: &str, worktree: &str) {
        lock(&self.0).remove(&Self::key(project, worktree));
    }
}

impl State {
    /// Send `worktree`'s front pending card when the lane is free: its gate says go, and
    /// its tasks don't hold it ([`lane_hold`]). `auto` is the lane pump, which skips a card
    /// whose last send failed until the session reports again ([`SendMisses`]); a board
    /// dispatch always tries. Logs the attempt: `dispatched`, or `failed` with why.
    fn send_front(
        &self,
        store: &SqliteBackend,
        config: &ProjectConfig,
        lanes: &mut Lanes,
        worktree: &str,
        auto: bool,
    ) -> FrontSend {
        let lane = self.dispatch_lane(config, worktree);
        let (Gate::Go, Some(row)) = (&lane.gate, &lane.row) else {
            return FrontSend::Nothing;
        };
        if lanes.hold(worktree, &lane.gate).is_some() {
            return FrontSend::Nothing;
        }
        let Some(&task_id) = lanes.queue(worktree).first() else {
            return FrontSend::Nothing;
        };
        let project = config.project.name.clone();
        if auto
            && self
                .send_misses
                .skip(&project, worktree, task_id, &row.last_heartbeat)
        {
            return FrontSend::Nothing;
        }
        let Some(task) = lanes
            .tasks
            .iter()
            .find(|t| t.task.id == task_id)
            .map(|t| t.task.clone())
        else {
            return FrontSend::Nothing;
        };
        let (injected, detail) = self.inject(config, worktree, &task, true);
        if injected.dispatched {
            self.dispatch_holds
                .mark(&project, worktree, row, Instant::now());
            if task.source.is_some() {
                self.file_sends.mark(&project, task_id, &row.last_heartbeat);
            }
        }
        if let Err(e) =
            block_on(store.dispatch_log_add(task_id, worktree, injected.decision, &detail))
        {
            eprintln!(
                "keitora-app: {} #{task_id} on {worktree} but couldn't log it: {e}",
                injected.decision
            );
        }
        if injected.dispatched {
            lanes.sent.insert(task_id);
            self.send_misses.clear(&project, worktree);
            FrontSend::Sent {
                task_id,
                reason: injected.reason,
            }
        } else {
            eprintln!("keitora-app: sending #{task_id} to {project}/{worktree} failed: {detail}");
            self.send_misses
                .record(&project, worktree, task_id, &row.last_heartbeat);
            FrontSend::Failed {
                task_id,
                reason: injected
                    .reason
                    .unwrap_or_else(|| failed_send_reason(worktree, &detail)),
            }
        }
    }

    /// Close the file dispatches `worktree`'s agent has ended its turn on: the lane is free
    /// again and its hook has written since the line was typed ([`file_turn_ended`]). The
    /// note is marked done (nobody claims or reviews it: the project's records say how the
    /// work went), and the lane that asked is owed one line saying so.
    fn close_file_notes(
        &self,
        store: &SqliteBackend,
        config: &ProjectConfig,
        lanes: &mut Lanes,
        worktree: &str,
    ) {
        let open: Vec<(i64, keitora_tasks::TaskSource, Option<String>)> = lanes
            .tasks
            .iter()
            .filter(|t| {
                t.task.status == "open"
                    && t.task.assigned_to.as_deref() == Some(worktree)
                    && lanes.sent.contains(&t.task.id)
            })
            .filter_map(|t| {
                let source = t.task.source.clone()?;
                Some((t.task.id, source, t.task.created_by.clone()))
            })
            .collect();
        if open.is_empty() {
            return;
        }
        let lane = self.dispatch_lane(config, worktree);
        let Some(row) = &lane.row else {
            return;
        };
        let project = &config.project.name;
        for (id, source, asked_by) in open {
            // A session that reads busy or waiting is in the turn the line started.
            if matches!(lane.gate, Gate::NotIdle(_)) {
                self.file_sends.saw_turn(project, id);
            }
            let sent = self.file_sends.sent(project, id);
            if !file_turn_ended(
                lane.gate == Gate::Go,
                sent.as_ref().is_some_and(|s| s.turn_seen),
                sent.as_ref().map(|s| s.heartbeat.as_str()),
                &row.last_heartbeat,
            ) {
                continue;
            }
            let done = match block_on(store.force_done(id, APP_ACTOR)) {
                Ok(done) => done,
                Err(e) => {
                    eprintln!(
                        "keitora-app: couldn't close dispatch {} (#{id}): {e}",
                        source.dispatch_id
                    );
                    continue;
                }
            };
            self.file_sends.clear(project, id);
            lanes.sent.remove(&id);
            if let Some(t) = lanes.tasks.iter_mut().find(|t| t.task.id == id) {
                t.task = done.task;
            }
            eprintln!(
                "keitora-app: {project}/{worktree} ended its turn on dispatch {}",
                source.dispatch_id
            );
            // Only a lane of this project can be told, and never the lane itself.
            let asker = asked_by.filter(|a| a != worktree && config.worktrees().contains(a));
            if let Some(asker) = asker {
                let line = collapse(&file_finished_line(&source, worktree));
                self.lane_notices.owe(project, &asker, line, Instant::now());
            }
        }
    }

    /// The pool lanes of `config` as auto-pick reads them, mid-transfer lanes left out.
    fn pool_lanes(
        &self,
        store: &SqliteBackend,
        config: &ProjectConfig,
        lanes: &Lanes,
    ) -> Vec<PoolLane> {
        let project = &config.project.name;
        let log = block_on(store.dispatch_log_list(AUTO_PICK_LOG_SCAN)).unwrap_or_default();
        config
            .dispatch_pool()
            .into_iter()
            .filter(|w| !self.transfers.is_transferring(project, w))
            .map(|w| {
                let gate = self.dispatch_lane(config, &w).gate;
                PoolLane {
                    free: gate == Gate::Go && lanes.hold(&w, &gate).is_none(),
                    queue_len: lanes.queue(&w).len(),
                    last_dispatched: last_dispatched(&log, &w),
                    worktree: w,
                }
            })
            .collect()
    }
}

/// How many recent dispatch-log entries auto-pick reads for each lane's last send.
const AUTO_PICK_LOG_SCAN: i64 = 500;

/// Assign the task to `worktree`'s lane at once, then send the lane's front pending card if
/// the lane is free (its gate says go and its tasks don't hold it); otherwise the task
/// waits there, pending, and the lane pump ([`pump_lanes`]) sends it later. An empty
/// `worktree` auto-picks one from the dispatch pool. A refusal (an unknown lane, one
/// outside the pool or mid-transfer, or the task's own: blocked, finished, sent elsewhere)
/// comes before anything is reserved; once reserved the answer is never an error (a retry
/// would type it twice), and the audit rows are best-effort.
pub(crate) fn dispatch(
    s: &State,
    worktree: &str,
    id: i64,
) -> Result<DispatchOutcome, BackendError> {
    let (store, config) = s.writable_store()?;
    if !s.dispatch_workflow() {
        return apply_upstream(s, &store, &config, worktree, id, Mode::Board);
    }
    apply(s, &store, &config, worktree, id, Mode::Board)
}

/// The body of [`dispatch`], shared with the CLI request serve ([`serve_dispatch_requests`])
/// so both go through one gate, one reserve, one send and one audit trail, on `store` of
/// the project `config`.
fn apply(
    s: &State,
    store: &SqliteBackend,
    config: &ProjectConfig,
    worktree: &str,
    id: i64,
    mode: Mode,
) -> Result<DispatchOutcome, BackendError> {
    // Held from the lane reads to the hold mark.
    let _gate = lock(&s.send_gate);
    let mut lanes = Lanes::load(store, config)?;
    let project = config.project.name.clone();
    let twd = block_on(store.get(id)).map_err(err)?;
    let worktree = if worktree.is_empty() {
        let pool = s.pool_lanes(store, config, &lanes);
        if pool.is_empty() {
            return Err(BackendError::Invalid(EMPTY_POOL_REFUSAL.to_string()));
        }
        let Some(t) = twd.as_ref() else {
            return Err(BackendError::NotFound(format!("task #{id}")));
        };
        auto_pick(t, &pool).ok_or_else(|| BackendError::Invalid(EMPTY_POOL_REFUSAL.into()))?
    } else {
        worktree.to_string()
    };
    let worktree = worktree.as_str();
    if mode == Mode::Board {
        if let Some(why) = unknown_worktree_refusal(worktree, &config.worktrees()) {
            return Err(BackendError::Invalid(why));
        }
    }
    if s.transfers.is_transferring(&project, worktree) {
        return Err(BackendError::Invalid(transfer_refusal(worktree)));
    }
    let refusal = match mode {
        Mode::Request => request_refusal(twd.as_ref(), id, worktree, &config.worktrees()),
        Mode::Board => board_refusal(twd.as_ref(), id, worktree, &lanes.sent),
    };
    if let Some(why) = refusal {
        return Err(BackendError::Invalid(why));
    }
    if !config.in_dispatch_pool(worktree) {
        return Err(BackendError::Invalid(pool_refusal(worktree)));
    }
    let twd = twd.ok_or_else(|| BackendError::NotFound(format!("task #{id}")))?;
    // A pending card dragged from another lane moves: released there first.
    if let Some(from) = twd.task.assigned_to.as_deref().filter(|a| *a != worktree) {
        block_on(store.release(id, APP_ACTOR)).map_err(err)?;
        let _ = block_on(store.dispatch_log_add(
            id,
            from,
            "released",
            &format!("moved to @{worktree}"),
        ));
    }
    let task = match block_on(store.dispatch_reserve(id, APP_ACTOR, worktree)).map_err(err)? {
        ReserveOutcome::AlreadyDispatched => {
            return Ok(DispatchOutcome {
                dispatched: true,
                reason: Some(ALREADY_DISPATCHED.to_string()),
                worktree: Some(worktree.to_string()),
            })
        }
        ReserveOutcome::Reserved(task) => task,
    };
    lanes.upsert(TaskWithDeps { task, ..twd });
    // From here on never an error: the task is reserved, and a retry would send it twice.
    let outcome = match s.send_front(store, config, &mut lanes, worktree, false) {
        FrontSend::Sent { task_id, reason } if task_id == id => DispatchOutcome {
            dispatched: true,
            reason,
            worktree: Some(worktree.to_string()),
        },
        FrontSend::Failed { task_id, reason } if task_id == id => DispatchOutcome {
            dispatched: false,
            reason: Some(reason),
            worktree: Some(worktree.to_string()),
        },
        front => {
            let lane = s.dispatch_lane(config, worktree);
            let queue = lanes.queue(worktree);
            let ahead = queue.iter().position(|&q| q == id).unwrap_or(queue.len());
            let hold = lanes.hold(worktree, &lane.gate);
            let mut reason =
                pending_outcome_reason(worktree, hold.as_ref(), &lane.gate, lane.terminated, ahead);
            // The card ahead of it failed to send just now: say so too.
            if let FrontSend::Failed {
                task_id,
                reason: why,
            } = &front
            {
                reason = format!("{reason}; sending #{task_id} failed: {why}");
            }
            if let Err(e) = block_on(store.dispatch_log_add(id, worktree, "queued", "")) {
                eprintln!("keitora-app: queued #{id} on {worktree} but couldn't log it: {e}");
            }
            DispatchOutcome {
                dispatched: false,
                reason: Some(reason),
                worktree: Some(worktree.to_string()),
            }
        }
    };
    Ok(outcome)
}

// ── Upstream's dispatch (the fork's workflow off) ─────────────────────────────

/// Pure: upstream's refusal of a CLI request against the lane's [`Gate`], before anything
/// is reserved: the task's own refusals first, then the session's (by the state the gate
/// read), then an unready session in its own words.
pub(crate) fn gated_request_refusal(
    task: Option<&TaskWithDeps>,
    task_id: i64,
    worktree: &str,
    configured: &[String],
    gate: &Gate,
) -> Option<String> {
    let state = match gate {
        Gate::Offline => "offline",
        Gate::NotIdle(state) => state.as_str(),
        Gate::Go | Gate::Starting | Gate::SendSettling | Gate::NoAgent => "idle",
    };
    upstream_request_refusal(task, task_id, worktree, configured, state).or_else(|| match gate {
        Gate::Starting => Some(not_ready_refusal(worktree, "starting")),
        Gate::SendSettling => Some(not_ready_refusal(
            worktree,
            "a send to it is still settling",
        )),
        Gate::NoAgent => Some(not_ready_refusal(worktree, "no agent runs in its shell")),
        Gate::Go | Gate::Offline | Gate::NotIdle(_) => None,
    })
}

/// Upstream's dispatch, while the fork's dispatch workflow is off: reserve the task to
/// `worktree`, then type it into the lane's session when the lane can take it now (the
/// home's server runs it, its agent is idle, and no dispatch is still settling into it);
/// otherwise a board drop leaves it queued there, to be dispatched again by hand. A CLI
/// request is refused up front unless the session can take it now, and one whose send
/// misses leaves nothing reserved. Nothing auto-picks a lane and there is no pool. A
/// refusal comes before anything is reserved; once reserved the answer is never an error
/// (a retry would type it twice), and the audit row is best-effort.
fn apply_upstream(
    s: &State,
    store: &SqliteBackend,
    config: &ProjectConfig,
    worktree: &str,
    id: i64,
    mode: Mode,
) -> Result<DispatchOutcome, BackendError> {
    if worktree.is_empty() {
        return Err(BackendError::Invalid(WORKFLOW_OFF_AUTO.into()));
    }
    if mode == Mode::Board {
        if let Some(why) = unknown_worktree_refusal(worktree, &config.worktrees()) {
            return Err(BackendError::Invalid(why));
        }
    }
    let project = config.project.name.clone();
    if s.transfers.is_transferring(&project, worktree) {
        return Err(BackendError::Invalid(transfer_refusal(worktree)));
    }
    // Held from the gate read to the hold mark.
    let _gate = lock(&s.send_gate);
    // Read before the reserve, so nothing is reserved on a refusal.
    let lane = s.dispatch_lane(config, worktree);
    // A request is refused up front; note whether the task was already reserved here (a
    // card queued on this lane), so a send that misses leaves it as it was.
    let mut reserved_before = false;
    if mode == Mode::Request {
        let twd = block_on(store.get(id)).map_err(err)?;
        if let Some(why) =
            gated_request_refusal(twd.as_ref(), id, worktree, &config.worktrees(), &lane.gate)
        {
            return Err(BackendError::Invalid(why));
        }
        reserved_before = twd.is_some_and(|t| t.task.assigned_to.as_deref() == Some(worktree));
    }
    let task = match block_on(store.dispatch_reserve(id, APP_ACTOR, worktree)).map_err(err)? {
        ReserveOutcome::AlreadyDispatched => {
            return Ok(DispatchOutcome {
                dispatched: true,
                reason: Some(ALREADY_DISPATCHED.to_string()),
                worktree: Some(worktree.to_string()),
            })
        }
        ReserveOutcome::Reserved(task) => task,
    };
    let (decision, detail, mut outcome) = match (&lane.gate, &lane.row) {
        (Gate::Go, Some(row)) => {
            let (injected, detail) = s.inject(config, worktree, &task, false);
            if injected.dispatched {
                s.dispatch_holds
                    .mark(&project, worktree, row, Instant::now());
            }
            let outcome = DispatchOutcome {
                dispatched: injected.dispatched,
                reason: injected.reason,
                worktree: Some(worktree.to_string()),
            };
            (injected.decision, detail, outcome)
        }
        (gate, _) => (
            "queued",
            String::new(),
            DispatchOutcome {
                dispatched: false,
                reason: Some(queue_reason(gate, worktree, lane.terminated)),
                worktree: Some(worktree.to_string()),
            },
        ),
    };
    if let Err(e) = block_on(store.dispatch_log_add(id, worktree, decision, &detail)) {
        eprintln!("keitora-app: {decision} #{id} on {worktree} but couldn't log it: {e}");
    }
    // A request that sent nothing leaves nothing behind: undo the reserve it made (a
    // partial inject reports dispatched and is kept, since the agent has input).
    // Best-effort, like the audit rows; the outcome stays not-dispatched either way.
    if mode == Mode::Request && !outcome.dispatched {
        if !reserved_before {
            let _ = block_on(store.release(id, APP_ACTOR));
            let _ = block_on(store.dispatch_log_add(id, worktree, "released", "nothing was sent"));
        }
        outcome.reason = Some(request_miss_reason(worktree, &detail, reserved_before));
    }
    Ok(outcome)
}

// ── The lane pump ────────────────────────────────────────────────────────────

/// Send each pool lane's front pending card once its lane is free, for the projects
/// resolved as `names`: what makes a pending card go out when its session turns idle, its
/// active task finishes, or the card ahead of it is claimed. Run on the backend's worker
/// by the poll, after the CLI requests and under the same rule (no other Keitora app holds
/// the `status.db`; it pumps then). A project with nothing reserved to a lane, or no pool
/// lane whose pane runs an agent, is only read, never opened writable.
pub(crate) fn pump_lanes(s: &State, parsed: &Parsed, names: &[String]) {
    for name in names {
        if !s.is_live() {
            return;
        }
        if let Err(e) = pump_project(s, parsed, name) {
            eprintln!(
                "keitora-app: couldn't send the pending tasks of {name}: {}",
                e.message()
            );
        }
    }
}

fn pump_project(s: &State, parsed: &Parsed, name: &str) -> Result<(), BackendError> {
    // Upstream's lanes don't send by themselves.
    if !parsed.user.fork.dispatch_workflow() {
        return Ok(());
    }
    let (_, ticked) = resolve_unique(name, &parsed.configs, |(_, c)| c.project.name.as_str())?;
    if ticked.tasks.backend != "sqlite" {
        return Ok(());
    }
    let reserved = match open_task_db(&ticked.tasks.db_path).map_err(BackendError::Failed)? {
        Some(local) => local.has_reserved_tasks(),
        None => false,
    };
    // Only a lane whose pane runs an agent can take a send.
    if !reserved
        || !ticked
            .dispatch_pool()
            .iter()
            .any(|w| s.runs_agent_lane(name, w))
    {
        return Ok(());
    }
    if !s.home().live_requests_open() {
        return Ok(());
    }
    // Resolved afresh for the pump: the tick's read only found the rows.
    let config = sqlite_project(s.project_config_by_name_in(&parsed.user, name)?.1)?;
    let store = s.task_store_for_write(&config.tasks.db_path)?;
    let _gate = lock(&s.send_gate);
    let mut lanes = Lanes::load(&store, &config)?;
    for worktree in config.dispatch_pool() {
        if !s.is_live() {
            break;
        }
        if s.transfers.is_transferring(name, &worktree) {
            continue;
        }
        s.close_file_notes(&store, &config, &mut lanes, &worktree);
        if let FrontSend::Sent { task_id, .. } =
            s.send_front(&store, &config, &mut lanes, &worktree, true)
        {
            eprintln!("keitora-app: sent pending #{task_id} to {name}/{worktree}");
        }
    }
    Ok(())
}

// ── CLI dispatch requests ────────────────────────────────────────────────────

/// `config` when its task store is SQLite.
fn sqlite_project(config: ProjectConfig) -> Result<ProjectConfig, BackendError> {
    if config.tasks.backend != "sqlite" {
        return Err(BackendError::Unavailable(format!(
            "the {} task store is not served here",
            config.tasks.backend
        )));
    }
    Ok(config)
}

/// Serve the pending CLI dispatch requests (`keitora task dispatch`) of the projects
/// resolved as `names`, oldest first, each through [`apply`] in request mode, and record
/// each outcome on its row. Only while no other
/// Keitora app holds the `status.db` ([`crate::real::Home::live_requests_open`]: that app
/// serves them then), on the backend's worker (so a request can't race a board dispatch). A
/// store with nothing to take or expire is never opened writable. Each request is taken with
/// a compare-and-set, so it runs once; rows older than [`REQUEST_MAX_AGE_SECS`] are refused
/// unprocessed. A request names its lane, or none for the app to auto-pick one from the
/// dispatch pool (its row is then pointed at the picked lane). Only requests for a lane
/// whose pane runs an agent, or an auto-pick, are taken ([`takes_request`]); a request for a
/// bare-shell lane is left as filed. The caller has read that the status.db is free;
/// `parsed` is the registry and configs its tick read, which the look for pending rows
/// uses, and a project with one is resolved afresh before it is served.
pub(crate) fn serve_dispatch_requests(s: &State, parsed: &Parsed, names: &[String]) {
    for name in names {
        if !s.is_live() {
            return;
        }
        if let Err(e) = serve_project_requests(s, parsed, name) {
            eprintln!(
                "keitora-app: couldn't serve the dispatch requests of {name}: {}",
                e.message()
            );
        }
    }
}

/// Pure: whether a run takes a pending request for a worktree, filed at
/// `created_at` (SQLite's UTC `YYYY-MM-DD HH:MM:SS`), at `now`: only one for a lane whose
/// pane runs an agent (`agent`) or an auto-pick (`auto`: no lane named), filed less than
/// [`REQUEST_MAX_AGE_SECS`] ago. A request for a bare shell (or a worktree with no shell)
/// is left exactly as filed: not claimed, not answered, nothing reserved or logged; an
/// older one is refused as expired.
pub(crate) fn takes_request(
    agent: bool,
    auto: bool,
    created_at: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    (agent || auto) && filed_within(created_at, now, REQUEST_MAX_AGE_SECS)
}

/// Pure: whether a row filed at `created_at` (SQLite's UTC `YYYY-MM-DD HH:MM:SS`) is under
/// `max_secs` old at `now`; an unreadable time is not.
pub(crate) fn filed_within(
    created_at: &str,
    now: chrono::DateTime<chrono::Utc>,
    max_secs: i64,
) -> bool {
    let Ok(at) = chrono::NaiveDateTime::parse_from_str(created_at, "%Y-%m-%d %H:%M:%S") else {
        return false;
    };
    let age = now.naive_utc().signed_duration_since(at).num_seconds();
    (0..max_secs).contains(&age)
}

fn serve_project_requests(s: &State, parsed: &Parsed, name: &str) -> Result<(), BackendError> {
    let (_, ticked) = resolve_unique(name, &parsed.configs, |(_, c)| c.project.name.as_str())?;
    let db = sqlite_project(ticked.clone())?.tasks.db_path;
    // Whether another Keitora app now holds the status.db (it owns the requests then).
    let shut = || !s.home().live_requests_open();
    // Only the requests for lanes whose pane runs an agent.
    let takes = |req: &keitora_tasks::DispatchRequest| {
        takes_request(
            s.runs_agent_lane(name, &req.worktree),
            req.worktree.is_empty(),
            &req.created_at,
            chrono::Utc::now(),
        )
    };
    // A request past its age, which the pass refuses as expired.
    let expired = |req: &keitora_tasks::DispatchRequest| {
        !filed_within(&req.created_at, chrono::Utc::now(), REQUEST_MAX_AGE_SECS)
    };
    let any = match open_task_db(&db).map_err(BackendError::Failed)? {
        Some(local) => local
            .dispatch_requests_pending()
            .is_ok_and(|rows| rows.iter().any(|r| takes(r) || expired(r))),
        None => false,
    };
    if !any {
        return Ok(());
    }
    // Read again before the task DB is opened writable: an app that started since the pass
    // began (here or in an earlier project) owns it now.
    if shut() {
        return Ok(());
    }
    // Resolved afresh for the serve: the tick's read only found the rows.
    let config = sqlite_project(s.project_config_by_name_in(&parsed.user, name)?.1)?;
    // Off, requests are served as upstream's (refused unless the session takes it now).
    let workflow = s.dispatch_workflow();
    // That read covers the first begin; each later one reads again.
    let mut gate_read = true;
    let (store, local) = s.writable_request_stores(&config)?;
    match local.dispatch_requests_expire(REQUEST_MAX_AGE_SECS) {
        Ok(0) => {}
        Ok(n) => eprintln!("keitora-app: {n} dispatch requests expired unprocessed in {name}"),
        Err(e) => eprintln!("keitora-app: dispatch request expiry failed: {e}"),
    }
    let pending = local
        .dispatch_requests_pending()
        .map_err(|e| BackendError::Failed(e.to_string()))?;
    for req in pending {
        if !s.is_live() {
            break;
        }
        if !takes(&req) {
            continue;
        }
        // A Keitora app that started mid-pass takes the rest. Read only before a begin: a row
        // once begun always runs to its outcome, since nothing recovers one left running.
        if !std::mem::take(&mut gate_read) && shut() {
            break;
        }
        match local.dispatch_request_begin(req.id) {
            Ok(true) => {}
            Ok(false) => continue, // another pass took it
            Err(e) => {
                eprintln!(
                    "keitora-app: dispatch request {}: cannot begin: {e}",
                    req.id
                );
                continue;
            }
        }
        // A claimed row never stays claimed: a bug applying it refuses it.
        let result = catch_unwind(AssertUnwindSafe(|| {
            let apply = if workflow { apply } else { apply_upstream };
            apply(
                s,
                &store,
                &config,
                &req.worktree,
                req.task_id,
                Mode::Request,
            )
        }))
        .unwrap_or_else(|_| Err(BackendError::Failed("could not serve the request".into())));
        // An auto-pick's row names the lane it went to.
        let target = match &result {
            Ok(o) => o.worktree.clone().unwrap_or_else(|| req.worktree.clone()),
            Err(_) => req.worktree.clone(),
        };
        if target != req.worktree {
            if let Err(e) = local.dispatch_request_retarget(req.id, &target) {
                eprintln!(
                    "keitora-app: dispatch request {}: cannot record its lane: {e}",
                    req.id
                );
            }
        }
        let result = result.map_err(|e| e.message().to_string());
        let (status, reason) = if workflow {
            request_outcome(result.map(|o| o.reason))
        } else {
            upstream_request_outcome(result.map(|o| (o.dispatched, o.reason)))
        };
        eprintln!(
            "keitora-app: dispatch request {} ({name}: task #{} → {}, by {}): {status} {reason}",
            req.id,
            req.task_id,
            if target.is_empty() { "(auto)" } else { &target },
            req.requested_by
        );
        if let Err(e) = local.dispatch_request_resolve(req.id, status, &reason) {
            eprintln!(
                "keitora-app: dispatch request {}: cannot record outcome: {e}",
                req.id
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "tasks_tests.rs"]
mod tests;
