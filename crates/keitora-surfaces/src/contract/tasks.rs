//! The Tasks contract: the board, the inspector and the task form, and the refusals'
//! kind and words.

use super::*;

/// The inspector's and the task form's writes resolve on a fresh world: `Ok`,
/// `Unavailable` (not served yet), or `NotFound` (the world has no task to act on). Never
/// another error, never a hang.
pub fn every_task_write_resolves(make: Make) {
    let s = make(&World::standard());
    let b = &s.keitora;
    fn resolves<T>(what: &str, r: Result<T, BackendError>) {
        if let Err(e) = r {
            assert!(
                matches!(e, BackendError::Unavailable(_) | BackendError::NotFound(_)),
                "{what}: {e:?}"
            );
        }
    }
    let patch = crate::tasks::TaskUpdatePatch {
        title: Some("t".into()),
        ..Default::default()
    };
    resolves("task_update", block_on(b.tasks.task_update(1, patch)));
    resolves("task_done", block_on(b.tasks.task_done(1, "alpha")));
    resolves("task_unclaim", block_on(b.tasks.task_unclaim(1, "alpha")));
    resolves("task_delete", block_on(b.tasks.task_delete(1)));
    resolves(
        "task_new",
        block_on(
            b.tasks
                .task_new("t", "", crate::tasks::Priority::Normal, Vec::new()),
        ),
    );
}

/// The board holds the world's tasks but the backlog, stamped with the project's
/// resolved name, each blocked by its unfinished dependencies.
pub fn board_follows_the_world(make: Make) {
    let world = tasks_world();
    let s = make(&world);
    let b = &s.keitora;
    assert_eq!(
        block_on(b.tasks.board_snapshot()).unwrap().project,
        "proj-core"
    );
    let want: Vec<_> = world
        .tasks_of("proj")
        .into_iter()
        .filter(|t| t.status != TaskStatus::Backlog)
        .map(|t| (t.id, t.status, t.assigned_to.clone()))
        .collect();
    assert_eq!(board_rows(b), want);
    let board = block_on(b.tasks.board_snapshot()).unwrap();
    let two = board.tasks.iter().find(|t| t.id == 2).unwrap();
    assert_eq!(two.blocked_by, [1]);
    let sent: Vec<_> = board
        .reservations
        .iter()
        .map(|r| (r.task_id, r.worktree.as_str()))
        .collect();
    assert_eq!(sent, [(6, "proj")]);
}

/// Each lane's active task is the one claimed on it.
pub fn active_tasks_follow_the_world(make: Make) {
    let s = make(&tasks_world());
    let active: Vec<_> = block_on(s.keitora.tasks.active_tasks())
        .unwrap()
        .into_iter()
        .map(|a| (a.worktree, a.id))
        .collect();
    assert_eq!(active, [("alpha".to_string(), 3)]);
}

/// A task's detail carries its dependency tree and its log; an unknown task has none.
pub fn task_get_carries_deps_and_logs(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let two = block_on(b.tasks.task_get(2)).unwrap().unwrap();
    assert!(two.deps.iter().any(|d| d.id == 1), "{:?}", two.deps);
    assert!(
        two.logs.iter().any(|l| l.action == "created"),
        "{:?}",
        two.logs
    );
    assert!(block_on(b.tasks.task_get(999)).unwrap().is_none());
}

/// A new task is open, written by the app, on the board, and the rail hears of it.
pub fn new_task_appears_and_tells(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    (s.tick)();
    let mut rx = b.subscribe();
    let t = block_on(
        b.tasks
            .task_new("A new one", "why", Priority::High, vec!["ui".into()]),
    )
    .unwrap();
    assert_eq!(t.status, TaskStatus::Open);
    assert_eq!(t.created_by.as_deref(), Some(crate::APP_ACTOR));
    assert!(board_rows(b).iter().any(|r| r.0 == t.id));
    (s.tick)();
    assert!(told_tasks(&drain(&mut rx)) >= 1);
}

/// A task can go to another registered project without switching to it: it is on that
/// project's board, not the active one's, and updates by that project's key. An unknown key
/// is `NotFound`.
pub fn a_task_goes_to_another_project(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let t = block_on(b.tasks.task_new_in(
        "other-proj",
        "Bump the shared dep",
        "",
        Priority::Normal,
        vec!["deps".into()],
    ))
    .unwrap();
    assert_eq!(t.status, TaskStatus::Open);
    let other = block_on(b.tasks.board_snapshot_in("other-proj")).unwrap();
    assert_eq!(other.project, "other-proj");
    assert!(other.tasks.iter().any(|o| o.title == "Bump the shared dep"));
    let active = block_on(b.tasks.board_snapshot()).unwrap();
    assert!(!active
        .tasks
        .iter()
        .any(|o| o.title == "Bump the shared dep"));

    let patch = TaskUpdatePatch {
        pr_url: Some("https://example.com/pull/1".into()),
        ..Default::default()
    };
    block_on(b.tasks.task_update_in("other-proj", t.id, patch)).unwrap();
    let other = block_on(b.tasks.board_snapshot_in("other-proj")).unwrap();
    let got = other.tasks.iter().find(|o| o.id == t.id).unwrap();
    assert_eq!(got.pr_url.as_deref(), Some("https://example.com/pull/1"));

    let active = block_on(b.tasks.board_snapshot_in("proj")).unwrap();
    assert_eq!(active.project, "proj-core");
    not_found(
        "task_new_in",
        block_on(
            b.tasks
                .task_new_in("nope", "x", "", Priority::Normal, Vec::new()),
        ),
    );
    not_found(
        "board_snapshot_in",
        block_on(b.tasks.board_snapshot_in("nope")),
    );
}

/// An update sets the patch's fields; an empty patch is refused.
pub fn update_patches_and_refuses_empty(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let patch = TaskUpdatePatch {
        title: Some("Write the better parser".into()),
        ..Default::default()
    };
    block_on(b.tasks.task_update(1, patch)).unwrap();
    assert_eq!(task_of(b, 1).title, "Write the better parser");
    assert!(is_invalid(block_on(
        b.tasks.task_update(1, TaskUpdatePatch::default())
    )));
}

/// An update replaces the task's whole tag set; an empty set clears it.
pub fn update_replaces_the_tags(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let tags = |v: &[&str]| TaskUpdatePatch {
        tags: Some(v.iter().map(|t| t.to_string()).collect()),
        ..Default::default()
    };
    block_on(b.tasks.task_update(1, tags(&["ui", "docs"]))).unwrap();
    let mut got = task_of(b, 1).tags.clone();
    got.sort();
    assert_eq!(got, ["docs", "ui"]);
    block_on(b.tasks.task_update(1, tags(&[]))).unwrap();
    assert!(task_of(b, 1).tags.is_empty());
}

/// Dependencies can be dropped and added after creation; a self-dependency, a cycle and
/// a duplicate edge are refused.
pub fn deps_are_edited_and_refuse_cycles(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    block_on(b.tasks.task_remove_dep(2, 1)).unwrap();
    assert!(task_of(b, 2).blocked_by.is_empty());
    block_on(b.tasks.task_add_dep(2, 1)).unwrap();
    assert_eq!(task_of(b, 2).blocked_by, [1]);
    assert!(is_invalid(block_on(b.tasks.task_add_dep(2, 1))), "dup");
    assert!(is_invalid(block_on(b.tasks.task_add_dep(1, 1))), "self");
    assert!(is_invalid(block_on(b.tasks.task_add_dep(1, 2))), "cycle");
}

/// A blocked task can't be claimed; finishing its blocker unblocks it; a re-claim by the
/// owner is idempotent; only the owner finishes a task.
pub fn claim_then_done_unblocks(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    assert!(
        is_invalid(block_on(b.tasks.task_claim(2, "proj"))),
        "blocked"
    );
    assert_eq!(
        block_on(b.tasks.task_claim(1, "proj")).unwrap().outcome,
        ClaimOutcome::Claimed
    );
    assert_eq!(
        block_on(b.tasks.task_claim(1, "proj")).unwrap().outcome,
        ClaimOutcome::AlreadyYours
    );
    assert!(
        is_invalid(block_on(b.tasks.task_done(1, "alpha"))),
        "not the owner"
    );
    let done = block_on(b.tasks.task_done(1, "proj")).unwrap();
    assert_eq!(done.task.status, TaskStatus::Done);
    assert_eq!(done.unblocked, [2]);
    assert_eq!(
        block_on(b.tasks.task_claim(2, "proj")).unwrap().outcome,
        ClaimOutcome::Claimed
    );
}

/// Only a task's owner gives it back.
pub fn unclaim_refuses_a_non_owner(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    assert!(is_invalid(block_on(b.tasks.task_unclaim(3, "proj"))));
    block_on(b.tasks.task_unclaim(3, "alpha")).unwrap();
    let three = task_of(b, 3);
    assert_eq!(
        (three.status, three.assigned_to.clone()),
        (TaskStatus::Open, None)
    );
}

/// A release reopens any held task; a finished one can't be released.
pub fn release_reopens(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    block_on(b.tasks.task_release(3)).unwrap();
    let three = task_of(b, 3);
    assert_eq!(
        (three.status, three.assigned_to.clone()),
        (TaskStatus::Open, None)
    );
    assert!(is_invalid(block_on(b.tasks.task_release(4))), "done");
}

/// Releasing a task that was sent to a lane clears its sent mark: dispatching it there
/// again queues it afresh rather than reporting it already sent.
pub fn release_clears_a_sent_mark(make: Make) {
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    block_on(b.tasks.task_release(6)).unwrap();
    assert!(block_on(b.tasks.board_snapshot())
        .unwrap()
        .reservations
        .is_empty());
    let again = block_on(b.tasks.dispatch_apply("proj", 6)).unwrap();
    assert!(!again.dispatched, "{again:?}");
}

/// A task another depends on can't be deleted; one nothing depends on can.
pub fn delete_refuses_a_depended_on_task(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    assert!(is_invalid(block_on(b.tasks.task_delete(1))));
    block_on(b.tasks.task_delete(5)).unwrap();
    assert!(block_on(b.tasks.task_get(5)).unwrap().is_none());
}

/// Without a server a dispatch reserves the task on the lane and queues it there.
pub fn dispatch_without_a_server_queues(make: Make) {
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    let out = block_on(b.tasks.dispatch_apply("alpha", 1)).unwrap();
    assert!(!out.dispatched);
    assert_eq!(out.reason.as_deref(), Some("alpha busy — reserved"));
    let one = task_of(b, 1);
    assert_eq!(
        (one.status, one.assigned_to.as_deref()),
        (TaskStatus::Open, Some("alpha"))
    );
    assert!(
        block_on(b.tasks.dispatch_apply("alpha", 1)).is_ok(),
        "a re-queue is fine"
    );
}

/// A dispatch is refused for a blocked task, one held elsewhere, and an unknown lane; a
/// task already sent to its lane reports that, idempotently.
pub fn dispatch_refuses_blocked_assigned_or_unknown(make: Make) {
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    assert!(
        is_invalid(block_on(b.tasks.dispatch_apply("alpha", 2))),
        "blocked"
    );
    assert!(
        is_invalid(block_on(b.tasks.dispatch_apply("proj", 3))),
        "held by alpha"
    );
    // An unknown lane is refused in the store's words, as the seam's `Invalid`.
    match block_on(b.tasks.dispatch_apply("ghost", 1)) {
        Err(BackendError::Invalid(m)) => {
            assert!(
                m.starts_with("unknown worktree `ghost`; expected one of: "),
                "{m}"
            )
        }
        other => panic!("an unknown lane: {other:?}"),
    }
    let again = block_on(b.tasks.dispatch_apply("proj", 6)).unwrap();
    assert!(again.dispatched);
    assert_eq!(again.reason.as_deref(), Some(ALREADY_DISPATCHED));
}

/// Every worktree starts in the dispatch pool, the main checkout included; a lane taken
/// out takes no dispatch and is never auto-picked, and the board says which lanes are in.
pub fn dispatch_honours_the_pool(make: Make) {
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    let pool = |b: &Keitora| block_on(b.tasks.board_snapshot()).unwrap().pool.unwrap();
    assert!(pool(b).contains(&"proj".to_string()), "{:?}", pool(b));
    assert!(pool(b).contains(&"alpha".to_string()), "{:?}", pool(b));
    block_on(b.projects.set_worktree_dispatch("proj", "proj", false)).unwrap();
    assert!(!pool(b).contains(&"proj".to_string()), "{:?}", pool(b));
    match block_on(b.tasks.dispatch_apply("proj", 1)) {
        Err(BackendError::Invalid(m)) => assert!(m.contains("not in the dispatch pool"), "{m}"),
        other => panic!("a lane outside the pool: {other:?}"),
    }
    // A one-click Dispatch picks a pool lane and says which.
    let out = block_on(b.tasks.dispatch_apply("", 1)).unwrap();
    let picked = out.worktree.clone().expect("the picked lane");
    assert!(pool(b).contains(&picked), "{picked}");
    assert_ne!(picked, "proj");
    assert_eq!(task_of(b, 1).assigned_to.as_deref(), Some(picked.as_str()));
    // Out and in again.
    block_on(b.projects.set_worktree_dispatch("proj", "alpha", false)).unwrap();
    assert!(!pool(b).contains(&"alpha".to_string()));
    assert!(is_invalid(block_on(b.tasks.dispatch_apply("alpha", 1))));
    block_on(b.projects.set_worktree_dispatch("proj", "alpha", true)).unwrap();
    assert!(pool(b).contains(&"alpha".to_string()));
}

/// Backlog moves a task off the board and its lane; reopen brings it back open. Neither
/// dispatch nor auto-pick takes a backlog task.
pub fn backlog_and_reopen(make: Make) {
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    block_on(b.tasks.task_backlog(1)).unwrap();
    let snap = block_on(b.tasks.board_snapshot()).unwrap();
    assert!(snap.tasks.iter().all(|t| t.id != 1));
    assert!(snap
        .backlog
        .iter()
        .any(|t| t.id == 1 && t.status == TaskStatus::Backlog));
    assert!(
        snap.backlog.iter().any(|t| t.id == 5),
        "the world's own backlog task"
    );
    assert!(is_invalid(block_on(b.tasks.dispatch_apply("", 1))));
    assert!(is_invalid(block_on(b.tasks.dispatch_apply("alpha", 1))));
    block_on(b.tasks.task_reopen(1)).unwrap();
    assert_eq!(task_of(b, 1).status, TaskStatus::Open);
    // Already open and unassigned: nothing to do.
    block_on(b.tasks.task_reopen(1)).unwrap();
    assert!(
        is_invalid(block_on(b.tasks.task_reopen(3))),
        "an active task is released, not reopened"
    );
}

/// Ready takes a task off its lane, remembering the worktree, and records what it waits
/// on; a one-click Dispatch sends it back to that worktree. A backlog or done task can't go
/// there.
pub fn ready_parks_a_task_and_dispatch_resumes_it(make: Make) {
    use crate::tasks::Pending;
    let s = make(&tasks_world().without_server());
    let b = &s.keitora;
    block_on(b.tasks.task_ready(3, Some(Pending::Merge))).unwrap();
    let t = task_of(b, 3);
    assert_eq!(
        (
            t.status,
            t.assigned_to.as_deref(),
            t.last_worktree.as_deref(),
            t.pending.as_deref()
        ),
        (TaskStatus::Ready, None, Some("alpha"), Some("merge"))
    );
    let patch = crate::tasks::TaskUpdatePatch {
        pending: Some("ci_playtest".into()),
        ..Default::default()
    };
    block_on(b.tasks.task_update(3, patch)).unwrap();
    assert_eq!(task_of(b, 3).pending.as_deref(), Some("ci_playtest"));
    let out = block_on(b.tasks.dispatch_apply("", 3)).unwrap();
    assert_eq!(out.worktree.as_deref(), Some("alpha"));
    let t = task_of(b, 3);
    assert_eq!(
        (t.status, t.assigned_to.as_deref()),
        (TaskStatus::Open, Some("alpha"))
    );
    assert!(is_invalid(block_on(b.tasks.task_ready(5, None))), "backlog");
    assert!(is_invalid(block_on(b.tasks.task_ready(4, None))), "done");
}

/// A human's Mark done finishes another worktree's task, keeping its assignee; Reopen then
/// puts it back to open, unassigned.
pub fn mark_done_then_reopen(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let done = block_on(b.tasks.task_mark_done(3)).unwrap();
    assert_eq!(done.task.status, TaskStatus::Done);
    assert_eq!(done.task.assigned_to.as_deref(), Some("alpha"));
    assert_eq!(task_of(b, 3).status, TaskStatus::Done);
    // Already done: fine.
    block_on(b.tasks.task_mark_done(3)).unwrap();
    block_on(b.tasks.task_reopen(3)).unwrap();
    let t = task_of(b, 3);
    assert_eq!(
        (t.status, t.assigned_to.as_deref()),
        (TaskStatus::Open, None)
    );
}

/// Mark Done on a merged card refuses a task with no PR before asking `gh`, and leaves
/// the task as it was.
pub fn mark_merged_done_refuses_a_task_without_a_pr(make: Make) {
    let s = make(&tasks_world());
    let b = &s.keitora;
    let before = task_of(b, 3);
    assert!(before.pr_url.is_none());
    assert!(is_invalid(block_on(b.tasks.task_mark_merged_done(3))));
    assert_eq!(task_of(b, 3).status, before.status);
}

/// With no active project the board is empty and there is nothing to write to.
pub fn no_active_project_has_an_empty_board(make: Make) {
    let s = make(&tasks_world().with_active(None));
    let b = &s.keitora;
    assert!(block_on(b.tasks.board_snapshot()).unwrap().tasks.is_empty());
    assert!(block_on(b.tasks.active_tasks()).unwrap().is_empty());
    assert!(block_on(b.tasks.task_get(1)).unwrap().is_none());
    assert!(matches!(
        block_on(b.tasks.task_new("x", "", Priority::Normal, Vec::new())),
        Err(BackendError::NotFound(_))
    ));
}

/// A task changed outside the backend tells the rail, by the next tick; a quiet tick
/// tells nothing.
pub fn an_outside_task_write_tells_tasks_changed(make: Make) {
    let s = make(&tasks_world());
    (s.tick)();
    let mut rx = s.keitora.subscribe();
    (s.set_task_title)("proj", 1, "Renamed outside");
    (s.tick)();
    assert!(told_tasks(&drain(&mut rx)) >= 1);
    assert_eq!(task_of(&s.keitora, 1).title, "Renamed outside");
    (s.tick)();
    assert_eq!(told_tasks(&drain(&mut rx)), 0);
}

/// A claim of a task held elsewhere is refused as `Invalid` (never the store's own
/// `Conflict`), in the store's words.
pub fn a_refused_claim_is_invalid_not_a_conflict(make: Make) {
    let s = make(&tasks_world());
    let err = block_on(s.keitora.tasks.task_claim(3, "proj")).unwrap_err();
    let want = keitora_tasks::rules::claim_refusal(3, "active", Some("alpha"), &[], "proj");
    assert_eq!(err, BackendError::Invalid(want.unwrap()));
}

/// A release of a finished task is refused as `Invalid`, in the store's words.
pub fn a_refused_release_is_invalid(make: Make) {
    let s = make(&tasks_world());
    let err = block_on(s.keitora.tasks.task_release(4)).unwrap_err();
    let want = keitora_tasks::rules::release_refusal(4, "done");
    assert_eq!(err, BackendError::Invalid(want.unwrap()));
}

/// Finishing another worktree's task is refused as `Invalid`, in the store's words.
pub fn a_refused_done_is_invalid(make: Make) {
    let s = make(&tasks_world());
    let err = block_on(s.keitora.tasks.task_done(3, "proj")).unwrap_err();
    let want = keitora_tasks::rules::done_refusal(3, "active", Some("alpha"), "proj");
    assert_eq!(err, BackendError::Invalid(want.unwrap()));
}

/// One `#[test]` per tasks contract, over the subjects `$make` (`fn(&World) -> Subject`)
/// builds.
#[macro_export]
macro_rules! tasks_contract {
    ($make:expr) => {
        mod tasks_contract {
            #[allow(unused_imports)]
            use super::*;
            use $crate::contract as c;

            fn make(world: &c::World) -> c::Subject {
                ($make)(world)
            }

            #[test]
            fn every_task_write_resolves() {
                c::tasks::every_task_write_resolves(&make);
            }
            #[test]
            fn board_follows_the_world() {
                c::tasks::board_follows_the_world(&make);
            }
            #[test]
            fn active_tasks_follow_the_world() {
                c::tasks::active_tasks_follow_the_world(&make);
            }
            #[test]
            fn task_get_carries_deps_and_logs() {
                c::tasks::task_get_carries_deps_and_logs(&make);
            }
            #[test]
            fn new_task_appears_and_tells() {
                c::tasks::new_task_appears_and_tells(&make);
            }
            #[test]
            fn a_task_goes_to_another_project() {
                c::tasks::a_task_goes_to_another_project(&make);
            }
            #[test]
            fn update_patches_and_refuses_empty() {
                c::tasks::update_patches_and_refuses_empty(&make);
            }
            #[test]
            fn update_replaces_the_tags() {
                c::tasks::update_replaces_the_tags(&make);
            }
            #[test]
            fn deps_are_edited_and_refuse_cycles() {
                c::tasks::deps_are_edited_and_refuse_cycles(&make);
            }
            #[test]
            fn claim_then_done_unblocks() {
                c::tasks::claim_then_done_unblocks(&make);
            }
            #[test]
            fn unclaim_refuses_a_non_owner() {
                c::tasks::unclaim_refuses_a_non_owner(&make);
            }
            #[test]
            fn release_reopens() {
                c::tasks::release_reopens(&make);
            }
            #[test]
            fn release_clears_a_sent_mark() {
                c::tasks::release_clears_a_sent_mark(&make);
            }
            #[test]
            fn delete_refuses_a_depended_on_task() {
                c::tasks::delete_refuses_a_depended_on_task(&make);
            }
            #[test]
            fn dispatch_without_a_server_queues() {
                c::tasks::dispatch_without_a_server_queues(&make);
            }
            #[test]
            fn dispatch_refuses_blocked_assigned_or_unknown() {
                c::tasks::dispatch_refuses_blocked_assigned_or_unknown(&make);
            }
            #[test]
            fn dispatch_honours_the_pool() {
                c::tasks::dispatch_honours_the_pool(&make);
            }
            #[test]
            fn backlog_and_reopen() {
                c::tasks::backlog_and_reopen(&make);
            }
            #[test]
            fn ready_parks_a_task_and_dispatch_resumes_it() {
                c::tasks::ready_parks_a_task_and_dispatch_resumes_it(&make);
            }
            #[test]
            fn mark_done_then_reopen() {
                c::tasks::mark_done_then_reopen(&make);
            }
            #[test]
            fn mark_merged_done_refuses_a_task_without_a_pr() {
                c::tasks::mark_merged_done_refuses_a_task_without_a_pr(&make);
            }
            #[test]
            fn no_active_project_has_an_empty_board() {
                c::tasks::no_active_project_has_an_empty_board(&make);
            }
            #[test]
            fn an_outside_task_write_tells_tasks_changed() {
                c::tasks::an_outside_task_write_tells_tasks_changed(&make);
            }
            #[test]
            fn a_refused_claim_is_invalid_not_a_conflict() {
                c::tasks::a_refused_claim_is_invalid_not_a_conflict(&make);
            }
            #[test]
            fn a_refused_release_is_invalid() {
                c::tasks::a_refused_release_is_invalid(&make);
            }
            #[test]
            fn a_refused_done_is_invalid() {
                c::tasks::a_refused_done_is_invalid(&make);
            }
        }
    };
}
