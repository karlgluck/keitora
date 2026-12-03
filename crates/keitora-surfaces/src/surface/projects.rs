//! The Projects Surface: the registry, its worktrees and the OS hand-offs on them.

use crate::{BackendFuture, ProjectWorktrees};
use crate::{ProjectOverview, ProjectSummary, StickyNote, WorktreeCandidate, WorktreeEntry};

/// Registry calls (`set_active_project`, `remove_project`, `reveal_project_root`,
/// `set_worktrees`, `create_worktree`) take the registry key; the worktree hand-offs take
/// the project's resolved name.
pub trait Projects: Send + Sync {
    /// Every registered project, in display order.
    fn list_projects(&self) -> BackendFuture<Vec<ProjectSummary>>;
    /// The active project, if any.
    fn current_project(&self) -> BackendFuture<Option<ProjectSummary>>;
    /// Every project's worktrees, sessions and active tasks.
    fn projects_overview(&self) -> BackendFuture<Vec<ProjectOverview>>;
    /// The active project's worktrees, tagged with the project they belong to.
    fn worktrees(&self) -> BackendFuture<ProjectWorktrees>;
    /// Save a new display order (registry keys; must be a permutation of the current).
    fn reorder_projects(&self, order: &[String]) -> BackendFuture<()>;
    fn set_active_project(&self, key: &str) -> BackendFuture<()>;
    fn remove_project(&self, key: &str) -> BackendFuture<()>;
    fn reveal_project_root(&self, key: &str) -> BackendFuture<()>;
    fn open_worktree_folder(&self, project: &str, worktree: &str) -> BackendFuture<()>;
    fn open_worktree_shell(&self, project: &str, worktree: &str) -> BackendFuture<()>;
    /// Register the git repository at `path` and make it the active project; a registered
    /// root is just made active again. Refused when `path` is not a directory or not a git
    /// repository.
    fn onboard_project(&self, path: &str) -> BackendFuture<ProjectSummary>;
    /// Run `git init` in the folder at `path`, which onboarding refused for having no
    /// `.git`, so it can be onboarded. Refused for a path that isn't a directory or is
    /// already a git repository.
    fn git_init_folder(&self, path: &str) -> BackendFuture<()>;
    /// A legacy `task-config.json` the user can import, if there is one.
    fn detect_legacy(&self) -> BackendFuture<Option<String>>;
    /// Import the legacy config: the project it describes, registered and active, or `None`
    /// when there was none.
    fn migrate_legacy(&self) -> BackendFuture<Option<ProjectSummary>>;
    /// The git worktrees under a project root, flagged when already tracked.
    fn discover_worktrees(&self, root: &str) -> BackendFuture<Vec<WorktreeCandidate>>;
    /// Replace project `key`'s tracked worktrees with `entries`; the sessions of worktrees
    /// that left are dropped.
    fn set_worktrees(&self, key: &str, entries: Vec<WorktreeEntry>) -> BackendFuture<()>;
    /// Create a git worktree named `name` in project `key` and track it. Returns its name.
    /// Refused for an empty or invalid name or one already configured.
    fn create_worktree(&self, key: &str, name: &str) -> BackendFuture<String>;
    /// Put `worktree` of project `key` in or out of the dispatch pool (`dispatch = true |
    /// false` on its registry entry). Outside it, a lane takes no dispatches and is never
    /// auto-picked.
    fn set_worktree_dispatch(&self, key: &str, worktree: &str, dispatch: bool)
        -> BackendFuture<()>;
    /// Save project `key`'s custom worktree order (worktree names; blanks and repeats
    /// are dropped). The project list carries it from then on.
    fn set_worktree_order(&self, key: &str, order: &[String]) -> BackendFuture<()>;
    /// Set (`Some`) or clear (`None`) the emoji of `worktree` in project `key`. Refused
    /// when the emoji is not one short token (see `keitora_tasks::is_valid_worktree_emoji`).
    fn set_worktree_emoji(
        &self,
        key: &str,
        worktree: &str,
        emoji: Option<String>,
    ) -> BackendFuture<()>;
    /// The sticky note of `worktree` in project `key`, or `None` when it has none. Notes
    /// live beside the project's task DB, apart from the tasks and the committed config.
    fn sticky_note(&self, key: &str, worktree: &str) -> BackendFuture<Option<StickyNote>>;
    /// Store the sticky note of `worktree` in project `key`; a hidden note with no text is
    /// removed rather than kept.
    fn save_sticky_note(&self, key: &str, worktree: &str, note: StickyNote) -> BackendFuture<()>;
}
