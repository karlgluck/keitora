//! The Demo's Tasks Surface.

use futures::future::{self, FutureExt};
use keitora_surfaces::tasks::{
    BoardSnapshot, ClaimResult, DispatchOutcome, DoneResult, MergedDoneResult, Pending, PrStatus,
    Priority, Task, TaskDetail, TaskUpdatePatch,
};
use keitora_surfaces::{ActiveTask, BackendError, BackendFuture, Tasks};

use crate::mock::{Action, Demo};

impl Tasks for Demo {
    fn board_snapshot(&self) -> BackendFuture<BoardSnapshot> {
        let v = self.inner.lock().snapshot();
        future::ready(v).boxed()
    }

    fn active_tasks(&self) -> BackendFuture<Vec<ActiveTask>> {
        self.read(|st| {
            st.ready_project()
                .map(|p| p.active_tasks.clone())
                .unwrap_or_default()
        })
    }

    fn task_get(&self, id: i64) -> BackendFuture<Option<TaskDetail>> {
        let (hold, v) = {
            let mut st = self.inner.lock();
            let (fail, hold) = st.task_gets.begin();
            let v = if fail {
                Err(BackendError::Failed("injected failure: TaskGet".into()))
            } else {
                st.detail(id)
            };
            (hold, v)
        };
        match hold {
            None => future::ready(v).boxed(),
            Some(rx) => async move {
                let _ = rx.await;
                v
            }
            .boxed(),
        }
    }

    fn board_snapshot_in(&self, project: &str) -> BackendFuture<BoardSnapshot> {
        let v = self.inner.lock().snapshot_in(project);
        future::ready(v).boxed()
    }

    fn task_new(
        &self,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        self.new_task_on(None, title, description, priority, tags)
    }

    fn task_new_in(
        &self,
        project: &str,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        self.new_task_on(Some(project), title, description, priority, tags)
    }

    fn task_update(&self, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        self.update_on(None, id, patch)
    }

    fn task_update_in(&self, project: &str, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        self.update_on(Some(project), id, patch)
    }

    fn task_add_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        self.act(Action::TaskAddDep { id, depends_on }, move |st| {
            st.add_dep(id, depends_on)
        })
    }

    fn task_remove_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        self.act(Action::TaskRemoveDep { id, depends_on }, move |st| {
            st.remove_dep(id, depends_on)
        })
    }

    fn task_done(&self, id: i64, actor: &str) -> BackendFuture<DoneResult> {
        let actor = actor.to_string();
        self.act(
            Action::TaskDone {
                id,
                actor: actor.clone(),
            },
            move |st| st.done(id, &actor),
        )
    }

    fn task_unclaim(&self, id: i64, actor: &str) -> BackendFuture<()> {
        let actor = actor.to_string();
        self.act(
            Action::TaskUnclaim {
                id,
                actor: actor.clone(),
            },
            move |st| st.unclaim(id, &actor),
        )
    }

    fn task_delete(&self, id: i64) -> BackendFuture<()> {
        self.act(Action::TaskDelete { id }, move |st| st.delete(id))
    }

    fn task_claim(&self, id: i64, actor: &str) -> BackendFuture<ClaimResult> {
        let actor = actor.to_string();
        self.act(
            Action::TaskClaim {
                id,
                actor: actor.clone(),
            },
            move |st| st.claim(id, &actor),
        )
    }

    fn task_release(&self, id: i64) -> BackendFuture<()> {
        self.act(Action::TaskRelease { id }, move |st| st.release(id))
    }

    fn dispatch_apply(&self, worktree: &str, task_id: i64) -> BackendFuture<DispatchOutcome> {
        let worktree = worktree.to_string();
        self.act(
            Action::DispatchApply {
                worktree: worktree.clone(),
                task_id,
            },
            move |st| st.dispatch(&worktree, task_id),
        )
    }

    fn task_backlog(&self, id: i64) -> BackendFuture<()> {
        self.act(Action::TaskBacklog { id }, move |st| st.backlog(id))
    }

    fn task_reopen(&self, id: i64) -> BackendFuture<()> {
        self.act(Action::TaskReopen { id }, move |st| st.reopen(id))
    }

    fn task_ready(&self, id: i64, pending: Option<Pending>) -> BackendFuture<()> {
        self.act(Action::TaskReady { id, pending }, move |st| {
            st.ready(id, pending)
        })
    }

    fn pr_statuses(&self, urls: Vec<String>) -> BackendFuture<Vec<PrStatus>> {
        self.read(move |st| {
            urls.iter()
                .filter_map(|u| st.pr_statuses.get(u).cloned())
                .collect()
        })
    }

    fn task_mark_done(&self, id: i64) -> BackendFuture<DoneResult> {
        self.act(Action::TaskMarkDone { id }, move |st| st.mark_done(id))
    }

    /// The mock's agent titles a task with its description's first line, cleaned as a
    /// real reply is.
    fn task_suggest_title(&self, description: &str) -> BackendFuture<String> {
        let description = description.to_string();
        self.act(
            Action::TaskSuggestTitle {
                description: description.clone(),
            },
            move |_| {
                if description.trim().is_empty() {
                    return Err(BackendError::Invalid(
                        keitora_core::auto_title::NO_DESCRIPTION.into(),
                    ));
                }
                keitora_core::auto_title::clean_title(&description)
                    .ok_or_else(|| BackendError::Failed("the agent gave no title".into()))
            },
        )
    }

    fn task_mark_merged_done(&self, id: i64) -> BackendFuture<MergedDoneResult> {
        self.act(Action::TaskMarkMergedDone { id }, move |st| {
            st.mark_merged_done(id)
        })
    }
}

impl Demo {
    /// A new task in the project registered as `project` (`None`: the active one).
    fn new_task_on(
        &self,
        project: Option<&str>,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        let project = project.map(str::to_string);
        let (title, description) = (title.to_string(), description.to_string());
        self.act(
            Action::TaskNew {
                project: project.clone(),
                title: title.clone(),
                description: description.clone(),
                priority,
                tags: tags.clone(),
            },
            move |st| st.new_task(project.as_deref(), title, description, priority, tags),
        )
    }

    /// Update task `id` of the project registered as `project` (`None`: the active one).
    fn update_on(
        &self,
        project: Option<&str>,
        id: i64,
        patch: TaskUpdatePatch,
    ) -> BackendFuture<()> {
        let project = project.map(str::to_string);
        self.act(
            Action::TaskUpdate {
                project: project.clone(),
                id,
                patch: patch.clone(),
            },
            move |st| st.update(project.as_deref(), id, patch),
        )
    }
}
