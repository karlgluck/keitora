//! The live Tasks Surface.

use futures::FutureExt;
use keitora_surfaces::tasks::{
    BoardSnapshot, ClaimResult, DispatchOutcome, DoneResult, MergedDoneResult, Pending, PrStatus,
    Priority, Task, TaskDetail, TaskUpdatePatch,
};
use keitora_surfaces::{ActiveTask, BackendFuture};

use crate::real::{off_worker, Exec};
use crate::tasks;

impl keitora_surfaces::Tasks for Exec {
    /// The active project's board, read-only.
    fn board_snapshot(&self) -> BackendFuture<BoardSnapshot> {
        self.job(|s| s.board())
    }

    fn board_snapshot_in(&self, project: &str) -> BackendFuture<BoardSnapshot> {
        let project = project.to_string();
        self.job(move |s| s.board_in(Some(&project)))
    }

    fn active_tasks(&self) -> BackendFuture<Vec<ActiveTask>> {
        self.job(|s| s.active_tasks_now())
    }

    fn task_get(&self, id: i64) -> BackendFuture<Option<TaskDetail>> {
        self.job(move |s| s.task_detail(id))
    }

    fn task_new(
        &self,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        let (title, description) = (title.to_string(), description.to_string());
        self.write(move |s| tasks::task_new(s, None, &title, &description, priority, &tags))
    }

    fn task_new_in(
        &self,
        project: &str,
        title: &str,
        description: &str,
        priority: Priority,
        tags: Vec<String>,
    ) -> BackendFuture<Task> {
        let (project, title, description) = (
            project.to_string(),
            title.to_string(),
            description.to_string(),
        );
        self.write(move |s| {
            tasks::task_new(s, Some(&project), &title, &description, priority, &tags)
        })
    }

    fn task_update(&self, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        self.write(move |s| tasks::task_update(s, None, id, patch))
    }

    fn task_update_in(&self, project: &str, id: i64, patch: TaskUpdatePatch) -> BackendFuture<()> {
        let project = project.to_string();
        self.write(move |s| tasks::task_update(s, Some(&project), id, patch))
    }

    fn task_add_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_add_dep(s, id, depends_on))
    }

    fn task_remove_dep(&self, id: i64, depends_on: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_remove_dep(s, id, depends_on))
    }

    fn task_done(&self, id: i64, actor: &str) -> BackendFuture<DoneResult> {
        let actor = actor.to_string();
        self.write(move |s| tasks::task_done(s, id, &actor))
    }

    fn task_unclaim(&self, id: i64, actor: &str) -> BackendFuture<()> {
        let actor = actor.to_string();
        self.write(move |s| tasks::task_unclaim(s, id, &actor))
    }

    fn task_delete(&self, id: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_delete(s, id))
    }

    fn task_claim(&self, id: i64, actor: &str) -> BackendFuture<ClaimResult> {
        let actor = actor.to_string();
        self.write(move |s| tasks::task_claim(s, id, &actor))
    }

    fn task_release(&self, id: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_release(s, id))
    }

    /// Assign the task to its lane (an empty name auto-picks one from the dispatch pool),
    /// and type the lane's front pending card into its running session on a home's server
    /// when the lane is free; otherwise the task waits there, pending.
    fn dispatch_apply(&self, worktree: &str, task_id: i64) -> BackendFuture<DispatchOutcome> {
        let worktree = worktree.to_string();
        self.write(move |s| tasks::dispatch(s, &worktree, task_id))
    }

    fn task_backlog(&self, id: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_backlog(s, id))
    }

    fn task_reopen(&self, id: i64) -> BackendFuture<()> {
        self.write(move |s| tasks::task_reopen(s, id))
    }

    fn task_ready(&self, id: i64, pending: Option<Pending>) -> BackendFuture<()> {
        self.write(move |s| tasks::task_ready(s, id, pending))
    }

    /// Each lookup runs `gh` over the network, so the batch runs on a thread of its own,
    /// never the worker every board read and write waits on.
    fn pr_statuses(&self, urls: Vec<String>) -> BackendFuture<Vec<PrStatus>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("keitora-pr-status".into())
            .spawn(move || {
                let _ = tx.send(tasks::pr_statuses(&urls));
            });
        async move {
            if spawned.is_err() {
                return Ok(Vec::new());
            }
            Ok(rx.await.unwrap_or_default())
        }
        .boxed()
    }

    fn task_mark_done(&self, id: i64) -> BackendFuture<DoneResult> {
        self.write(move |s| tasks::task_mark_done(s, id))
    }

    /// The agent is found on the worker and run on a thread of its own: it can take a
    /// minute.
    fn task_suggest_title(&self, description: &str) -> BackendFuture<String> {
        let description = description.to_string();
        if description.trim().is_empty() {
            return futures::future::ready(Err(keitora_surfaces::BackendError::Invalid(
                keitora_core::auto_title::NO_DESCRIPTION.into(),
            )))
            .boxed();
        }
        let agent = self.job(tasks::title_agent);
        async move {
            let (cli, exe, tools) = agent.await?;
            off_worker("keitora-auto-title", move || {
                keitora_core::auto_title::suggest_title(cli, &exe, &description, tools.as_ref())
                    .map_err(keitora_surfaces::BackendError::Failed)
            })
            .await
        }
        .boxed()
    }

    /// The task is read and marked done on the worker; `gh` and parking (which fetches
    /// origin) each run on a thread of their own, so neither holds up a board read.
    fn task_mark_merged_done(&self, id: i64) -> BackendFuture<MergedDoneResult> {
        let target = self.job(move |s| tasks::merged_done_target(s, id));
        let (state, worker, poller) = (
            std::sync::Arc::clone(&self.state),
            self.worker.clone(),
            std::sync::Arc::clone(&self.poller),
        );
        async move {
            let tasks::MergedDoneTarget {
                url,
                worktree,
                config,
            } = target.await?;
            let pr = off_worker("keitora-merged-pr", move || tasks::merged_pr(&url)).await?;
            let done = worker
                .run(move || {
                    let r = tasks::task_mark_done(&state, id);
                    poller.run_once(&state);
                    r
                })
                .await?;
            let park = match worktree.clone() {
                Some(wt) => Some(
                    off_worker("keitora-park", move || {
                        Ok(tasks::park_after_merge(&config, &wt, &pr))
                    })
                    .await?,
                ),
                None => None,
            };
            Ok(MergedDoneResult {
                done,
                worktree,
                park,
            })
        }
        .boxed()
    }
}
