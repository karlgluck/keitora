//! The board's controller: the one place a board intent, or a task call of the inspector
//! or the task form, becomes a Surface call. It holds no state and raises no toast;
//! `BoardStore::begin` decides whether an intent runs and `BoardStore::settle` folds its
//! result (`store/intents.rs`), and `task_calls::fold` reads a task call's answer.

use futures::future::BoxFuture;
use futures::FutureExt;
use keitora_surfaces::tasks::{
    BoardSnapshot, ClaimResult, DispatchOutcome, MergedDoneResult, Pending, PrStatus,
    TaskUpdatePatch,
};
use keitora_surfaces::{BackendError, EventReceiver, Keitora};

use super::task_calls::{TaskCall, TaskCallDone};

/// Something the board asks the backend to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardIntent {
    /// Read the board of `project` (the active one when it was asked for).
    Reload { project: Option<String> },
    /// Claim a task as `actor`.
    Claim { id: i64, actor: String },
    /// Release a task back to Open.
    Release { id: i64 },
    /// Dispatch a task to a worktree (`""`: one-click, the backend picks a pool lane).
    Dispatch { worktree: String, id: i64 },
    /// Move a task to the backlog.
    Backlog { id: i64 },
    /// Bring a backlog task back to Open.
    Reopen { id: i64 },
    /// Pause a task in Ready, waiting on `pending` (`None`: what it waited on).
    Ready { id: i64, pending: Option<Pending> },
    /// Set what a task waits on (`None` clears it).
    SetPending { id: i64, pending: Option<Pending> },
    /// Look up the live state of the Ready cards' PRs.
    PrStatuses { urls: Vec<String> },
    /// Mark done a Ready task whose PR is merged, parking the worktree it came from.
    MarkMergedDone { id: i64 },
}

/// The typed result of a board intent's call.
#[derive(Clone, Debug, PartialEq)]
pub enum BoardDone {
    Snapshot(Result<Box<BoardSnapshot>, BackendError>),
    /// Only whether the claim went through is read.
    Claimed(Result<Box<ClaimResult>, BackendError>),
    Released(Result<(), BackendError>),
    Dispatched(Result<DispatchOutcome, BackendError>),
    Backlogged(Result<(), BackendError>),
    Reopened(Result<(), BackendError>),
    Readied(Result<(), BackendError>),
    PendingSet(Result<(), BackendError>),
    PrStatuses(Result<Vec<PrStatus>, BackendError>),
    MergedDone(Result<Box<MergedDoneResult>, BackendError>),
}

#[derive(Clone)]
pub struct BoardController {
    keitora: Keitora,
}

impl BoardController {
    pub fn new(keitora: Keitora) -> Self {
        BoardController { keitora }
    }

    /// The world's events.
    /// The task calls themselves, for a caller that chains several (the task form's
    /// save in another project, with its PR and dependencies).
    pub fn tasks(&self) -> std::sync::Arc<dyn keitora_surfaces::Tasks> {
        std::sync::Arc::clone(&self.keitora.tasks)
    }

    pub fn subscribe(&self) -> EventReceiver {
        self.keitora.subscribe()
    }

    /// Run an intent's call.
    pub fn run(&self, intent: BoardIntent) -> BoxFuture<'static, (BoardIntent, BoardDone)> {
        let b = &self.keitora.tasks;
        let done: BoxFuture<'static, BoardDone> = match &intent {
            BoardIntent::Reload { .. } => b
                .board_snapshot()
                .map(|r| BoardDone::Snapshot(r.map(Box::new)))
                .boxed(),
            BoardIntent::Claim { id, actor } => b
                .task_claim(*id, actor)
                .map(|r| BoardDone::Claimed(r.map(Box::new)))
                .boxed(),
            BoardIntent::Release { id } => b.task_release(*id).map(BoardDone::Released).boxed(),
            BoardIntent::Dispatch { worktree, id } => b
                .dispatch_apply(worktree, *id)
                .map(BoardDone::Dispatched)
                .boxed(),
            BoardIntent::Backlog { id } => b.task_backlog(*id).map(BoardDone::Backlogged).boxed(),
            BoardIntent::Reopen { id } => b.task_reopen(*id).map(BoardDone::Reopened).boxed(),
            BoardIntent::Ready { id, pending } => {
                b.task_ready(*id, *pending).map(BoardDone::Readied).boxed()
            }
            BoardIntent::SetPending { id, pending } => {
                let patch = TaskUpdatePatch {
                    pending: Some(pending.map_or("", Pending::as_str).to_string()),
                    ..TaskUpdatePatch::default()
                };
                b.task_update(*id, patch).map(BoardDone::PendingSet).boxed()
            }
            BoardIntent::PrStatuses { urls } => b
                .pr_statuses(urls.clone())
                .map(BoardDone::PrStatuses)
                .boxed(),
            BoardIntent::MarkMergedDone { id } => b
                .task_mark_merged_done(*id)
                .map(|r| BoardDone::MergedDone(r.map(Box::new)))
                .boxed(),
        };
        async move { (intent, done.await) }.boxed()
    }

    /// Run a task call (the inspector's and the task form's; see `task_calls`). Only
    /// whether an action went through is read.
    pub fn call(&self, call: &TaskCall) -> BoxFuture<'static, TaskCallDone> {
        let t = &self.keitora.tasks;
        match call {
            TaskCall::Get { id } => t
                .task_get(*id)
                .map(|r| TaskCallDone::Detail(r.map(|d| d.map(Box::new))))
                .boxed(),
            TaskCall::Done { id, actor } => t
                .task_done(*id, actor)
                .map(|r| TaskCallDone::Unit(r.map(drop)))
                .boxed(),
            TaskCall::MarkDone { id } => t
                .task_mark_done(*id)
                .map(|r| TaskCallDone::Unit(r.map(drop)))
                .boxed(),
            TaskCall::Reopen { id } => t.task_reopen(*id).map(TaskCallDone::Unit).boxed(),
            TaskCall::Unclaim { id, actor } => {
                t.task_unclaim(*id, actor).map(TaskCallDone::Unit).boxed()
            }
            TaskCall::Delete { id } => t.task_delete(*id).map(TaskCallDone::Unit).boxed(),
            TaskCall::Create {
                title,
                description,
                priority,
                tags,
            } => t
                .task_new(title, description, *priority, tags.clone())
                .map(|r| TaskCallDone::Unit(r.map(drop)))
                .boxed(),
            TaskCall::Update { id, patch } => t
                .task_update(*id, patch.clone())
                .map(TaskCallDone::Unit)
                .boxed(),
        }
    }
}

#[cfg(test)]
#[path = "controller_tests.rs"]
mod tests;
