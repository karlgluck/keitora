//! The Demo's Projects Surface.

use keitora_surfaces::{
    BackendFuture, ProjectOverview, ProjectSummary, ProjectWorktrees, Projects, StickyNote,
    WorktreeCandidate, WorktreeEntry,
};

use crate::mock::{Action, Demo, State};

impl Projects for Demo {
    fn list_projects(&self) -> BackendFuture<Vec<ProjectSummary>> {
        self.read(|st| st.projects.iter().map(|p| st.summary(p)).collect())
    }

    fn current_project(&self) -> BackendFuture<Option<ProjectSummary>> {
        self.read(State::current)
    }

    fn projects_overview(&self) -> BackendFuture<Vec<ProjectOverview>> {
        self.read(|st| {
            st.projects
                .iter()
                .map(|p| ProjectOverview {
                    key: p.key.clone(),
                    resolved_name: p.resolved().to_string(),
                    worktrees: p.worktrees.clone(),
                    sessions: p.sessions.clone(),
                    active_tasks: p.active_tasks.clone(),
                })
                .collect()
        })
    }

    fn worktrees(&self) -> BackendFuture<ProjectWorktrees> {
        self.read(|st| match st.ready_project() {
            Some(p) => ProjectWorktrees {
                project: Some(p.resolved().to_string()),
                worktrees: p.worktrees.clone(),
                dispatch_workflow_off: !st.settings.dispatch_workflow,
            },
            None => ProjectWorktrees {
                project: None,
                worktrees: Vec::new(),
                dispatch_workflow_off: !st.settings.dispatch_workflow,
            },
        })
    }

    fn reorder_projects(&self, order: &[String]) -> BackendFuture<()> {
        let order = order.to_vec();
        self.act(
            Action::ReorderProjects {
                order: order.clone(),
            },
            move |st| st.reorder(order),
        )
    }

    fn set_active_project(&self, key: &str) -> BackendFuture<()> {
        let key = key.to_string();
        self.act(Action::SetActiveProject { key: key.clone() }, move |st| {
            st.set_active(key)
        })
    }

    fn remove_project(&self, key: &str) -> BackendFuture<()> {
        let key = key.to_string();
        self.act(Action::RemoveProject { key: key.clone() }, move |st| {
            st.remove(key)
        })
    }

    fn reveal_project_root(&self, key: &str) -> BackendFuture<()> {
        self.record(Action::RevealProjectRoot {
            key: key.to_string(),
        })
    }

    fn open_worktree_folder(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        self.record(Action::OpenWorktreeFolder {
            project: project.to_string(),
            worktree: worktree.to_string(),
        })
    }

    fn open_worktree_shell(&self, project: &str, worktree: &str) -> BackendFuture<()> {
        self.record(Action::OpenWorktreeShell {
            project: project.to_string(),
            worktree: worktree.to_string(),
        })
    }

    fn onboard_project(&self, path: &str) -> BackendFuture<ProjectSummary> {
        let path = path.to_string();
        self.act(Action::OnboardProject { path: path.clone() }, move |st| {
            st.onboard(path)
        })
    }

    fn git_init_folder(&self, path: &str) -> BackendFuture<()> {
        let path = path.to_string();
        self.act(Action::GitInitFolder { path: path.clone() }, move |st| {
            st.git_init(&path)
        })
    }

    fn detect_legacy(&self) -> BackendFuture<Option<String>> {
        self.read(|st| st.legacy.clone())
    }

    fn migrate_legacy(&self) -> BackendFuture<Option<ProjectSummary>> {
        self.act(Action::MigrateLegacy, State::migrate)
    }

    fn discover_worktrees(&self, root: &str) -> BackendFuture<Vec<WorktreeCandidate>> {
        let root = root.to_string();
        self.act(
            Action::DiscoverWorktrees { root: root.clone() },
            move |st| st.discover(&root),
        )
    }

    fn set_worktrees(&self, key: &str, entries: Vec<WorktreeEntry>) -> BackendFuture<()> {
        let key = key.to_string();
        self.act(
            Action::SetWorktrees {
                key: key.clone(),
                entries: entries.clone(),
            },
            move |st| st.set_tracked(&key, entries),
        )
    }

    fn create_worktree(&self, key: &str, name: &str) -> BackendFuture<String> {
        let (key, name) = (key.to_string(), name.to_string());
        self.act(
            Action::CreateWorktree {
                key: key.clone(),
                name: name.clone(),
            },
            move |st| st.create(&key, &name),
        )
    }

    fn set_worktree_dispatch(
        &self,
        key: &str,
        worktree: &str,
        dispatch: bool,
    ) -> BackendFuture<()> {
        let (key, worktree) = (key.to_string(), worktree.to_string());
        self.act(
            Action::SetWorktreeDispatch {
                key: key.clone(),
                worktree: worktree.clone(),
                dispatch,
            },
            move |st| st.set_worktree_dispatch(&key, &worktree, dispatch),
        )
    }

    fn set_worktree_order(&self, key: &str, order: &[String]) -> BackendFuture<()> {
        let (key, order) = (key.to_string(), order.to_vec());
        self.act(
            Action::SetWorktreeOrder {
                key: key.clone(),
                order: order.clone(),
            },
            move |st| st.set_worktree_order(&key, order),
        )
    }

    fn set_worktree_emoji(
        &self,
        key: &str,
        worktree: &str,
        emoji: Option<String>,
    ) -> BackendFuture<()> {
        let (key, worktree) = (key.to_string(), worktree.to_string());
        self.act(
            Action::SetWorktreeEmoji {
                key: key.clone(),
                worktree: worktree.clone(),
                emoji: emoji.clone(),
            },
            move |st| st.set_worktree_emoji(&key, &worktree, emoji),
        )
    }

    fn sticky_note(&self, key: &str, worktree: &str) -> BackendFuture<Option<StickyNote>> {
        let at = (key.to_string(), worktree.to_string());
        self.read(move |st| st.sticky_notes.get(&at).cloned())
    }

    /// As the real store: a hidden note with no text is removed rather than kept.
    fn save_sticky_note(&self, key: &str, worktree: &str, note: StickyNote) -> BackendFuture<()> {
        let (key, worktree) = (key.to_string(), worktree.to_string());
        self.act(
            Action::SaveStickyNote {
                key: key.clone(),
                worktree: worktree.clone(),
                note: note.clone(),
            },
            move |st| {
                let at = (key, worktree);
                if !note.visible && note.text.trim().is_empty() {
                    st.sticky_notes.remove(&at);
                } else {
                    st.sticky_notes.insert(at, note);
                }
                Ok(())
            },
        )
    }
}
