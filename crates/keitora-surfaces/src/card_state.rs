//! The board's lane rules as pure functions over the seam's types, so the board shows
//! exactly what the backend's lane pump will do. They mirror `keitora_tasks::dispatch`
//! (`lane_queue`, `lane_hold`, `pending_reason`), which the backend runs on the store's own
//! rows; a test here pins the two to the same answers and words.
//!
//! A worktree lane is the queue: its front *pending* card (open, assigned there, not yet
//! sent, not blocked; highest priority first, then lowest id) is typed into the lane's
//! session only when the lane is free (live and idle, nothing active, no sent card waiting
//! for its claim). A card in review stays on its lane but doesn't hold it: its agent is
//! done. Every card shows one [`CardState`] ([`card_states`]).

use std::collections::{HashMap, HashSet};

use crate::tasks::{DispatchFailure, Reservation, TaskStatus, TaskWithDeps};
use crate::types::SessionState;

/// What holds a lane back from a send. A lane with none is free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneHold {
    /// No live session: dispatch never starts one.
    Offline,
    /// The lane's agent has an active (claimed) task. Its session may be idle between
    /// workflow stages; typing a new task in would break into that work.
    Working(i64),
    /// A card was sent and the agent has not claimed it yet.
    AwaitingClaim(i64),
    /// The session is `busy` or `waiting`.
    Busy(SessionState),
}

impl LaneHold {
    /// A short reason, e.g. "@alpha is busy".
    pub fn describe(&self, worktree: &str) -> String {
        match self {
            LaneHold::Offline => format!("@{worktree} is offline"),
            LaneHold::Working(id) => format!("@{worktree} is working on #{id}"),
            LaneHold::AwaitingClaim(id) => {
                format!("@{worktree} was sent #{id} and has not claimed it yet")
            }
            LaneHold::Busy(state) => format!("@{worktree} is {}", state.as_str()),
        }
    }
}

/// The one state a card shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardState {
    /// Open and on no lane.
    Open,
    /// In the backlog: hidden unless the backlog is shown; never dispatched.
    Backlog,
    /// Assigned to a lane and not sent yet: `reason` says what it waits on; `failure` is
    /// the reason its last send failed, while that still stands.
    Pending {
        worktree: String,
        reason: String,
        failure: Option<String>,
    },
    /// Typed into its lane's session, waiting for the agent's claim.
    Sent { worktree: String },
    /// Claimed: an agent works on it.
    Active { worktree: Option<String> },
    /// Its agent finished: it waits on a human to review it and mark it done. It keeps its
    /// lane without holding it.
    Review { worktree: Option<String> },
    /// Paused in the Ready column on a next step: `from` is the worktree it left (dispatching
    /// it again resumes there), `pending` what it waits on.
    Ready {
        from: Option<String>,
        pending: Option<String>,
    },
    /// Waits on unfinished tasks.
    Blocked { by: Vec<i64> },
    /// Done or cancelled.
    Done,
}

/// The ids of the cards sent and not yet claimed, from the snapshot's reservations.
pub fn sent_ids(reservations: &[Reservation]) -> HashSet<i64> {
    reservations.iter().map(|r| r.task_id).collect()
}

/// The lane's pending card ids in send order: open cards assigned to `worktree`, not in
/// `sent` and not blocked, highest priority first, then lowest id.
pub fn lane_queue(tasks: &[TaskWithDeps], worktree: &str, sent: &HashSet<i64>) -> Vec<i64> {
    let mut q: Vec<&TaskWithDeps> = tasks
        .iter()
        .filter(|t| {
            t.task.status == TaskStatus::Open
                && t.task.assigned_to.as_deref() == Some(worktree)
                && !sent.contains(&t.task.id)
                && !t.is_blocked()
        })
        .collect();
    q.sort_by_key(|t| (t.task.priority.rank(), t.task.id));
    q.into_iter().map(|t| t.task.id).collect()
}

/// What holds `worktree`'s lane, whose session is in `state` (`None`: no session), or
/// `None` when it is free. Offline first, then an active task, then a sent card waiting
/// for its claim, then a non-idle session.
pub fn lane_hold(
    tasks: &[TaskWithDeps],
    worktree: &str,
    state: Option<SessionState>,
    sent: &HashSet<i64>,
) -> Option<LaneHold> {
    let state = match state {
        None | Some(SessionState::Offline) => return Some(LaneHold::Offline),
        Some(s) => s,
    };
    let mut here = tasks
        .iter()
        .filter(|t| t.task.assigned_to.as_deref() == Some(worktree));
    if let Some(t) = here.clone().find(|t| t.task.status == TaskStatus::Active) {
        return Some(LaneHold::Working(t.task.id));
    }
    if let Some(t) = here.find(|t| t.task.status == TaskStatus::Open && sent.contains(&t.task.id)) {
        return Some(LaneHold::AwaitingClaim(t.task.id));
    }
    if state != SessionState::Idle {
        return Some(LaneHold::Busy(state));
    }
    None
}

/// The reason shown for a pending card on `worktree`: what holds the lane (if anything)
/// and how many pending cards are ahead of it.
pub fn pending_reason(worktree: &str, hold: Option<&LaneHold>, ahead: usize) -> String {
    let behind = match ahead {
        0 => String::new(),
        1 => "behind 1 card".to_string(),
        n => format!("behind {n} cards"),
    };
    match (hold, behind.is_empty()) {
        (Some(h), true) => format!("pending: {}", h.describe(worktree)),
        (Some(h), false) => format!("pending: {}, {behind}", h.describe(worktree)),
        (None, false) => format!("pending: {behind} on @{worktree}"),
        (None, true) => format!("pending: next on @{worktree}"),
    }
}

/// The reason shown for a card left on a lane outside the dispatch pool: it is never sent.
pub fn out_of_pool_reason(worktree: &str) -> String {
    format!("pending: @{worktree} is not in the dispatch pool; move or release it")
}

/// Every card's state, keyed by task id. `worktrees` are the board's lanes; `sessions`
/// their session states (a lane missing there is offline); `failures` the standing failed
/// sends from the snapshot; `pool` the dispatch pool (`None`: no limit), since a card left
/// on a lane outside it is never sent.
pub fn card_states(
    tasks: &[TaskWithDeps],
    backlog: &[TaskWithDeps],
    worktrees: &[String],
    sessions: &HashMap<String, SessionState>,
    reservations: &[Reservation],
    failures: &[DispatchFailure],
    pool: Option<&[String]>,
) -> HashMap<i64, CardState> {
    let sent = sent_ids(reservations);
    let lanes: HashSet<&str> = worktrees.iter().map(String::as_str).collect();
    let mut out = HashMap::new();
    let mut holds: HashMap<&str, Option<LaneHold>> = HashMap::new();
    let mut queues: HashMap<&str, Vec<i64>> = HashMap::new();
    for wt in worktrees {
        let state = sessions.get(wt).copied();
        holds.insert(wt, lane_hold(tasks, wt, state, &sent));
        queues.insert(wt, lane_queue(tasks, wt, &sent));
    }
    let failure_for: HashMap<(i64, &str), &str> = failures
        .iter()
        .map(|f| ((f.task_id, f.worktree.as_str()), f.reason.as_str()))
        .collect();
    for t in backlog {
        out.insert(t.task.id, CardState::Backlog);
    }
    for t in tasks {
        let state = match t.task.status {
            TaskStatus::Done | TaskStatus::Cancelled => CardState::Done,
            TaskStatus::Backlog => CardState::Backlog,
            TaskStatus::Active => CardState::Active {
                worktree: t.task.assigned_to.clone(),
            },
            TaskStatus::Review => CardState::Review {
                worktree: t.task.assigned_to.clone(),
            },
            TaskStatus::Ready => CardState::Ready {
                from: t.task.last_worktree.clone(),
                pending: t.task.pending.clone(),
            },
            TaskStatus::Open if t.is_blocked() => CardState::Blocked {
                by: t.blocked_by.clone(),
            },
            TaskStatus::Open => match t.task.assigned_to.as_deref() {
                Some(wt) if lanes.contains(wt) => {
                    if sent.contains(&t.task.id) {
                        CardState::Sent {
                            worktree: wt.to_string(),
                        }
                    } else {
                        let queue = queues.get(wt).map(Vec::as_slice).unwrap_or(&[]);
                        let ahead = queue
                            .iter()
                            .position(|&id| id == t.task.id)
                            .unwrap_or(queue.len());
                        let hold = holds.get(wt).and_then(Option::as_ref);
                        let out_of_pool = pool.is_some_and(|p| !p.iter().any(|w| w == wt));
                        CardState::Pending {
                            worktree: wt.to_string(),
                            reason: if out_of_pool {
                                out_of_pool_reason(wt)
                            } else {
                                pending_reason(wt, hold, ahead)
                            },
                            failure: failure_for.get(&(t.task.id, wt)).map(|r| r.to_string()),
                        }
                    }
                }
                _ => CardState::Open,
            },
        };
        out.insert(t.task.id, state);
    }
    out
}

/// Whether dropping `card` on `worktree` would send it now: the lane is free and no other
/// pending card is ahead of it.
pub fn would_send_now(
    card: &TaskWithDeps,
    worktree: &str,
    tasks: &[TaskWithDeps],
    sessions: &HashMap<String, SessionState>,
    sent: &HashSet<i64>,
) -> bool {
    if lane_hold(tasks, worktree, sessions.get(worktree).copied(), sent).is_some() {
        return false;
    }
    // The queue with this card placed on the lane.
    let mut placed: Vec<TaskWithDeps> = tasks.to_vec();
    match placed.iter_mut().find(|t| t.task.id == card.task.id) {
        Some(t) => {
            t.task.assigned_to = Some(worktree.to_string());
            t.task.status = TaskStatus::Open;
        }
        None => {
            let mut c = card.clone();
            c.task.assigned_to = Some(worktree.to_string());
            c.task.status = TaskStatus::Open;
            placed.push(c);
        }
    }
    lane_queue(&placed, worktree, sent).first() == Some(&card.task.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{Priority, Task};

    fn task(
        id: i64,
        status: TaskStatus,
        assigned_to: Option<&str>,
        priority: Priority,
        blocked_by: Vec<i64>,
    ) -> TaskWithDeps {
        let mut t = Task::new(id, &format!("Task {id}"), status);
        t.assigned_to = assigned_to.map(str::to_string);
        t.priority = priority;
        TaskWithDeps {
            task: t,
            blocked_by,
            blocks: vec![],
        }
    }

    fn open(id: i64, wt: Option<&str>) -> TaskWithDeps {
        task(id, TaskStatus::Open, wt, Priority::Normal, vec![])
    }

    fn sessions(states: &[(&str, SessionState)]) -> HashMap<String, SessionState> {
        states.iter().map(|(w, s)| (w.to_string(), *s)).collect()
    }

    #[test]
    fn lane_queue_orders_by_priority_then_id_skipping_sent_blocked_and_others() {
        let tasks = vec![
            task(1, TaskStatus::Open, Some("a"), Priority::Urgent, vec![9]), // blocked
            open(7, Some("a")),
            open(3, Some("a")),
            task(9, TaskStatus::Open, Some("a"), Priority::High, vec![]),
            task(4, TaskStatus::Open, Some("a"), Priority::Urgent, vec![]), // sent
            task(5, TaskStatus::Open, Some("b"), Priority::Urgent, vec![]),
            task(6, TaskStatus::Active, Some("a"), Priority::Urgent, vec![]),
        ];
        assert_eq!(lane_queue(&tasks, "a", &[4].into()), vec![9, 3, 7]);
    }

    #[test]
    fn lane_hold_checks_offline_then_active_then_sent_then_state() {
        let none = HashSet::new();
        assert_eq!(lane_hold(&[], "a", Some(SessionState::Idle), &none), None);
        assert_eq!(lane_hold(&[], "a", None, &none), Some(LaneHold::Offline));
        assert_eq!(
            lane_hold(&[], "a", Some(SessionState::Offline), &none),
            Some(LaneHold::Offline)
        );
        assert_eq!(
            lane_hold(&[], "a", Some(SessionState::Busy), &none),
            Some(LaneHold::Busy(SessionState::Busy))
        );
        let active = [task(
            6,
            TaskStatus::Active,
            Some("a"),
            Priority::Normal,
            vec![],
        )];
        assert_eq!(
            lane_hold(&active, "a", Some(SessionState::Idle), &none),
            Some(LaneHold::Working(6))
        );
        assert_eq!(
            lane_hold(
                &[open(3, Some("a"))],
                "a",
                Some(SessionState::Idle),
                &[3].into()
            ),
            Some(LaneHold::AwaitingClaim(3))
        );
    }

    #[test]
    fn pending_reason_matches_the_backend_wording() {
        let busy = LaneHold::Busy(SessionState::Busy);
        assert_eq!(pending_reason("a", Some(&busy), 0), "pending: @a is busy");
        assert_eq!(
            pending_reason("a", Some(&LaneHold::Offline), 2),
            "pending: @a is offline, behind 2 cards"
        );
        assert_eq!(pending_reason("a", None, 1), "pending: behind 1 card on @a");
        assert_eq!(pending_reason("a", None, 0), "pending: next on @a");
    }

    #[test]
    fn every_card_gets_exactly_one_state_with_pending_reasons_and_failures() {
        let tasks = vec![
            open(1, None),
            open(2, Some("a")), // front, lane busy
            open(3, Some("a")), // behind 1
            open(4, Some("b")), // sent
            task(5, TaskStatus::Active, Some("b"), Priority::Normal, vec![]),
            task(6, TaskStatus::Open, None, Priority::Normal, vec![1]),
            task(7, TaskStatus::Done, None, Priority::Normal, vec![]),
        ];
        let backlog = vec![task(8, TaskStatus::Backlog, None, Priority::Normal, vec![])];
        let states = card_states(
            &tasks,
            &backlog,
            &["a".to_string(), "b".to_string()],
            &sessions(&[("a", SessionState::Busy), ("b", SessionState::Idle)]),
            &[Reservation {
                task_id: 4,
                worktree: "b".into(),
            }],
            &[DispatchFailure {
                task_id: 3,
                worktree: "a".into(),
                reason: "could not send".into(),
                at: "t".into(),
            }],
            None,
        );
        assert_eq!(states[&1], CardState::Open);
        assert_eq!(
            states[&2],
            CardState::Pending {
                worktree: "a".into(),
                reason: "pending: @a is busy".into(),
                failure: None,
            }
        );
        assert_eq!(
            states[&3],
            CardState::Pending {
                worktree: "a".into(),
                reason: "pending: @a is busy, behind 1 card".into(),
                failure: Some("could not send".into()),
            }
        );
        assert_eq!(
            states[&4],
            CardState::Sent {
                worktree: "b".into()
            }
        );
        assert_eq!(
            states[&5],
            CardState::Active {
                worktree: Some("b".into())
            }
        );
        assert_eq!(states[&6], CardState::Blocked { by: vec![1] });
        assert_eq!(states[&7], CardState::Done);
        assert_eq!(states[&8], CardState::Backlog);
        assert_eq!(states.len(), 8);
    }

    /// A card in review shows as review on its worktree and sits on the lane without
    /// holding it: the next card there is up next, not held behind it.
    #[test]
    fn a_card_in_review_keeps_its_lane_without_holding_it() {
        let tasks = vec![
            task(6, TaskStatus::Review, Some("a"), Priority::Normal, vec![]),
            open(7, Some("a")),
        ];
        let none = HashSet::new();
        assert_eq!(
            lane_hold(&tasks, "a", Some(SessionState::Idle), &none),
            None
        );
        assert_eq!(lane_queue(&tasks, "a", &none), vec![7]);
        let states = card_states(
            &tasks,
            &[],
            &["a".to_string()],
            &sessions(&[("a", SessionState::Idle)]),
            &[],
            &[],
            None,
        );
        assert_eq!(
            states[&6],
            CardState::Review {
                worktree: Some("a".into())
            }
        );
        assert_eq!(
            states[&7],
            CardState::Pending {
                worktree: "a".into(),
                reason: "pending: next on @a".into(),
                failure: None,
            }
        );
    }

    /// A Ready card shows the worktree it came from and what it waits on, even when
    /// something blocks it.
    #[test]
    fn a_ready_card_shows_where_it_came_from_and_what_it_waits_on() {
        let mut t = task(8, TaskStatus::Ready, None, Priority::Normal, vec![2]);
        t.task.last_worktree = Some("a".into());
        t.task.pending = Some("merge".into());
        let states = card_states(
            &[t],
            &[],
            &["a".to_string()],
            &sessions(&[("a", SessionState::Idle)]),
            &[],
            &[],
            None,
        );
        assert_eq!(
            states[&8],
            CardState::Ready {
                from: Some("a".into()),
                pending: Some("merge".into()),
            }
        );
    }

    #[test]
    fn a_card_on_a_lane_outside_the_pool_says_it_is_never_sent() {
        let pool = ["a".to_string()];
        let states = card_states(
            &[open(2, Some("main"))],
            &[],
            &["main".to_string()],
            &sessions(&[("main", SessionState::Idle)]),
            &[],
            &[],
            Some(&pool),
        );
        assert_eq!(
            states[&2],
            CardState::Pending {
                worktree: "main".into(),
                reason: "pending: @main is not in the dispatch pool; move or release it".into(),
                failure: None,
            }
        );
    }

    #[test]
    fn a_card_on_no_board_lane_reads_open() {
        let states = card_states(
            &[open(2, Some("gone"))],
            &[],
            &["a".to_string()],
            &HashMap::new(),
            &[],
            &[],
            None,
        );
        assert_eq!(states[&2], CardState::Open);
    }

    #[test]
    fn would_send_now_only_for_a_free_lane_where_the_card_is_the_front() {
        let s = sessions(&[("a", SessionState::Idle), ("b", SessionState::Busy)]);
        let none = HashSet::new();
        let card = open(5, None);
        assert!(would_send_now(
            &card,
            "a",
            std::slice::from_ref(&card),
            &s,
            &none
        ));
        assert!(!would_send_now(
            &card,
            "b",
            std::slice::from_ref(&card),
            &s,
            &none
        ));
        assert!(
            !would_send_now(&card, "c", std::slice::from_ref(&card), &s, &none),
            "offline"
        );
        // A card not on the board yet is placed for the check.
        assert!(would_send_now(&card, "a", &[], &s, &none));
        // A higher-priority card already pending on the lane goes first.
        let ahead = task(2, TaskStatus::Open, Some("a"), Priority::Urgent, vec![]);
        assert!(!would_send_now(
            &card,
            "a",
            &[card.clone(), ahead],
            &s,
            &none
        ));
        // An active task holds the idle lane.
        let working = task(9, TaskStatus::Active, Some("a"), Priority::Normal, vec![]);
        assert!(!would_send_now(
            &card,
            "a",
            &[card.clone(), working],
            &s,
            &none
        ));
    }

    /// The board's rules and the store's (`keitora_tasks::dispatch`) give the same queue,
    /// hold and words for the same rows.
    #[test]
    fn the_board_rules_agree_with_the_store_rules() {
        use keitora_tasks::dispatch as store;
        let rows = vec![
            task(1, TaskStatus::Open, Some("a"), Priority::Urgent, vec![9]),
            open(7, Some("a")),
            open(3, Some("a")),
            task(9, TaskStatus::Open, Some("a"), Priority::High, vec![]),
            task(4, TaskStatus::Open, Some("a"), Priority::Low, vec![]),
            task(6, TaskStatus::Active, Some("b"), Priority::Urgent, vec![]),
            open(8, Some("c")),
            task(10, TaskStatus::Review, Some("c"), Priority::Urgent, vec![]),
        ];
        let store_rows: Vec<keitora_tasks::TaskWithDeps> = rows
            .iter()
            .map(|t| serde_json::from_value(serde_json::to_value(t).unwrap()).unwrap())
            .collect();
        for sent in [HashSet::new(), HashSet::from([3, 8])] {
            for wt in ["a", "b", "c", "d"] {
                let ours = lane_queue(&rows, wt, &sent);
                let theirs: Vec<i64> = store::lane_queue(&store_rows, wt, &sent)
                    .iter()
                    .map(|t| t.task.id)
                    .collect();
                assert_eq!(ours, theirs, "queue of {wt}");
                for state in [
                    None,
                    Some(SessionState::Idle),
                    Some(SessionState::Busy),
                    Some(SessionState::Waiting),
                    Some(SessionState::Offline),
                ] {
                    let ours = lane_hold(&rows, wt, state, &sent);
                    let theirs = store::lane_hold(
                        &store_rows,
                        wt,
                        state.map_or("offline", SessionState::as_str),
                        &sent,
                    );
                    for ahead in [0, 1, 3] {
                        assert_eq!(
                            pending_reason(wt, ours.as_ref(), ahead),
                            store::pending_reason(wt, theirs.as_ref(), ahead),
                            "{wt} in {state:?}"
                        );
                    }
                }
            }
        }
    }
}
