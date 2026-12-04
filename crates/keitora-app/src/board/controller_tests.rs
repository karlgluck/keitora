//! The board's intents without a window: begin in the store, run through the controller
//! over a `Demo`, fold the result, and check the recorded calls, the store and the
//! notices.

use std::sync::Arc;

use futures::executor::block_on;
use keitora_demo::{Action, ActionKind, Demo};
use keitora_surfaces::clock::FixedClock;
use keitora_surfaces::tasks::TaskStatus;
use keitora_surfaces::ManualTimer;

use super::*;
use crate::board::store::intents::BoardFolded;
use crate::board::store::BoardStore;
use crate::board::DISPATCH_TOAST;
use crate::store::{initial_reads, load_all, RailStore};
use crate::toast::ToastKind;

struct Rig {
    mock: Demo,
    ctl: BoardController,
    store: BoardStore,
}

/// A board over the `normal` scenario, its inputs as the rail reads them (main is the
/// actor) and its first read applied.
fn rig() -> Rig {
    let mock = Demo::named("normal", Arc::new(ManualTimer::new())).expect("scenario");
    let mut rail = RailStore::new(Arc::new(FixedClock::new(mock.now_ms())), mock.user_home());
    rail.apply_all(block_on(load_all(&mock.keitora(), initial_reads())));
    let mut store = BoardStore::new(false);
    store.set_inputs(rail.board_inputs());
    let ctl = BoardController::new(mock.keitora());
    let mut r = Rig { mock, ctl, store };
    r.settle(r.reload());
    r.mock.clear_log();
    r
}

impl Rig {
    fn reload(&self) -> BoardIntent {
        BoardIntent::Reload {
            project: self.store.inputs().project.clone(),
        }
    }

    /// Dispatch as the view does: begin, then (when it runs) the call and its fold.
    fn dispatch(&mut self, intent: BoardIntent) -> Option<BoardFolded> {
        if !self.store.begin(&intent).run {
            return None;
        }
        let (intent, done) = block_on(self.ctl.run(intent));
        Some(self.store.settle(intent, done))
    }

    fn settle(&mut self, intent: BoardIntent) -> BoardFolded {
        self.dispatch(intent).expect("it runs")
    }

    fn actions(&self) -> Vec<Action> {
        self.mock
            .action_log()
            .into_iter()
            .map(|l| l.action)
            .collect()
    }

    fn status(&self, id: i64) -> TaskStatus {
        self.store.task(id).expect("the task").status
    }
}

fn claim(id: i64) -> BoardIntent {
    BoardIntent::Claim {
        id,
        actor: "main".into(),
    }
}

#[test]
fn a_failed_claim_sets_the_inline_error_and_frees_the_task() {
    let mut r = rig();
    r.mock.fail_next(ActionKind::TaskClaim);
    let f = r.settle(claim(20));
    assert!(r
        .store
        .error()
        .is_some_and(|e| e.contains("injected failure")));
    assert!(f.changes.board, "the header shows the error");
    // Only inline: React's `act` doesn't toast, and nothing is read again.
    assert!(f.notices.is_empty() && !f.reload);
    assert!(!r.store.in_flight(20), "the task is free for another try");
    // The next action clears the error before its call.
    let begun = r.store.begin(&claim(20));
    assert!(begun.run && begun.changes.board);
    assert_eq!(r.store.error(), None);
}

#[test]
fn a_claim_then_a_release_reloads_after_each() {
    let mut r = rig();
    let f = r.settle(claim(20));
    assert!(f.reload && f.notices.is_empty());
    r.settle(r.reload());
    assert_eq!(r.status(20), TaskStatus::Active);
    let f = r.settle(BoardIntent::Release { id: 20 });
    assert!(f.reload);
    r.settle(r.reload());
    assert_eq!(r.status(20), TaskStatus::Open);
    let (claims, releases): (Vec<_>, Vec<_>) = r
        .actions()
        .into_iter()
        .filter(|a| matches!(a, Action::TaskClaim { .. } | Action::TaskRelease { .. }))
        .partition(|a| matches!(a, Action::TaskClaim { .. }));
    assert_eq!(
        claims,
        [Action::TaskClaim {
            id: 20,
            actor: "main".into()
        }]
    );
    assert_eq!(releases, [Action::TaskRelease { id: 20 }]);
}

#[test]
fn every_dispatch_outcome_is_toasted_and_a_send_flies_in() {
    let mut r = rig();
    // bravo is idle and #16 is its front card: a drop on its own lane sends it.
    let f = r.settle(BoardIntent::Dispatch {
        worktree: "bravo".into(),
        id: 16,
    });
    assert_eq!(f.fly_in, Some((16, "bravo".to_string())));
    assert!(f.reload);
    let [n] = f.notices.as_slice() else {
        panic!("one notice: {:?}", f.notices)
    };
    let t = n.toast();
    assert_eq!(t.kind, ToastKind::Success);
    assert_eq!(t.key.as_deref(), Some(DISPATCH_TOAST));
    assert_eq!(t.body, "Sent #16 to @bravo");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "bravo".into(),
            task_id: 16
        }]
    );
    // main is busy: the task is assigned there, pending, and a keyed toast says why.
    let open = r
        .store
        .tasks()
        .iter()
        .find(|t| t.status == TaskStatus::Open && t.assigned_to.is_none() && !t.is_blocked())
        .map(|t| t.id)
        .expect("an open task");
    let f = r.settle(BoardIntent::Dispatch {
        worktree: "main".into(),
        id: open,
    });
    assert_eq!(f.fly_in, None);
    let [n] = f.notices.as_slice() else {
        panic!("one notice: {:?}", f.notices)
    };
    let t = n.toast();
    assert_eq!(t.kind, ToastKind::Info);
    assert_eq!(t.key.as_deref(), Some(DISPATCH_TOAST));
    assert!(
        t.body
            .starts_with(&format!("Assigned #{open} to @main (pending")),
        "{}",
        t.body
    );
}

#[test]
fn a_one_click_dispatch_asks_for_no_worktree_and_names_the_picked_one() {
    let mut r = rig();
    let f = r.settle(BoardIntent::Dispatch {
        worktree: String::new(),
        id: 20,
    });
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: String::new(),
            task_id: 20
        }]
    );
    let [n] = f.notices.as_slice() else {
        panic!("one notice: {:?}", f.notices)
    };
    let body = n.toast().body;
    r.settle(r.reload());
    let picked = r.store.task(20).and_then(|t| t.assigned_to.clone());
    assert!(picked.is_some(), "assigned to the picked lane");
    assert!(
        body.contains(&format!("#20 to @{}", picked.unwrap())),
        "{body}"
    );
}

#[test]
fn a_failed_release_or_dispatch_toasts_and_sets_the_inline_error() {
    let mut r = rig();
    for (intent, kind, prefix) in [
        (BoardIntent::Release { id: 24 }, ActionKind::TaskRelease, ""),
        (
            BoardIntent::Dispatch {
                worktree: "bravo".into(),
                id: 16,
            },
            ActionKind::DispatchApply,
            "Dispatch refused: ",
        ),
    ] {
        r.mock.fail_next(kind);
        let f = r.settle(intent.clone());
        let [n] = f.notices.as_slice() else {
            panic!("{intent:?}: one notice: {:?}", f.notices)
        };
        let t = n.toast();
        assert_eq!(t.kind, ToastKind::Error);
        assert!(t.body.starts_with(prefix), "{intent:?}: {}", t.body);
        assert_eq!(Some(t.body.as_str()), r.store.error(), "{intent:?}");
        assert!(f.fly_in.is_none());
    }
}

#[test]
fn a_card_moves_to_the_backlog_and_back() {
    let mut r = rig();
    let f = r.settle(BoardIntent::Backlog { id: 20 });
    assert!(f.reload);
    assert_eq!(f.notices[0].toast().body, "Moved #20 to the backlog");
    r.settle(r.reload());
    assert!(r.store.tasks().iter().all(|t| t.id != 20), "off the board");
    assert_eq!(
        r.store.task(20).map(|t| t.status),
        Some(TaskStatus::Backlog)
    );
    let f = r.settle(BoardIntent::Reopen { id: 20 });
    assert_eq!(f.notices[0].toast().body, "Reopened #20");
    r.settle(r.reload());
    assert_eq!(r.store.task(20).map(|t| t.status), Some(TaskStatus::Open));
    assert_eq!(
        r.actions(),
        [
            Action::TaskBacklog { id: 20 },
            Action::TaskReopen { id: 20 }
        ]
    );
}

#[test]
fn a_failed_send_the_read_finds_later_is_toasted_once() {
    use keitora_surfaces::tasks::{BoardSnapshot, DispatchFailure};
    let mut r = rig();
    let project = r.store.inputs().project.clone().unwrap();
    let snap = |failures: Vec<DispatchFailure>| {
        BoardDone::Snapshot(Ok(Box::new(BoardSnapshot {
            project: project.clone(),
            tasks: Vec::new(),
            failures,
            ..Default::default()
        })))
    };
    let fail = DispatchFailure {
        task_id: 16,
        worktree: "bravo".into(),
        reason: "could not send to @bravo; it stays pending".into(),
        at: "t9".into(),
    };
    let f = r.store.settle(r.reload(), snap(vec![fail.clone()]));
    let [n] = f.notices.as_slice() else {
        panic!("one notice: {:?}", f.notices)
    };
    let t = n.toast();
    assert_eq!(t.kind, ToastKind::Error);
    assert_eq!(
        t.body,
        "Send failed: #16 → @bravo — could not send to @bravo; it stays pending"
    );
    let f = r.store.settle(r.reload(), snap(vec![fail]));
    assert!(f.notices.is_empty(), "once");
}

#[test]
fn a_dispatch_is_ignored_while_the_same_task_has_a_call_in_flight() {
    let mut r = rig();
    let dispatch = BoardIntent::Dispatch {
        worktree: "bravo".into(),
        id: 16,
    };
    assert!(r.store.begin(&dispatch).run);
    assert!(r.store.in_flight(16));
    assert!(!r.store.begin(&dispatch).run, "a second dispatch");
    assert!(
        !r.store.begin(&BoardIntent::Release { id: 16 }).run,
        "or release"
    );
    assert!(r.store.begin(&claim(20)).run, "another task runs");
    let (intent, done) = block_on(r.ctl.run(dispatch.clone()));
    r.store.settle(intent, done);
    assert!(!r.store.in_flight(16));
    assert!(r.store.begin(&dispatch).run, "free again once it settled");
}

/// With no worktree selected there is nobody to claim as: the claim is refused.
#[test]
fn a_claim_is_refused_with_no_actor() {
    let mut r = rig();
    let mut inputs = r.store.inputs().clone();
    inputs.actor = None;
    r.store.set_inputs(inputs);
    assert!(r.dispatch(claim(20)).is_none());
    assert!(!r.store.in_flight(20));
    assert_eq!(r.actions(), []);
}

#[test]
fn a_reload_applies_its_snapshot_and_a_failed_one_shows_its_error() {
    let mut r = rig();
    assert!(
        r.dispatch(BoardIntent::Reload { project: None }).is_none(),
        "no project: nothing to read"
    );
    let before = r.store.revision();
    let f = r.settle(r.reload());
    assert!(r.store.revision() > before, "the read was applied");
    assert!(f.notices.is_empty() && !f.reload);
    // A failed read shows its error only while its project is still the active one.
    let other = BoardIntent::Reload {
        project: Some("other-proj".into()),
    };
    let done = BoardDone::Snapshot(Err(keitora_surfaces::BackendError::Failed("x".into())));
    r.store.settle(other, done.clone());
    assert_eq!(r.store.error(), None);
    r.store.settle(r.reload(), done);
    assert_eq!(r.store.error(), Some("x"));
}

/// Mark done finishes a task whoever holds it (as the app, never the CLI), keeping its
/// assignee, toasts what it unblocked and reads the board again; Reopen brings it back.
#[test]
fn mark_done_finishes_another_worktree_s_task_and_reopen_brings_it_back() {
    let mut r = rig();
    // Claimed by another worktree than the board's actor.
    r.settle(BoardIntent::Claim {
        id: 20,
        actor: "alpha".into(),
    });
    r.settle(r.reload());
    r.mock.clear_log();
    let f = r.settle(BoardIntent::MarkDone { id: 20 });
    assert!(f.reload);
    assert_eq!(r.actions(), [Action::TaskMarkDone { id: 20 }]);
    r.settle(r.reload());
    let t = r.store.task(20).expect("the task");
    assert_eq!(
        (t.status, t.assigned_to.as_deref()),
        (TaskStatus::Done, Some("alpha"))
    );
    assert!(!r.store.in_flight(20));
    r.settle(BoardIntent::Reopen { id: 20 });
    r.settle(r.reload());
    let t = r.store.task(20).expect("the task");
    assert_eq!(
        (t.status, t.assigned_to.as_deref()),
        (TaskStatus::Open, None)
    );
}

#[test]
fn a_mark_done_toast_names_what_it_unblocked() {
    use crate::board::store::intents::marked_done;
    assert_eq!(marked_done(4, &[]), "Marked #4 done");
    assert_eq!(marked_done(4, &[7, 9]), "Marked #4 done; unblocked #7, #9");
}
