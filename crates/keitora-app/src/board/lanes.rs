//! The board's lanes: `buildLanes` (`src/components/board/useBoardLanes.ts`) and the lane
//! header's `laneStatusText` (`LaneHeader.tsx`). What each card shows comes from
//! `keitora_surfaces::card_state`.

use std::collections::HashMap;

use keitora_surfaces::tasks::{TaskStatus, TaskWithDeps};
use keitora_surfaces::{SessionState, WorktreeSession};

/// The Open lane's key.
pub const OPEN_LANE: &str = "open";
/// The Done lane's key.
pub const DONE_LANE: &str = "done";
/// The Ready lane's key. Prefixed so it can't collide with a worktree's name.
pub const READY_LANE: &str = "@ready";

/// A side lane's key (Open, Ready or Done): any other key is a worktree row's.
pub fn is_side_lane(key: &str) -> bool {
    matches!(key, OPEN_LANE | READY_LANE | DONE_LANE)
}

/// Which kind of lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LaneKind {
    /// The Open lane: open or active tasks with no known assignee.
    Unassigned,
    /// Ready tasks: paused on a next step, out of their worktree's lane.
    Ready,
    Worktree,
    /// Done and cancelled tasks.
    Done,
}

/// One lane of the board.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    /// `open`, `done`, or the worktree's name.
    pub key: String,
    pub kind: LaneKind,
    pub label: String,
    pub tasks: Vec<TaskWithDeps>,
    /// The worktree's session row, when it has one.
    pub session: Option<WorktreeSession>,
    pub count: usize,
    /// A worktree lane with no tasks whose session is absent or offline.
    pub is_empty_offline: bool,
}

impl Lane {
    /// The lane's session state; a missing session reads as offline.
    pub fn state(&self) -> SessionState {
        self.session
            .as_ref()
            .map_or(SessionState::Offline, |s| s.state)
    }
}

/// Lanes from tasks, worktrees and sessions: Open, Ready, then each worktree in
/// `worktree_names` order (offline ones included), then Done.
///
/// - backlog → left out, unless `include_backlog` (the Open lane's backlog toggle): then
///   in the Open lane, after the open cards;
/// - done or cancelled → Done;
/// - ready → Ready (paused, waiting on its `pending` step);
/// - assigned to a known worktree → that worktree's lane (a card in review included: it
///   keeps its lane until a human marks it done), active tasks first, then review (the
///   sort is stable, so the rest keep their order);
/// - anything else → Open.
pub fn build_lanes(
    tasks: &[TaskWithDeps],
    worktree_names: &[String],
    sessions: &HashMap<String, WorktreeSession>,
    include_backlog: bool,
) -> Vec<Lane> {
    let mut unassigned = Vec::new();
    let mut ready = Vec::new();
    let mut backlog = Vec::new();
    let mut done = Vec::new();
    let mut by_wt: HashMap<&str, Vec<TaskWithDeps>> = worktree_names
        .iter()
        .map(|n| (n.as_str(), Vec::new()))
        .collect();

    for t in tasks {
        match t.status {
            TaskStatus::Done | TaskStatus::Cancelled => done.push(t.clone()),
            TaskStatus::Ready => ready.push(t.clone()),
            TaskStatus::Backlog => {
                if include_backlog {
                    backlog.push(t.clone());
                }
            }
            TaskStatus::Open | TaskStatus::Active | TaskStatus::Review => {
                match t.assigned_to.as_deref().and_then(|a| by_wt.get_mut(a)) {
                    Some(lane) => lane.push(t.clone()),
                    None => unassigned.push(t.clone()),
                }
            }
        }
    }

    unassigned.extend(backlog);
    let mut lanes = Vec::with_capacity(worktree_names.len() + 3);
    let count = unassigned.len();
    lanes.push(Lane {
        key: OPEN_LANE.to_string(),
        kind: LaneKind::Unassigned,
        label: "Open".to_string(),
        tasks: unassigned,
        session: None,
        count,
        is_empty_offline: false,
    });
    lanes.push(Lane {
        key: READY_LANE.to_string(),
        kind: LaneKind::Ready,
        label: "Ready".to_string(),
        count: ready.len(),
        tasks: ready,
        session: None,
        is_empty_offline: false,
    });
    for n in worktree_names {
        let mut wt_tasks = by_wt.remove(n.as_str()).unwrap_or_default();
        wt_tasks.sort_by_key(|t| lane_rank(t.status));
        let session = sessions.get(n).cloned();
        let offline = session
            .as_ref()
            .is_none_or(|s| s.state == SessionState::Offline);
        lanes.push(Lane {
            key: n.clone(),
            kind: LaneKind::Worktree,
            label: n.clone(),
            count: wt_tasks.len(),
            is_empty_offline: wt_tasks.is_empty() && offline,
            tasks: wt_tasks,
            session,
        });
    }
    let count = done.len();
    lanes.push(Lane {
        key: DONE_LANE.to_string(),
        kind: LaneKind::Done,
        label: "Done".to_string(),
        tasks: done,
        session: None,
        count,
        is_empty_offline: false,
    });
    lanes
}

/// A worktree lane's card order: the active card, then cards in review, then the rest.
fn lane_rank(status: TaskStatus) -> u8 {
    match status {
        TaskStatus::Active => 0,
        TaskStatus::Review => 1,
        _ => 2,
    }
}

/// A worktree lane's queue depth: its assigned, not-yet-claimed (pending or sent) cards.
fn queued_count(lane: &Lane) -> usize {
    lane.tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Open && t.assigned_to.as_deref() == Some(&lane.key))
        .count()
}

/// The lane header's plain-language status line.
pub fn lane_status_text(lane: &Lane) -> String {
    match lane.kind {
        LaneKind::Unassigned => return "unassigned · drag to a worktree".to_string(),
        LaneKind::Ready => return "paused · waiting on a next step".to_string(),
        LaneKind::Done => return "completed".to_string(),
        LaneKind::Worktree => {}
    }
    let q = queued_count(lane);
    match lane.state() {
        SessionState::Idle if q > 0 => format!("idle · {q} queued"),
        SessionState::Idle => "idle · ready".to_string(),
        SessionState::Busy if q > 0 => format!("busy · {q} queued"),
        SessionState::Busy => "busy".to_string(),
        SessionState::Waiting if q > 0 => format!("waiting · {q} queued"),
        SessionState::Waiting => "waiting".to_string(),
        SessionState::Offline if q > 0 => format!("offline · {q} pending"),
        SessionState::Offline => "offline".to_string(),
    }
}

/// A worktree row's status line: its lane status, or why it takes no tasks.
pub fn row_status_text(lane: &Lane, in_pool: bool) -> String {
    if in_pool {
        lane_status_text(lane)
    } else {
        "no dispatch".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::tasks::Task;

    fn task(id: i64, status: TaskStatus, assigned_to: Option<&str>) -> TaskWithDeps {
        let mut t = Task::new(id, &format!("Task {id}"), status);
        t.assigned_to = assigned_to.map(String::from);
        t.created_at = "2026-01-01 00:00:00".into();
        t.updated_at = "2026-01-01 00:00:00".into();
        TaskWithDeps::new(t)
    }

    fn session(worktree: &str, state: SessionState) -> WorktreeSession {
        let mut s = WorktreeSession::new("test-project", worktree, state);
        s.last_heartbeat = "2026-01-01 00:00:00".into();
        s
    }

    fn sessions(rows: &[(&str, SessionState)]) -> HashMap<String, WorktreeSession> {
        rows.iter()
            .map(|(w, st)| (w.to_string(), session(w, *st)))
            .collect()
    }

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    fn no_sessions() -> HashMap<String, WorktreeSession> {
        HashMap::new()
    }

    fn lane<'a>(lanes: &'a [Lane], key: &str) -> &'a Lane {
        lanes.iter().find(|l| l.key == key).unwrap()
    }

    fn kind(lanes: &[Lane], k: LaneKind) -> &Lane {
        lanes.iter().find(|l| l.kind == k).unwrap()
    }

    fn ids(l: &Lane) -> Vec<i64> {
        l.tasks.iter().map(|t| t.id).collect()
    }

    use SessionState::{Busy, Idle, Offline, Waiting};
    use TaskStatus::{Active, Backlog, Cancelled, Done, Open, Review};

    // ── buildLanes ───────────────────────────────────────────────────────────

    #[test]
    fn routes_an_assigned_task_to_its_worktree_lane() {
        let lanes = build_lanes(
            &[task(1, Open, Some("wt-a"))],
            &names(&["wt-a", "wt-b"]),
            &no_sessions(),
            false,
        );
        assert_eq!(ids(lane(&lanes, "wt-a")), [1]);
    }

    #[test]
    fn routes_a_task_assigned_to_an_unknown_worktree_to_open() {
        let lanes = build_lanes(
            &[task(1, Open, Some("wt-unknown"))],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(ids(kind(&lanes, LaneKind::Unassigned)), [1]);
        assert!(lane(&lanes, "wt-a").tasks.is_empty());
    }

    #[test]
    fn routes_an_unassigned_open_task_to_open() {
        let lanes = build_lanes(
            &[task(2, Open, None)],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(kind(&lanes, LaneKind::Unassigned).tasks.len(), 1);
    }

    #[test]
    fn leaves_backlog_tasks_out_of_every_lane() {
        let lanes = build_lanes(
            &[task(1, Backlog, None), task(2, Backlog, Some("wt-a"))],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert!(lanes.iter().all(|l| l.tasks.is_empty()));
    }

    #[test]
    fn routes_done_tasks_to_done() {
        let lanes = build_lanes(
            &[task(1, Done, None)],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(ids(kind(&lanes, LaneKind::Done)), [1]);
    }

    #[test]
    fn routes_cancelled_tasks_to_done() {
        let lanes = build_lanes(
            &[task(1, Cancelled, None)],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(kind(&lanes, LaneKind::Done).tasks.len(), 1);
    }

    #[test]
    fn orders_open_then_worktrees_in_input_order_then_done() {
        let lanes = build_lanes(&[], &names(&["wt-b", "wt-a"]), &no_sessions(), false);
        let keys: Vec<&str> = lanes.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["open", "@ready", "wt-b", "wt-a", "done"]);
    }

    #[test]
    fn keeps_worktree_input_order_with_tasks_present() {
        let lanes = build_lanes(
            &[task(1, Open, Some("wt-z")), task(2, Open, Some("wt-a"))],
            &names(&["wt-z", "wt-a"]),
            &no_sessions(),
            false,
        );
        let keys: Vec<&str> = lanes.iter().map(|l| l.key.as_str()).collect();
        let pos = |k: &str| keys.iter().position(|x| *x == k).unwrap();
        assert!(pos("wt-z") < pos("wt-a"));
    }

    #[test]
    fn empty_offline_without_a_session() {
        let lanes = build_lanes(&[], &names(&["wt-a"]), &no_sessions(), false);
        assert!(lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn empty_offline_with_an_offline_session() {
        let lanes = build_lanes(
            &[],
            &names(&["wt-a"]),
            &sessions(&[("wt-a", Offline)]),
            false,
        );
        assert!(lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn not_empty_offline_with_tasks_even_offline() {
        let lanes = build_lanes(
            &[task(1, Open, Some("wt-a"))],
            &names(&["wt-a"]),
            &sessions(&[("wt-a", Offline)]),
            false,
        );
        assert!(!lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn not_empty_offline_when_idle() {
        let lanes = build_lanes(&[], &names(&["wt-a"]), &sessions(&[("wt-a", Idle)]), false);
        assert!(!lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn not_empty_offline_when_busy() {
        let lanes = build_lanes(&[], &names(&["wt-a"]), &sessions(&[("wt-a", Busy)]), false);
        assert!(!lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn not_empty_offline_when_waiting() {
        let lanes = build_lanes(
            &[],
            &names(&["wt-a"]),
            &sessions(&[("wt-a", Waiting)]),
            false,
        );
        assert!(!lane(&lanes, "wt-a").is_empty_offline);
    }

    #[test]
    fn open_and_done_are_never_empty_offline() {
        let lanes = build_lanes(&[], &names(&["wt-a"]), &no_sessions(), false);
        assert!(!kind(&lanes, LaneKind::Unassigned).is_empty_offline);
        assert!(!kind(&lanes, LaneKind::Done).is_empty_offline);
    }

    #[test]
    fn attaches_the_session_to_its_worktree_lane() {
        let s = sessions(&[("wt-a", Idle)]);
        let lanes = build_lanes(&[], &names(&["wt-a"]), &s, false);
        assert_eq!(lane(&lanes, "wt-a").session.as_ref(), s.get("wt-a"));
    }

    #[test]
    fn leaves_the_session_empty_without_one() {
        let lanes = build_lanes(&[], &names(&["wt-a"]), &no_sessions(), false);
        assert!(lane(&lanes, "wt-a").session.is_none());
    }

    #[test]
    fn count_is_the_lanes_task_count() {
        let lanes = build_lanes(
            &[
                task(1, Open, Some("wt-a")),
                task(2, Open, Some("wt-a")),
                task(3, Open, None),
            ],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(lane(&lanes, "wt-a").count, 2);
        assert_eq!(kind(&lanes, LaneKind::Unassigned).count, 1);
    }

    #[test]
    fn active_tasks_lead_a_worktree_lane() {
        let lanes = build_lanes(
            &[
                task(1, Open, Some("wt-a")),
                task(2, Active, Some("wt-a")),
                task(3, Open, Some("wt-a")),
            ],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        let wt = lane(&lanes, "wt-a");
        assert_eq!(wt.tasks[0].id, 2);
        assert_eq!(wt.tasks[0].status, Active);
    }

    #[test]
    fn a_task_in_review_keeps_its_worktree_lane_after_the_active_one() {
        let lanes = build_lanes(
            &[
                task(3, Open, Some("wt-a")),
                task(2, Review, Some("wt-a")),
                task(1, Active, Some("wt-a")),
            ],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(ids(lane(&lanes, "wt-a")), [1, 2, 3]);
        assert!(lane(&lanes, DONE_LANE).tasks.is_empty());
        // Not queued: the lane header counts only its open cards.
        assert_eq!(
            lane_status_text(lane(&lanes, "wt-a")),
            "offline · 1 pending"
        );
    }

    #[test]
    fn non_active_tasks_keep_their_order() {
        let lanes = build_lanes(
            &[task(1, Open, Some("wt-a")), task(2, Open, Some("wt-a"))],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(ids(lane(&lanes, "wt-a")), [1, 2]);
    }

    #[test]
    fn a_lane_with_only_an_active_task() {
        let lanes = build_lanes(
            &[task(1, Active, Some("wt-a"))],
            &names(&["wt-a"]),
            &no_sessions(),
            false,
        );
        assert_eq!(lane(&lanes, "wt-a").tasks[0].id, 1);
    }

    // ── laneStatusText ───────────────────────────────────────────────────────

    fn mk_lane(
        key: &str,
        kind: LaneKind,
        state: Option<SessionState>,
        tasks: Vec<TaskWithDeps>,
    ) -> Lane {
        Lane {
            key: key.into(),
            kind,
            label: key.into(),
            count: tasks.len(),
            tasks,
            session: state.map(|s| WorktreeSession::new("p", key, s)),
            is_empty_offline: false,
        }
    }

    #[test]
    fn status_of_the_open_lane() {
        let l = mk_lane("open", LaneKind::Unassigned, None, vec![]);
        assert_eq!(lane_status_text(&l), "unassigned · drag to a worktree");
    }

    #[test]
    fn status_of_the_ready_lane() {
        let l = mk_lane(READY_LANE, LaneKind::Ready, None, vec![]);
        assert_eq!(lane_status_text(&l), "paused · waiting on a next step");
    }

    #[test]
    fn puts_ready_tasks_in_the_ready_lane_after_open() {
        let mut paused = task(1, TaskStatus::Ready, None);
        paused.task.last_worktree = Some("wt-a".into());
        let tasks = vec![
            paused,
            task(2, TaskStatus::Open, None),
            task(3, TaskStatus::Active, Some("wt-a")),
        ];
        let lanes = build_lanes(&tasks, &names(&["wt-a"]), &no_sessions(), false);
        let kinds: Vec<LaneKind> = lanes.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            [
                LaneKind::Unassigned,
                LaneKind::Ready,
                LaneKind::Worktree,
                LaneKind::Done
            ]
        );
        assert_eq!(ids(lane(&lanes, READY_LANE)), [1]);
        assert_eq!(ids(lane(&lanes, OPEN_LANE)), [2]);
        assert_eq!(ids(lane(&lanes, "wt-a")), [3]);
        assert!(is_side_lane(READY_LANE) && !is_side_lane("wt-a"));
    }

    #[test]
    fn status_of_the_done_lane() {
        let l = mk_lane("done", LaneKind::Done, None, vec![]);
        assert_eq!(lane_status_text(&l), "completed");
    }

    #[test]
    fn status_of_an_idle_worktree() {
        let l = mk_lane("test", LaneKind::Worktree, Some(Idle), vec![]);
        assert_eq!(lane_status_text(&l), "idle · ready");
    }

    #[test]
    fn status_of_a_busy_worktree_with_no_queue() {
        let l = mk_lane("test", LaneKind::Worktree, Some(Busy), vec![]);
        assert_eq!(lane_status_text(&l), "busy");
    }

    #[test]
    fn status_of_a_busy_worktree_with_a_queue() {
        let l = mk_lane(
            "mywt",
            LaneKind::Worktree,
            Some(Busy),
            vec![
                task(1, Open, Some("mywt")),
                task(2, Open, Some("mywt")),
                // Active: not queued.
                task(3, Active, Some("mywt")),
            ],
        );
        assert_eq!(lane_status_text(&l), "busy · 2 queued");
    }

    #[test]
    fn status_of_a_waiting_worktree_with_a_queue() {
        let l = mk_lane(
            "mywt",
            LaneKind::Worktree,
            Some(Waiting),
            vec![task(1, Open, Some("mywt"))],
        );
        assert_eq!(lane_status_text(&l), "waiting · 1 queued");
    }

    #[test]
    fn status_without_a_session_is_offline() {
        let l = mk_lane("test", LaneKind::Worktree, None, vec![]);
        assert_eq!(lane_status_text(&l), "offline");
    }

    #[test]
    fn status_of_an_offline_session() {
        let l = mk_lane("test", LaneKind::Worktree, Some(Offline), vec![]);
        assert_eq!(lane_status_text(&l), "offline");
    }

    #[test]
    fn status_of_an_idle_or_offline_worktree_with_a_queue() {
        let q = vec![task(1, Open, Some("mywt"))];
        let l = mk_lane("mywt", LaneKind::Worktree, Some(Idle), q.clone());
        assert_eq!(lane_status_text(&l), "idle · 1 queued");
        let l = mk_lane("mywt", LaneKind::Worktree, None, q);
        assert_eq!(lane_status_text(&l), "offline · 1 pending");
    }

    #[test]
    fn a_row_outside_the_pool_says_so() {
        let l = mk_lane("main", LaneKind::Worktree, Some(Idle), vec![]);
        assert_eq!(row_status_text(&l, true), "idle · ready");
        assert_eq!(row_status_text(&l, false), "no dispatch");
    }

    #[test]
    fn shows_backlog_tasks_in_the_open_lane_after_open_ones_when_asked() {
        let tasks = [task(1, Backlog, None), task(2, Open, None)];
        let lanes = build_lanes(&tasks, &names(&["wt-a"]), &no_sessions(), true);
        assert_eq!(ids(kind(&lanes, LaneKind::Unassigned)), [2, 1]);
        assert!(lane(&lanes, "wt-a").tasks.is_empty());
    }
}
