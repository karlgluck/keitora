//! The Tasks Surface: the active project's task board.

use crate::tasks::{
    BoardSnapshot, ClaimResult, DispatchOutcome, DoneResult, MergedDoneResult, Pending, PrStatus,
    Priority, Task, TaskDetail, TaskUpdatePatch,
};
use crate::ActiveTask;
use crate::BackendFuture;

/// The active project's task store. Refusals are `Invalid`, in the store's own words.
pub trait Tasks: Send + Sync {
    /// The whole board (tasks with their dependency edges, and the dispatched
    /// reservations) in one read, stamped with the project's resolved name.
    fn board_snapshot(&self) -> BackendFuture<BoardSnapshot>;
    /// [`Tasks::board_snapshot`] of the project registered as `project` (its registry key),
    /// active or not: the New task form offers its tags. `NotFound` for an unknown key.
    fn board_snapshot_in(&self, project: &str) -> BackendFuture<BoardSnapshot>;
    /// The claimed task per worktree.
    fn active_tasks(&self) -> BackendFuture<Vec<ActiveTask>>;
    /// A task with its dependency tree and recent activity; `None` when there is no such
    /// task.
    fn task_get(&self, id: i64) -> BackendFuture<Option<TaskDetail>>;
    /// Create an open task; the store records who wrote it.
    fn task_new(
        &self,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task>;
    /// [`Tasks::task_new`] in the project registered as `project`, active or not, so a task
    /// can go to another project without switching to it. `NotFound` for an unknown key.
    fn task_new_in(
        &self,
        project: &str,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task>;
    /// Set the patch's fields; an empty patch is refused.
    fn task_update(&self, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()>;
    /// [`Tasks::task_update`] on task `id` of the project registered as `project`.
    fn task_update_in(&self, project: &str, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()>;
    /// Make `id` blocked by `depends_on`. Refused for a self-dependency, a cycle or an
    /// edge that already exists.
    fn task_add_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()>;
    /// Drop the edge that makes `id` blocked by `depends_on`.
    fn task_remove_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()>;
    /// Finish `actor`'s task, with the open tasks that no longer wait on anything. Already
    /// done is fine, whoever asks.
    fn task_done(&self, id: i64, actor: &str) -> BackendFuture<DoneResult>;
    /// Give `actor`'s task back: open and unassigned.
    fn task_unclaim(&self, id: i64, actor: &str) -> BackendFuture<()>;
    /// Delete a task no other task depends on.
    fn task_delete(&self, id: i64) -> BackendFuture<()>;
    /// Claim a task as `actor` (the selected worktree): it becomes `active` and assigned to
    /// `actor`. Refused when it is assigned to someone else or blocked.
    fn task_claim(&self, id: i64, actor: &str) -> BackendFuture<ClaimResult>;
    /// Force-release a task, whoever holds it: unassigned and `open` again. Refused for
    /// done, cancelled and backlog tasks.
    fn task_release(&self, id: i64) -> BackendFuture<()>;
    /// Assign a task to `worktree`'s lane at once, then send the lane's front pending card
    /// when the lane is free (otherwise the task waits there, pending; the backend sends it
    /// once the lane frees up). An empty `worktree` is a one-click Dispatch: the backend
    /// picks a lane from the dispatch pool (an idle one first, least recently dispatched;
    /// else the shortest queue) and says which in the outcome's `worktree`. Refused when
    /// the lane is outside the dispatch pool, or the task is blocked, not open, or already
    /// sent elsewhere; a card pending on another lane moves.
    fn dispatch_apply(&self, worktree: &str, task_id: i64) -> BackendFuture<DispatchOutcome>;
    /// Move a task to the backlog: off its lane, hidden from the board unless the backlog
    /// is shown, never dispatched or auto-picked.
    fn task_backlog(&self, id: i64) -> BackendFuture<()>;
    /// Bring a backlog, done or cancelled task back to `open`, unassigned. Refused for any
    /// other task (release it instead).
    fn task_reopen(&self, id: i64) -> BackendFuture<()>;
    /// Move a task to Ready: off its lane (the worktree it held is kept as its
    /// `last_worktree`, where dispatching it again resumes), waiting on `pending` (`None`
    /// keeps what it waited on). Refused for a backlog, done or cancelled task.
    fn task_ready(&self, id: i64, pending: Option<Pending>) -> BackendFuture<()>;
    /// The live state of each pull request in `urls` (its merge state and the build of its
    /// latest `[ci]` push), read with `gh` off the backend's worker. A PR that can't be read
    /// is left out, so one bad link doesn't hide the rest.
    fn pr_statuses(&self, urls: Vec<String>) -> BackendFuture<Vec<PrStatus>>;
    /// A human's Mark done from the board or the Inspector: finish the task whoever holds
    /// it, keeping its assignee as the record of who did the work, with the open tasks that
    /// no longer wait on anything. The app acts, never the CLI, so the agent-session
    /// refusal doesn't apply. Already done is fine; a cancelled task is refused.
    fn task_mark_done(&self, id: i64) -> BackendFuture<DoneResult>;
    /// Mark Done on a Ready card whose PR is merged: the merge is confirmed with `gh`
    /// first (a PR that isn't merged, or a task without one, is refused and the task left
    /// as it was), then the task is marked done as [`Tasks::task_mark_done`] does, then the
    /// worktree it came from is parked on its parking branch at the latest base branch,
    /// but only when that worktree is still on the PR's branch, clean, and holds nothing
    /// past the PR's head; otherwise it is left alone and the outcome says why.
    fn task_mark_merged_done(&self, id: i64) -> BackendFuture<MergedDoneResult>;
    /// A title for a task with `description`, written by the user's agent run headlessly
    /// (`claude -p`, or `codex exec` when Codex is the default CLI). Refused for a blank
    /// description or when the agent isn't found; it can take a while.
    fn task_suggest_title(&self, description: &str) -> BackendFuture<String>;
}
