//! The board's task types, shaped like `src/lib/tasks.ts` and `src/lib/dispatch.ts` (and
//! the Rust `keitora_tasks` models they mirror).
//!
//! Status and priority are enums with the TS spellings. Optional fields accept an absent
//! key, so a fixture can leave out what a task doesn't have.

use std::ops::Deref;

use serde::{Deserialize, Serialize};

/// A task's lifecycle state.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Open,
    Active,
    /// The assignee finished and the work awaits a human, who marks it done. The task
    /// keeps its assignee, and so its board lane, meanwhile.
    Review,
    /// Work in a worktree is paused on a next step outside it (its [`Task::pending`]); the
    /// task leaves its lane but remembers it as [`Task::last_worktree`].
    Ready,
    Backlog,
    Done,
    Cancelled,
}

impl TaskStatus {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Open => "open",
            TaskStatus::Active => "active",
            TaskStatus::Review => "review",
            TaskStatus::Ready => "ready",
            TaskStatus::Backlog => "backlog",
            TaskStatus::Done => "done",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    /// Done or cancelled: the card never dispatches, queues or releases again.
    pub fn is_terminal(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Cancelled)
    }
}

/// A task's priority.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

impl Priority {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::High => "high",
            Priority::Urgent => "urgent",
        }
    }

    /// The board's `PRIORITY_RANK`: urgent first (0), low last (3).
    pub fn rank(self) -> u8 {
        match self {
            Priority::Urgent => 0,
            Priority::High => 1,
            Priority::Normal => 2,
            Priority::Low => 3,
        }
    }
}

/// What a Ready task waits on (its `pending` field), in the order the picker lists them.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Pending {
    Planning,
    Implementation,
    Merge,
    CiPlaytest,
    EditorPlaytest,
    QuietMachine,
    Unblocking,
}

impl Pending {
    pub const ALL: [Pending; 7] = [
        Pending::Planning,
        Pending::Implementation,
        Pending::Merge,
        Pending::CiPlaytest,
        Pending::EditorPlaytest,
        Pending::QuietMachine,
        Pending::Unblocking,
    ];

    /// The wire spelling (`keitora_tasks::PENDING`).
    pub fn as_str(self) -> &'static str {
        match self {
            Pending::Planning => "planning",
            Pending::Implementation => "implementation",
            Pending::Merge => "merge",
            Pending::CiPlaytest => "ci_playtest",
            Pending::EditorPlaytest => "editor_playtest",
            Pending::QuietMachine => "quiet_machine",
            Pending::Unblocking => "unblocking",
        }
    }

    /// The value a wire spelling names, if any.
    pub fn parse(s: &str) -> Option<Pending> {
        Pending::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// What the board calls it.
    pub fn label(self) -> &'static str {
        match self {
            Pending::Planning => "Planning",
            Pending::Implementation => "Implementation",
            Pending::Merge => "Merge",
            Pending::CiPlaytest => "CI Playtest",
            Pending::EditorPlaytest => "Editor Playtest",
            Pending::QuietMachine => "Quiet Machine",
            Pending::Unblocking => "Unblocking",
        }
    }

    /// What it means, for a tooltip.
    pub fn hint(self) -> &'static str {
        match self {
            Pending::Planning => "not started yet",
            Pending::Implementation => "the workflow loop",
            Pending::Merge => "waiting for the GitHub merge queue",
            Pending::CiPlaytest => "waiting for the tests on a [ci] push to its PR",
            Pending::EditorPlaytest => "build and play it locally",
            Pending::QuietMachine => "a local run that needs the machine to itself",
            Pending::Unblocking => "can't make progress yet; kept for later",
        }
    }
}

/// A pull request's live state, as `gh` reports it (`keitora_tasks::pr_status::PrStatus`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PrStatus {
    pub url: String,
    /// `merged`, `closed`, `queued`, `conflicted`, `tests_failing`, `tests_running` or
    /// `ready_to_merge`.
    pub merge: String,
    /// The latest `[ci]` push's build: `building`, `build_available`, `build_failed` or
    /// `no_ci_push`.
    pub ci: String,
}

/// The PR state a Ready card shows for what it waits on: the merge state while it waits
/// on Merge, the `[ci]` build while it waits on CI Playtest, else nothing. The flag is
/// set when the state needs a human (conflicted, failing, closed).
pub fn pr_status_line(pending: Option<Pending>, status: &PrStatus) -> Option<(String, bool)> {
    match pending? {
        Pending::Merge => {
            let m = status.merge.as_str();
            let text = match m {
                "merged" => "Merged",
                "closed" => "Closed",
                "queued" => "Queued",
                "conflicted" => "Conflicted",
                "tests_failing" => "Tests Failing",
                "tests_running" => "Tests Running",
                "ready_to_merge" => "Ready to Merge",
                other => other,
            };
            let bad = matches!(m, "conflicted" | "tests_failing" | "closed");
            Some((text.to_string(), bad))
        }
        Pending::CiPlaytest => {
            let c = status.ci.as_str();
            let text = match c {
                "building" => "Building",
                "build_available" => "Build Available",
                "build_failed" => "Build Failed",
                "no_ci_push" => "No [ci] push",
                other => other,
            };
            Some((text.to_string(), c == "build_failed"))
        }
        _ => None,
    }
}

/// The PR URLs whose state the board follows: Ready tasks waiting on Merge or CI Playtest
/// that have a PR, sorted and without repeats.
pub fn watched_pr_urls<'a>(tasks: impl IntoIterator<Item = &'a Task>) -> Vec<String> {
    let mut urls: Vec<String> = tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::Ready)
        .filter(|t| {
            matches!(
                t.pending.as_deref().and_then(Pending::parse),
                Some(Pending::Merge | Pending::CiPlaytest)
            )
        })
        .filter_map(|t| t.pr_url.clone())
        .collect();
    urls.sort();
    urls.dedup();
    urls
}

/// The `pending` a Ready task should move on to given its PR's state, or `None` to leave
/// it: once the PR is queued or merged, a CI Playtest has given way to the Merge.
pub fn follow_pending(pending: Option<Pending>, status: &PrStatus) -> Option<Pending> {
    (pending == Some(Pending::CiPlaytest) && matches!(status.merge.as_str(), "queued" | "merged"))
        .then_some(Pending::Merge)
}

/// A task row.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub status: TaskStatus,
    #[serde(default)]
    pub priority: Priority,
    /// The worktree the task is reserved to or claimed by.
    #[serde(default)]
    pub assigned_to: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
    /// What the task waits on (a [`Pending`] spelling), if anything.
    #[serde(default)]
    pub pending: Option<String>,
    /// The worktree the task last left for Ready; dispatching it again prefers it.
    #[serde(default)]
    pub last_worktree: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl Task {
    /// A bare task: no description, assignee, tags or timestamps.
    pub fn new(id: i64, title: &str, status: TaskStatus) -> Self {
        Task {
            id,
            title: title.to_string(),
            description: String::new(),
            status,
            priority: Priority::Normal,
            assigned_to: None,
            created_by: None,
            tags: Vec::new(),
            branch: None,
            pr_url: None,
            pending: None,
            last_worktree: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

/// A task plus its dependency edges. Serialised flat, as the Rust model's
/// `#[serde(flatten)]` does: every task field at the top level, then the edges.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TaskWithDeps {
    #[serde(flatten)]
    pub task: Task,
    /// Ids of unfinished tasks blocking this one.
    #[serde(default)]
    pub blocked_by: Vec<i64>,
    /// Ids of tasks that depend on this one.
    #[serde(default)]
    pub blocks: Vec<i64>,
}

impl TaskWithDeps {
    /// A task with no dependency edges.
    pub fn new(task: Task) -> Self {
        TaskWithDeps {
            task,
            blocked_by: Vec::new(),
            blocks: Vec::new(),
        }
    }

    pub fn is_blocked(&self) -> bool {
        !self.blocked_by.is_empty()
    }
}

impl Deref for TaskWithDeps {
    type Target = Task;

    fn deref(&self) -> &Task {
        &self.task
    }
}

/// One node of a task's transitive dependency tree (`DepNode`): depth 1 is a direct
/// dependency.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DepNode {
    pub id: i64,
    pub depth: u32,
    pub title: String,
    pub status: TaskStatus,
}

/// One entry of a task's activity log (`LogEntry`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// SQLite UTC, `YYYY-MM-DD HH:MM:SS`.
    pub created_at: String,
    /// Who did it.
    pub worktree: String,
    /// `created`, `claimed`, `unclaimed`, `status_changed`, `updated`, `assigned`, …
    pub action: String,
    #[serde(default)]
    pub detail: String,
}

/// What the inspector shows for one task (`TaskDetail`): the task, its dependency tree
/// (depth then id, without the task itself) and its activity, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TaskDetail {
    pub task: TaskWithDeps,
    pub deps: Vec<DepNode>,
    pub logs: Vec<LogEntry>,
}

/// A finished task and the tasks it unblocked (`DoneResult`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DoneResult {
    pub task: Task,
    pub unblocked: Vec<i64>,
}

/// The fields a task update sets (`TaskUpdatePatch`); `None` leaves one alone.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskUpdatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<Priority>,
    pub status: Option<TaskStatus>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    /// A [`Pending`] spelling; `Some("")` clears it.
    #[serde(default)]
    pub pending: Option<String>,
    /// Replaces the task's whole tag set (`Some(vec![])` clears it).
    pub tags: Option<Vec<String>>,
}

impl TaskUpdatePatch {
    /// The names of the fields it sets, in the store's order (the `updated` log's detail).
    pub fn fields(&self) -> Vec<&'static str> {
        let set = [
            ("title", self.title.is_some()),
            ("description", self.description.is_some()),
            ("priority", self.priority.is_some()),
            ("status", self.status.is_some()),
            ("branch", self.branch.is_some()),
            ("pr_url", self.pr_url.is_some()),
            ("pending", self.pending.is_some()),
            ("tags", self.tags.is_some()),
        ];
        set.into_iter()
            .filter(|(_, on)| *on)
            .map(|(n, _)| n)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.fields().is_empty()
    }
}

/// A task dispatched to a worktree and still reserved there (the board's `sent ✓`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reservation {
    pub task_id: i64,
    pub worktree: String,
}

/// The whole board in one read (`board_snapshot`), stamped with the project (resolved
/// name) it was read from.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardSnapshot {
    pub project: String,
    pub tasks: Vec<TaskWithDeps>,
    #[serde(default)]
    pub reservations: Vec<Reservation>,
    /// Backlog tasks, kept apart from `tasks` so nothing that reads the board model sees
    /// them by accident; the board shows them in the Open lane when its backlog toggle is
    /// on.
    #[serde(default)]
    pub backlog: Vec<TaskWithDeps>,
    /// Pending cards whose latest send to their lane failed, with the reason.
    #[serde(default)]
    pub failures: Vec<DispatchFailure>,
    /// The project's dispatch pool (the worktrees that may receive dispatches and be
    /// auto-picked), in config order; `None` when the backend doesn't say (no limit).
    #[serde(default)]
    pub pool: Option<Vec<String>>,
    /// The fork's dispatch workflow is off (`[fork] dispatch_workflow = false`): the board
    /// offers only what upstream's does (no one-click Dispatch, Move to Ready or backlog
    /// toggle, and no Ready column while it is empty), and `pool` is `None`.
    #[serde(default)]
    pub dispatch_workflow_off: bool,
}

/// A pending card whose latest send to its lane failed: nothing reached the session, so
/// it stays pending there.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DispatchFailure {
    pub task_id: i64,
    pub worktree: String,
    pub reason: String,
    /// When the send failed (SQLite's UTC `YYYY-MM-DD HH:MM:SS`).
    #[serde(default)]
    pub at: String,
}

/// How a claim landed (`task_claim`'s `outcome`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClaimOutcome {
    /// A fresh claim.
    Claimed,
    /// An idempotent re-claim by the task's own assignee.
    AlreadyYours,
    /// Submitted, but exclusivity isn't guaranteed (eventually consistent backends).
    Unverified,
}

/// The result of `task_claim`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ClaimResult {
    pub outcome: ClaimOutcome,
    pub task: Task,
}

/// The result of `dispatch_apply`: injected (`dispatched`) or only assigned (pending on
/// the lane), with a reason when it was deferred or its send failed (or `"already
/// dispatched"` on an idempotent re-apply).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub dispatched: bool,
    #[serde(default)]
    pub reason: Option<String>,
    /// The lane the task is on: the one picked for a one-click (auto-pick) dispatch.
    /// `None` when the backend doesn't say.
    #[serde(default)]
    pub worktree: Option<String>,
}

/// The reason an idempotent re-dispatch reports.
pub const ALREADY_DISPATCHED: &str = "already dispatched";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn task_with_deps_reads_and_writes_the_flat_ts_shape() {
        let wire = json!({
            "id": 7, "title": "Fix it", "description": "", "status": "active",
            "priority": "urgent", "assigned_to": "alpha", "created_by": null,
            "tags": ["bug"], "branch": null, "pr_url": null, "pending": null,
            "last_worktree": null,
            "created_at": "2026-01-01 00:00:00", "updated_at": "2026-01-01 00:00:00",
            "blocked_by": [3], "blocks": []
        });
        let t: TaskWithDeps = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(t.status, TaskStatus::Active);
        assert_eq!(t.priority, Priority::Urgent);
        assert_eq!(t.assigned_to.as_deref(), Some("alpha"));
        assert!(t.is_blocked());
        assert_eq!(serde_json::to_value(&t).unwrap(), wire);
    }

    #[test]
    fn absent_optionals_default() {
        let t: TaskWithDeps =
            serde_json::from_value(json!({ "id": 1, "title": "t", "status": "backlog" })).unwrap();
        assert_eq!(t.priority, Priority::Normal);
        assert!(t.tags.is_empty() && t.blocked_by.is_empty() && t.blocks.is_empty());
        assert_eq!(t.assigned_to, None);
    }

    #[test]
    fn enums_use_the_ts_spellings() {
        for s in [
            TaskStatus::Open,
            TaskStatus::Active,
            TaskStatus::Review,
            TaskStatus::Ready,
            TaskStatus::Backlog,
            TaskStatus::Done,
            TaskStatus::Cancelled,
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
        for p in [
            Priority::Low,
            Priority::Normal,
            Priority::High,
            Priority::Urgent,
        ] {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert!(TaskStatus::Done.is_terminal() && TaskStatus::Cancelled.is_terminal());
        assert!(!TaskStatus::Active.is_terminal() && !TaskStatus::Backlog.is_terminal());
        let ranks: Vec<u8> = [
            Priority::Urgent,
            Priority::High,
            Priority::Normal,
            Priority::Low,
        ]
        .map(Priority::rank)
        .to_vec();
        assert_eq!(ranks, [0, 1, 2, 3]);
    }

    #[test]
    fn claim_dispatch_and_snapshot_read_the_wire() {
        let c: ClaimResult = serde_json::from_value(json!({
            "outcome": "already_yours",
            "task": { "id": 2, "title": "t", "status": "active" }
        }))
        .unwrap();
        assert_eq!(c.outcome, ClaimOutcome::AlreadyYours);
        let d: DispatchOutcome =
            serde_json::from_value(json!({ "dispatched": false, "reason": null })).unwrap();
        assert!(!d.dispatched && d.reason.is_none());
        let s: BoardSnapshot = serde_json::from_value(json!({
            "project": "proj", "tasks": [],
            "reservations": [{ "task_id": 4, "worktree": "alpha" }]
        }))
        .unwrap();
        assert_eq!(
            s.reservations,
            [Reservation {
                task_id: 4,
                worktree: "alpha".into()
            }]
        );
    }

    #[test]
    fn a_patch_names_the_fields_it_sets() {
        assert!(TaskUpdatePatch::default().is_empty());
        let p = TaskUpdatePatch {
            title: Some("t".into()),
            description: Some(String::new()),
            priority: Some(Priority::High),
            ..Default::default()
        };
        assert_eq!(p.fields(), ["title", "description", "priority"]);
        assert!(!p.is_empty());
        // Clearing the tags is a change too.
        let clear = TaskUpdatePatch {
            tags: Some(Vec::new()),
            ..Default::default()
        };
        assert_eq!(clear.fields(), ["tags"]);
    }

    #[test]
    fn pending_spellings_round_trip() {
        for p in Pending::ALL {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
            assert_eq!(Pending::parse(p.as_str()), Some(p));
        }
        assert_eq!(Pending::parse("lunch"), None);
        assert_eq!(Pending::CiPlaytest.label(), "CI Playtest");
    }

    fn pr(merge: &str, ci: &str) -> PrStatus {
        PrStatus {
            url: "https://github.com/me/proj/pull/7".into(),
            merge: merge.into(),
            ci: ci.into(),
        }
    }

    #[test]
    fn a_ready_card_shows_the_pr_state_for_what_it_waits_on() {
        let s = pr("conflicted", "build_available");
        assert_eq!(
            pr_status_line(Some(Pending::Merge), &s),
            Some(("Conflicted".to_string(), true))
        );
        assert_eq!(
            pr_status_line(Some(Pending::CiPlaytest), &s),
            Some(("Build Available".to_string(), false))
        );
        assert_eq!(pr_status_line(Some(Pending::Planning), &s), None);
        assert_eq!(pr_status_line(None, &s), None);
        assert_eq!(
            pr_status_line(Some(Pending::Merge), &pr("ready_to_merge", "x")),
            Some(("Ready to Merge".to_string(), false))
        );
    }

    #[test]
    fn the_board_watches_ready_prs_waiting_on_merge_or_ci() {
        let mut a = Task::new(1, "a", TaskStatus::Ready);
        a.pending = Some("merge".into());
        a.pr_url = Some("https://github.com/me/proj/pull/2".into());
        let mut b = a.clone();
        b.id = 2;
        b.pending = Some("ci_playtest".into());
        b.pr_url = Some("https://github.com/me/proj/pull/1".into());
        let mut dup = a.clone();
        dup.id = 3;
        let mut planning = a.clone();
        planning.pending = Some("planning".into());
        planning.pr_url = Some("https://github.com/me/proj/pull/9".into());
        let mut active = a.clone();
        active.status = TaskStatus::Active;
        active.pr_url = Some("https://github.com/me/proj/pull/8".into());
        let mut no_pr = a.clone();
        no_pr.pr_url = None;
        let tasks = [a, b, dup, planning, active, no_pr];
        assert_eq!(
            watched_pr_urls(&tasks),
            [
                "https://github.com/me/proj/pull/1",
                "https://github.com/me/proj/pull/2"
            ]
        );
    }

    #[test]
    fn a_ci_playtest_moves_on_to_merge_once_its_pr_is_queued() {
        for merge in ["queued", "merged"] {
            assert_eq!(
                follow_pending(Some(Pending::CiPlaytest), &pr(merge, "building")),
                Some(Pending::Merge)
            );
        }
        assert_eq!(
            follow_pending(Some(Pending::CiPlaytest), &pr("tests_running", "x")),
            None
        );
        assert_eq!(
            follow_pending(Some(Pending::Merge), &pr("queued", "x")),
            None
        );
    }

    #[test]
    fn a_detail_reads_the_wire_shape() {
        let json = r#"{"task":{"id":3,"title":"t","status":"open","blocked_by":[2],"blocks":[]},
            "deps":[{"id":2,"depth":1,"title":"d","status":"done"}],
            "logs":[{"created_at":"2026-01-02 03:04:05","worktree":"alpha","action":"claimed","detail":""}]}"#;
        let d: TaskDetail = serde_json::from_str(json).unwrap();
        assert_eq!(d.task.id, 3);
        assert_eq!(d.deps[0].status, TaskStatus::Done);
        assert_eq!(d.logs[0].action, "claimed");
    }
}
