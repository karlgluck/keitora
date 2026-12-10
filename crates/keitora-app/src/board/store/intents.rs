//! The board's intent fold: `begin` marks a task in flight (or refuses the intent) and
//! clears the inline error; `settle` folds the call's result into the store and returns
//! the notices, the fly-in and whether to read the board again.
//!
//! Every dispatch outcome is toasted (`useDispatchActions`): a send, a pending card with
//! why it waits, a failed send (also inline), and a refusal (inline too). A failed send
//! the board's read finds later, the lane pump's included, is toasted once.

use super::{BoardChanges, BoardStore};
use crate::board::controller::{BoardDone, BoardIntent};
use crate::board::dispatch_menu::{classify_dispatch, DispatchEffect};
use crate::board::DISPATCH_TOAST;
use crate::intent::Notice;
use crate::toast::Toast;

/// Whether a board intent runs, and what beginning it changed.
#[derive(Debug, Default, PartialEq)]
pub struct BoardBegun {
    pub changes: BoardChanges,
    /// False: refused (no project or actor, or the task already has a call in flight).
    pub run: bool,
}

/// What a settled board intent changed and asks the view to do.
#[derive(Debug, Default, PartialEq)]
pub struct BoardFolded {
    pub changes: BoardChanges,
    pub notices: Vec<Notice>,
    /// A fresh inject: fly this task in on this worktree's row.
    pub fly_in: Option<(i64, String)>,
    /// Read the board again.
    pub reload: bool,
}

/// The key of a task's failed-send toast: a later failure of the same task (the read's
/// own, after the dispatch's) replaces it.
pub fn send_failed_key(id: i64) -> String {
    format!("board-send-failed:{id}")
}

/// The toast of a failed send the board's read found.
pub fn failure_toast(f: &keitora_surfaces::tasks::DispatchFailure) -> Toast {
    Toast::error(format!(
        "Send failed: #{} → @{} — {}",
        f.task_id, f.worktree, f.reason
    ))
    .key(send_failed_key(f.task_id))
}

impl BoardStore {
    /// Start `intent`, or refuse it.
    pub fn begin(&mut self, intent: &BoardIntent) -> BoardBegun {
        let id = match intent {
            BoardIntent::Reload { project } => {
                return BoardBegun {
                    run: project.is_some(),
                    ..BoardBegun::default()
                };
            }
            BoardIntent::Claim { .. } if self.inputs.actor.is_none() => {
                return BoardBegun::default();
            }
            // A lookup holds no task; one with nothing to look up doesn't run.
            BoardIntent::PrStatuses { urls } => {
                return BoardBegun {
                    run: !urls.is_empty(),
                    ..BoardBegun::default()
                };
            }
            BoardIntent::Claim { id, .. }
            | BoardIntent::Release { id }
            | BoardIntent::Dispatch { id, .. }
            | BoardIntent::Backlog { id }
            | BoardIntent::Reopen { id }
            | BoardIntent::Ready { id, .. }
            | BoardIntent::SetPending { id, .. }
            | BoardIntent::MarkMergedDone { id } => *id,
        };
        // A second call for a task while one is in flight is ignored.
        if !self.inflight.insert(id) {
            return BoardBegun::default();
        }
        BoardBegun {
            changes: self.set_error(None),
            run: true,
        }
    }

    /// Fold a settled intent's result.
    pub fn settle(&mut self, intent: BoardIntent, done: BoardDone) -> BoardFolded {
        let mut f = BoardFolded::default();
        match (intent, done) {
            (BoardIntent::Reload { project }, BoardDone::Snapshot(r)) => {
                f.changes = match r {
                    // A snapshot for another project is dropped; one that applies clears
                    // the error.
                    Ok(snap) => self.apply_snapshot(*snap).unwrap_or_default(),
                    Err(e) => self.read_failed(project.as_deref(), e.message().to_string()),
                };
                f.notices.extend(
                    self.take_fresh_failures()
                        .iter()
                        .map(|x| Notice::Toast(failure_toast(x))),
                );
            }
            (BoardIntent::Claim { id, .. }, BoardDone::Claimed(r)) => {
                self.inflight.remove(&id);
                match r {
                    Ok(_) => f.reload = true,
                    // Only inline: React's `act` doesn't toast.
                    Err(e) => f.changes = self.set_error(Some(e.message().to_string())),
                }
            }
            (BoardIntent::Release { id }, BoardDone::Released(r)) => {
                self.inflight.remove(&id);
                match r {
                    Ok(()) => f.reload = true,
                    Err(e) => self.action_failed(None, &e, &mut f),
                }
            }
            (BoardIntent::Dispatch { worktree, id }, BoardDone::Dispatched(r)) => {
                self.inflight.remove(&id);
                f.reload = r.is_ok();
                match r {
                    Ok(outcome) => match classify_dispatch(&outcome, id, &worktree) {
                        DispatchEffect::Injected { worktree, toast } => {
                            f.fly_in = Some((id, worktree));
                            f.notices
                                .push(Notice::Toast(Toast::success(toast).key(DISPATCH_TOAST)));
                        }
                        DispatchEffect::Pending { toast } | DispatchEffect::Noop { toast } => {
                            f.notices
                                .push(Notice::Toast(Toast::info(toast).key(DISPATCH_TOAST)));
                        }
                        DispatchEffect::Failed { toast } => {
                            f.changes = self.set_error(Some(toast.clone()));
                            f.notices
                                .push(Notice::Toast(Toast::error(toast).key(send_failed_key(id))));
                        }
                    },
                    // A refusal (outside the pool, blocked, backlog, …): nothing changed;
                    // the toast and the inline error say why.
                    Err(e) => self.action_failed(Some("Dispatch refused"), &e, &mut f),
                }
            }
            (BoardIntent::Backlog { id }, BoardDone::Backlogged(r)) => {
                self.inflight.remove(&id);
                self.moved(r, format!("Moved #{id} to the backlog"), &mut f);
            }
            (BoardIntent::Reopen { id }, BoardDone::Reopened(r)) => {
                self.inflight.remove(&id);
                self.moved(r, format!("Reopened #{id}"), &mut f);
            }
            (BoardIntent::Ready { id, .. }, BoardDone::Readied(r)) => {
                self.inflight.remove(&id);
                self.moved(r, format!("Moved #{id} to Ready"), &mut f);
            }
            (BoardIntent::SetPending { id, .. }, BoardDone::PendingSet(r)) => {
                self.inflight.remove(&id);
                match r {
                    Ok(()) => f.reload = true,
                    Err(e) => self.action_failed(None, &e, &mut f),
                }
            }
            // Marked done: the toast says whether the worktree was parked, and if not, why.
            (BoardIntent::MarkMergedDone { id }, BoardDone::MergedDone(r)) => {
                self.inflight.remove(&id);
                match r {
                    Ok(done) => {
                        f.notices.push(Notice::Toast(Toast::success(done.toast())));
                        f.reload = true;
                    }
                    Err(e) => self.action_failed(Some("Mark Done failed"), &e, &mut f),
                }
            }
            // A lookup that failed leaves the last states up (`gh` may be briefly away):
            // it falls to the catch-all below.
            (BoardIntent::PrStatuses { urls }, BoardDone::PrStatuses(Ok(list))) => {
                f.changes = self.set_pr_statuses(&urls, list);
            }
            // A result never meets another intent's kind (the controller pairs them).
            _ => {}
        }
        f
    }

    /// A backlog move or a reopen settled: a toast and a read on success, the error
    /// otherwise.
    fn moved(
        &mut self,
        r: Result<(), keitora_surfaces::BackendError>,
        line: String,
        f: &mut BoardFolded,
    ) {
        match r {
            Ok(()) => {
                f.notices.push(Notice::Toast(Toast::success(line)));
                f.reload = true;
            }
            Err(e) => self.action_failed(None, &e, f),
        }
    }

    /// A call failed: toast it and show it in the inline error.
    fn action_failed(
        &mut self,
        prefix: Option<&str>,
        e: &keitora_surfaces::BackendError,
        f: &mut BoardFolded,
    ) {
        let n = Notice::failure(prefix, e);
        f.changes = self.set_error(Some(n.toast().body));
        f.notices.push(n);
    }

    /// Whether `id` has a call in flight.
    #[cfg(test)]
    pub fn in_flight(&self, id: i64) -> bool {
        self.inflight.contains(&id)
    }
}
