//! What dropping or dispatching a card does: `classifyDispatch`
//! (`src/lib/useDispatchActions.ts`), `judgeLane` (`src/lib/useDispatchTargets.ts`), the
//! lane styling for a decision (`decisionClasses` in `board/cardHelpers.ts`), and the
//! "Dispatch to…" menu (`src/components/DispatchMenu.tsx`).
//!
//! A worktree lane is that worktree's queue. A drop on a pool lane assigns the card at
//! once; it is sent now only when the lane is free and the card would be its front
//! (`would_send_now`), else it waits there as pending. A refused drop carries the reason
//! the board toasts, so nothing snaps back silently.

use std::collections::{HashMap, HashSet};

use crate::board::lanes::{OPEN_LANE, READY_LANE};
use keitora_surfaces::card_state::{would_send_now, CardState as Shown};
use keitora_surfaces::tasks::{
    DispatchOutcome, Pending, TaskStatus, TaskWithDeps, ALREADY_DISPATCHED,
};
use keitora_surfaces::SessionState;

// ── classifyDispatch ─────────────────────────────────────────────────────────

/// The prefix of a failed send's reason (`failed_send_reason`).
pub const FAILED_SEND_PREFIX: &str = "could not send";

/// What a `dispatch_apply` outcome means for the board; each says so in a toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchEffect {
    /// A fresh send: the board may fly the card in on `worktree`.
    Injected { worktree: String, toast: String },
    /// Assigned, waiting on its lane.
    Pending { toast: String },
    /// Assigned, but the send failed: it stays pending.
    Failed { toast: String },
    /// Already sent there: nothing was typed.
    Noop { toast: String },
}

/// The reason without its `pending: ` lead.
pub fn bare_reason(reason: &str) -> &str {
    reason.strip_prefix("pending: ").unwrap_or(reason)
}

/// What `outcome` means for task `task_id` asked of `requested` (`""`: an auto-pick,
/// whose lane the outcome names).
pub fn classify_dispatch(
    outcome: &DispatchOutcome,
    task_id: i64,
    requested: &str,
) -> DispatchEffect {
    let wt = outcome
        .worktree
        .clone()
        .unwrap_or_else(|| requested.to_string());
    let reason = outcome.reason.as_deref();
    if outcome.dispatched {
        return if reason == Some(ALREADY_DISPATCHED) {
            DispatchEffect::Noop {
                toast: format!("#{task_id} was already sent to @{wt}"),
            }
        } else {
            DispatchEffect::Injected {
                toast: format!("Sent #{task_id} to @{wt}"),
                worktree: wt,
            }
        };
    }
    match reason {
        Some(r) if r.starts_with(FAILED_SEND_PREFIX) => DispatchEffect::Failed {
            toast: format!("Send failed: #{task_id} → @{wt} — {r}"),
        },
        Some(r) => DispatchEffect::Pending {
            toast: format!(
                "Assigned #{task_id} to @{wt} (pending — {})",
                bare_reason(r)
            ),
        },
        None => DispatchEffect::Pending {
            toast: format!("Assigned #{task_id} to @{wt} (pending)"),
        },
    }
}

// ── judgeLane ────────────────────────────────────────────────────────────────

/// What landing a card on a lane does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Decision {
    /// A free lane with the card at its front: sent now.
    Dispatch,
    /// Any other pool lane: assigned there, pending.
    Queue,
    /// The Open lane, for an assigned or Ready card.
    Release,
    /// The Ready lane: the card pauses there, remembering its worktree.
    Ready,
    /// Refused; the card snaps back.
    Invalid,
}

impl Decision {
    /// The lane header's chip while a card is dragged.
    pub fn chip_label(self) -> &'static str {
        match self {
            Decision::Dispatch => "Dispatch ↵",
            Decision::Queue => "Pending",
            Decision::Release => "Release",
            Decision::Ready => "Ready",
            Decision::Invalid => "—",
        }
    }

    /// Dispatch or queue: the drop calls `dispatch_apply`.
    pub fn applies_dispatch(self) -> bool {
        matches!(self, Decision::Dispatch | Decision::Queue)
    }
}

/// What the lane rules read besides the card: the sessions' states (a lane missing is
/// offline), every board task, and the ids of cards sent and not yet claimed.
#[derive(Clone, Copy, Debug)]
pub struct LaneCtx<'a> {
    pub states: &'a HashMap<String, SessionState>,
    pub tasks: &'a [TaskWithDeps],
    pub sent: &'a HashSet<i64>,
}

/// A drop's decision, and for a refused one why (`None`: a drop back where it was).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judgement {
    pub decision: Decision,
    pub reason: Option<String>,
}

impl Judgement {
    fn invalid(reason: Option<String>) -> Self {
        Judgement {
            decision: Decision::Invalid,
            reason,
        }
    }
}

/// Judge a drop of `card` on lane `lane_key` (`is_worktree` for a worktree row, in the
/// dispatch pool or not; otherwise only the Open and Ready lanes are targets).
pub fn judge_lane(
    card: &TaskWithDeps,
    lane_key: &str,
    is_worktree: bool,
    in_pool: bool,
    ctx: &LaneCtx,
) -> Judgement {
    let id = card.id;
    if card.status.is_terminal() {
        return Judgement::invalid(Some(format!("#{id} is {}", card.status.as_str())));
    }
    if lane_key == READY_LANE {
        // Ready pauses any live card out of the backlog, remembering its worktree.
        return match card.status {
            TaskStatus::Ready => Judgement::invalid(None),
            TaskStatus::Backlog => {
                Judgement::invalid(Some(format!("#{id} is in the backlog; reopen it first")))
            }
            _ => Judgement {
                decision: Decision::Ready,
                reason: None,
            },
        };
    }
    if !is_worktree {
        // Done is never a target. Open releases an assigned or Ready card; a card in
        // review goes to Ready or gets marked done, not back to Open.
        if lane_key == OPEN_LANE && card.status == TaskStatus::Review {
            return Judgement::invalid(Some(format!(
                "#{id} is in review; move it to Ready or mark it done"
            )));
        }
        let releasable = card.assigned_to.is_some() || card.status == TaskStatus::Ready;
        return if lane_key == OPEN_LANE && releasable {
            Judgement {
                decision: Decision::Release,
                reason: None,
            }
        } else {
            Judgement::invalid(None)
        };
    }
    if card.status == TaskStatus::Backlog {
        return Judgement::invalid(Some(format!("#{id} is in the backlog; reopen it first")));
    }
    if !in_pool {
        return Judgement::invalid(Some(format!(
            "@{lane_key} is not in the dispatch pool, so it takes no tasks"
        )));
    }
    if card.is_blocked() {
        let by: Vec<String> = card.blocked_by.iter().map(|b| format!("#{b}")).collect();
        return Judgement::invalid(Some(format!("#{id} is blocked by {}", by.join(", "))));
    }
    let here = card.assigned_to.as_deref() == Some(lane_key);
    if card.status == TaskStatus::Review {
        return Judgement::invalid(Some(format!(
            "#{id} is in review on @{}; mark it done once reviewed",
            card.assigned_to.as_deref().unwrap_or("someone")
        )));
    }
    if card.status == TaskStatus::Active {
        return Judgement::invalid(Some(if here {
            format!("#{id} is already active on @{lane_key}")
        } else {
            format!(
                "#{id} is active on @{}; release it first",
                card.assigned_to.as_deref().unwrap_or("someone")
            )
        }));
    }
    if let Some(on) = card
        .assigned_to
        .as_deref()
        .filter(|_| ctx.sent.contains(&id))
    {
        return Judgement::invalid(Some(if here {
            format!("#{id} was already sent to @{lane_key}; waiting for its claim")
        } else {
            format!("#{id} was already sent to @{on}; release it first")
        }));
    }
    // Open or pending (here: a retry; elsewhere: a move). Sent now only if the lane is
    // free and the card would be its front; otherwise it waits there as pending.
    let now = would_send_now(card, lane_key, ctx.tasks, ctx.states, ctx.sent);
    Judgement {
        decision: if now {
            Decision::Dispatch
        } else {
            Decision::Queue
        },
        reason: None,
    }
}

/// The decision alone.
pub fn decide_lane(
    card: &TaskWithDeps,
    lane_key: &str,
    is_worktree: bool,
    in_pool: bool,
    ctx: &LaneCtx,
) -> Decision {
    judge_lane(card, lane_key, is_worktree, in_pool, ctx).decision
}

// ── decisionClasses ──────────────────────────────────────────────────────────

/// A lane body's border while a card is dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DecisionBorder {
    /// No visible border.
    None,
    /// The accent, at this alpha.
    Accent(f32),
    /// The neutral line colour.
    Line,
}

/// A lane body's fill while a card is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionFill {
    None,
    /// The accent at 18% (a dispatch target under the pointer).
    AccentStrong,
    /// The accent's dim tint (`bg-accent-dim`).
    AccentDim,
    /// The raised background (`bg-bg-2`).
    Raised,
}

/// How a lane body looks for its live drop decision: solid accent means act now,
/// dashed means defer; release is neutral and invalid fades a little.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecisionStyle {
    pub border: DecisionBorder,
    pub dashed: bool,
    pub fill: DecisionFill,
    pub opacity: f32,
}

impl DecisionStyle {
    const PLAIN: DecisionStyle = DecisionStyle {
        border: DecisionBorder::None,
        dashed: false,
        fill: DecisionFill::None,
        opacity: 1.0,
    };
}

/// The style for `decision` (`None`: no drag in flight), with `is_over` when the pointer
/// is on this lane.
pub fn decision_style(decision: Option<Decision>, is_over: bool) -> DecisionStyle {
    let plain = DecisionStyle::PLAIN;
    match (decision, is_over) {
        (Some(Decision::Dispatch), true) => DecisionStyle {
            border: DecisionBorder::Accent(1.0),
            fill: DecisionFill::AccentStrong,
            ..plain
        },
        (Some(Decision::Dispatch), false) => DecisionStyle {
            border: DecisionBorder::Accent(0.6),
            fill: DecisionFill::AccentDim,
            ..plain
        },
        (Some(Decision::Queue), over) => DecisionStyle {
            border: DecisionBorder::Accent(if over { 0.6 } else { 0.35 }),
            dashed: true,
            fill: DecisionFill::Raised,
            ..plain
        },
        (Some(Decision::Release | Decision::Ready), over) => DecisionStyle {
            border: DecisionBorder::Line,
            dashed: true,
            fill: if over {
                DecisionFill::Raised
            } else {
                DecisionFill::None
            },
            ..plain
        },
        (Some(Decision::Invalid), _) => DecisionStyle {
            opacity: 0.9,
            ..plain
        },
        (None, _) => plain,
    }
}

// ── DispatchMenu ─────────────────────────────────────────────────────────────

/// A target's group in the menu: separators fall between groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MenuTier {
    Idle,
    /// Busy or waiting.
    Engaged,
    Offline,
}

impl MenuTier {
    pub fn of(state: SessionState) -> MenuTier {
        match state {
            SessionState::Idle => MenuTier::Idle,
            SessionState::Busy | SessionState::Waiting => MenuTier::Engaged,
            SessionState::Offline => MenuTier::Offline,
        }
    }
}

/// The menu's `STATE_ORDER`: idle, busy, waiting, offline.
fn state_order(state: SessionState) -> u8 {
    match state {
        SessionState::Idle => 0,
        SessionState::Busy => 1,
        SessionState::Waiting => 2,
        SessionState::Offline => 3,
    }
}

/// One pool worktree in the "Dispatch to…" menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuTarget {
    pub worktree: String,
    pub state: SessionState,
    pub tier: MenuTier,
    /// `→ retry` (its own lane), `→ send now`, or `→ pending (busy)`.
    pub verb: String,
    /// A target that sends now is drawn in the accent.
    pub accent: bool,
    /// A separator goes above this target (after the Dispatch entry, or a new tier).
    pub separator_before: bool,
}

/// The backlog entry a card's menu offers, or a finished card's Reopen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BacklogItem {
    /// "Move to backlog" (an open or pending card).
    Move,
    /// "Reopen from backlog".
    Reopen,
    /// "Reopen": a done or cancelled card back to open, unassigned.
    ReopenFinished,
}

impl BacklogItem {
    pub fn label(self) -> &'static str {
        match self {
            BacklogItem::Move => BACKLOG_ITEM,
            BacklogItem::Reopen => REOPEN_ITEM,
            BacklogItem::ReopenFinished => REOPEN_FINISHED_ITEM,
        }
    }

    /// The key that does the same on the selected card (`b`), if any.
    pub fn key_hint(self) -> Option<&'static str> {
        match self {
            BacklogItem::Move | BacklogItem::Reopen => Some("b"),
            BacklogItem::ReopenFinished => None,
        }
    }
}

/// The "Dispatch to…" menu for one card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchMenuModel {
    /// The card is blocked: the menu says "Blocked — resolve deps first".
    pub blocked: bool,
    /// The card could be dispatched but no worktree is in the pool: the menu says so.
    pub empty_pool: bool,
    /// "Dispatch" (auto-pick) leads the entries; `d` in the open menu picks it, so `d, d`
    /// dispatches.
    pub auto: bool,
    /// The pool worktrees a drop of the card is not refused on (its own lane included: a
    /// retry), idle first, then busy, waiting and offline; the sort is stable, so ties
    /// keep the worktree order.
    pub targets: Vec<MenuTarget>,
    /// "Release to Open" is offered.
    pub release: bool,
    /// "Move to Ready" is offered (a live card not already there).
    pub ready: bool,
    /// A Ready card: what it waits on now, listed with every value to pick another.
    pub pending: Option<Option<Pending>>,
    /// "Move to backlog", "Reopen from backlog", or a finished card's "Reopen".
    pub backlog: Option<BacklogItem>,
    /// A done or cancelled card: the menu offers only Reopen, under no label.
    pub finished: bool,
}

impl DispatchMenuModel {
    /// A separator goes above Release, Move to Ready and the backlog entry (not when they
    /// lead a finished card's menu).
    pub fn tail_separator(&self) -> bool {
        !self.finished && (self.release || self.ready || self.backlog.is_some())
    }

    /// The entry a bare letter picks while the menu is open (`menuShortcut`): `d` the
    /// auto-pick Dispatch, `b` Move to backlog / Reopen from backlog, so `d, d` and `d, b`
    /// work as two-key chords. None when the key is no shortcut or its entry is not on
    /// offer (a finished card's Reopen has no key).
    pub fn shortcut(&self, key: &str) -> Option<MenuShortcut> {
        match key {
            "d" if self.auto => Some(MenuShortcut::AutoDispatch),
            "b" => self
                .backlog
                .filter(|item| item.key_hint().is_some())
                .map(MenuShortcut::Backlog),
            _ => None,
        }
    }
}

/// What a letter picks in the open "Dispatch to…" menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuShortcut {
    /// The auto-pick Dispatch (`d`).
    AutoDispatch,
    /// The backlog entry (`b`).
    Backlog(BacklogItem),
}

/// The menu's label line.
pub const DISPATCH_MENU_LABEL: &str = "Dispatch to…";
/// What a blocked card's menu says instead of targets.
pub const BLOCKED_NOTE: &str = "Blocked — resolve deps first";
/// What a dispatchable card's menu says with an empty pool.
pub const EMPTY_POOL_NOTE: &str = "No worktree is in the dispatch pool";
/// The one-click entry, and its hint.
pub const AUTO_ITEM: &str = "Dispatch";
/// `d` again, with the menu open, picks it: `d, d` from the board.
pub const AUTO_HINT: &str = "auto-pick · d";
/// The release item.
pub const RELEASE_ITEM: &str = "Release to Open";
/// The backlog items.
pub const BACKLOG_ITEM: &str = "Move to backlog";
pub const REOPEN_ITEM: &str = "Reopen from backlog";
/// A done or cancelled card's menu entry.
pub const REOPEN_FINISHED_ITEM: &str = "Reopen";
/// The entry that pauses a card in Ready.
pub const READY_ITEM: &str = "Move to Ready";
/// The label over a Ready card's pending choices.
pub const PENDING_LABEL: &str = "Waiting on";
/// The choice that clears what a Ready card waits on.
pub const PENDING_NONE_ITEM: &str = "Nothing set";

/// The menu for `card` showing `shown`, over the board's `worktree_names`, the dispatch
/// `pool` (`None`: every worktree) and the lane rules' context.
pub fn dispatch_menu_targets(
    card: &TaskWithDeps,
    shown: &Shown,
    worktree_names: &[String],
    pool: Option<&[String]>,
    ctx: &LaneCtx,
) -> DispatchMenuModel {
    let backlog = matches!(shown, Shown::Backlog) || card.status == TaskStatus::Backlog;
    let blocked = card.is_blocked();
    let dispatchable = !backlog
        && !blocked
        && matches!(
            shown,
            Shown::Open | Shown::Pending { .. } | Shown::Ready { .. }
        );
    let in_pool = |w: &str| pool.is_none_or(|p| p.iter().any(|x| x == w));
    let pool_lanes: Vec<&String> = worktree_names.iter().filter(|w| in_pool(w)).collect();
    let mut targets = Vec::new();
    if dispatchable {
        let mut wts: Vec<(&String, SessionState, Decision)> = pool_lanes
            .iter()
            .map(|w| {
                let state = ctx
                    .states
                    .get(w.as_str())
                    .copied()
                    .unwrap_or(SessionState::Offline);
                (*w, state, decide_lane(card, w, true, true, ctx))
            })
            .filter(|(_, _, d)| *d != Decision::Invalid)
            .collect();
        wts.sort_by_key(|(_, st, _)| state_order(*st));
        let mut prev: Option<MenuTier> = None;
        for (w, state, d) in wts {
            let tier = MenuTier::of(state);
            let now = d == Decision::Dispatch;
            let here = card.assigned_to.as_deref() == Some(w.as_str());
            targets.push(MenuTarget {
                worktree: w.clone(),
                state,
                tier,
                verb: if here {
                    "→ retry".to_string()
                } else if now {
                    "→ send now".to_string()
                } else {
                    format!("→ pending ({})", state.as_str())
                },
                accent: now,
                separator_before: prev.is_none_or(|p| p != tier),
            });
            prev = Some(tier);
        }
    }
    let terminal = card.status.is_terminal();
    // Active and review cards belong to their worktree's lane, so they can't go to the
    // backlog (Mark done lives in the Inspector). Finished cards offer only Reopen.
    let in_lane = matches!(card.status, TaskStatus::Active | TaskStatus::Review);
    let is_ready = card.status == TaskStatus::Ready;
    DispatchMenuModel {
        blocked: blocked && !terminal,
        empty_pool: dispatchable && pool_lanes.is_empty(),
        auto: dispatchable && !pool_lanes.is_empty(),
        targets,
        release: !terminal && card.assigned_to.is_some(),
        ready: !terminal && !backlog && !is_ready,
        pending: is_ready.then(|| card.pending.as_deref().and_then(Pending::parse)),
        backlog: if terminal {
            Some(BacklogItem::ReopenFinished)
        } else if backlog {
            Some(BacklogItem::Reopen)
        } else if !in_lane {
            Some(BacklogItem::Move)
        } else {
            None
        },
        finished: terminal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::lanes::DONE_LANE;
    use keitora_surfaces::tasks::{Task, TaskStatus};
    use SessionState::{Busy, Idle, Offline, Waiting};

    fn card(id: i64, status: TaskStatus, assigned_to: Option<&str>) -> TaskWithDeps {
        let mut t = Task::new(id, "t", status);
        t.assigned_to = assigned_to.map(String::from);
        TaskWithDeps::new(t)
    }

    fn blocked(mut t: TaskWithDeps) -> TaskWithDeps {
        t.blocked_by = vec![1, 2];
        t
    }

    fn states(rows: &[(&str, SessionState)]) -> HashMap<String, SessionState> {
        rows.iter().map(|(w, st)| (w.to_string(), *st)).collect()
    }

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    /// The rules' context over `states`, `tasks` and the `sent` ids.
    struct Ctx {
        states: HashMap<String, SessionState>,
        tasks: Vec<TaskWithDeps>,
        sent: HashSet<i64>,
    }

    impl Ctx {
        fn new(rows: &[(&str, SessionState)], tasks: &[TaskWithDeps], sent: &[i64]) -> Self {
            Ctx {
                states: states(rows),
                tasks: tasks.to_vec(),
                sent: sent.iter().copied().collect(),
            }
        }

        fn get(&self) -> LaneCtx<'_> {
            LaneCtx {
                states: &self.states,
                tasks: &self.tasks,
                sent: &self.sent,
            }
        }
    }

    fn judge(c: &TaskWithDeps, lane: &str, in_pool: bool, ctx: &Ctx) -> Judgement {
        judge_lane(c, lane, true, in_pool, &ctx.get())
    }

    fn decide(c: &TaskWithDeps, lane: &str, ctx: &Ctx) -> Decision {
        judge(c, lane, true, ctx).decision
    }

    // ── classifyDispatch ─────────────────────────────────────────────────────

    fn outcome(dispatched: bool, reason: Option<&str>, wt: Option<&str>) -> DispatchOutcome {
        DispatchOutcome {
            dispatched,
            reason: reason.map(String::from),
            worktree: wt.map(String::from),
        }
    }

    #[test]
    fn a_fresh_send_is_injected_and_says_where() {
        assert_eq!(
            classify_dispatch(&outcome(true, None, Some("wt-a")), 5, "wt-a"),
            DispatchEffect::Injected {
                worktree: "wt-a".into(),
                toast: "Sent #5 to @wt-a".into()
            }
        );
    }

    #[test]
    fn an_auto_pick_names_the_picked_lane() {
        assert_eq!(
            classify_dispatch(&outcome(true, None, Some("wt-b")), 5, ""),
            DispatchEffect::Injected {
                worktree: "wt-b".into(),
                toast: "Sent #5 to @wt-b".into()
            }
        );
    }

    #[test]
    fn an_already_sent_card_is_a_noop_and_says_so() {
        assert_eq!(
            classify_dispatch(&outcome(true, Some(ALREADY_DISPATCHED), None), 5, "wt-a"),
            DispatchEffect::Noop {
                toast: "#5 was already sent to @wt-a".into()
            }
        );
    }

    #[test]
    fn a_pending_card_reports_its_reason_and_the_picked_worktree() {
        assert_eq!(
            classify_dispatch(
                &outcome(
                    false,
                    Some("pending: @wt-b is busy, behind 1 card"),
                    Some("wt-b")
                ),
                42,
                ""
            ),
            DispatchEffect::Pending {
                toast: "Assigned #42 to @wt-b (pending — @wt-b is busy, behind 1 card)".into()
            }
        );
        assert_eq!(
            classify_dispatch(&outcome(false, None, None), 7, "wt-a"),
            DispatchEffect::Pending {
                toast: "Assigned #7 to @wt-a (pending)".into()
            }
        );
    }

    #[test]
    fn a_failed_send_is_a_failure_with_its_reason() {
        assert_eq!(
            classify_dispatch(
                &outcome(
                    false,
                    Some("could not send to @wt-a (herdr unreachable); it stays pending"),
                    Some("wt-a")
                ),
                3,
                "wt-a"
            ),
            DispatchEffect::Failed {
                toast: "Send failed: #3 → @wt-a — could not send to @wt-a (herdr unreachable); \
                        it stays pending"
                    .into()
            }
        );
    }

    // ── judgeLane ────────────────────────────────────────────────────────────

    #[test]
    fn sends_on_a_free_lane_and_assigns_as_pending_on_any_other_pool_lane() {
        let c = card(5, TaskStatus::Open, None);
        let ctx = Ctx::new(
            &[("idle", Idle), ("busy", Busy), ("waiting", Waiting)],
            std::slice::from_ref(&c),
            &[],
        );
        assert_eq!(decide(&c, "idle", &ctx), Decision::Dispatch);
        assert_eq!(decide(&c, "busy", &ctx), Decision::Queue);
        assert_eq!(decide(&c, "waiting", &ctx), Decision::Queue);
        // Offline lanes take the card as pending too (no more silent snap-back).
        assert_eq!(decide(&c, "offline", &ctx), Decision::Queue);
    }

    #[test]
    fn retries_a_pending_card_dropped_on_its_own_lane() {
        let c = card(5, TaskStatus::Open, Some("idle"));
        let free = Ctx::new(&[("idle", Idle)], std::slice::from_ref(&c), &[]);
        assert_eq!(decide(&c, "idle", &free), Decision::Dispatch);
        let busy = Ctx::new(&[("idle", Busy)], std::slice::from_ref(&c), &[]);
        assert_eq!(decide(&c, "idle", &busy), Decision::Queue);
    }

    #[test]
    fn moves_a_pending_card_to_another_lane() {
        let c = card(5, TaskStatus::Open, Some("a"));
        let ctx = Ctx::new(&[("a", Busy), ("b", Idle)], std::slice::from_ref(&c), &[]);
        assert_eq!(decide(&c, "b", &ctx), Decision::Dispatch);
    }

    #[test]
    fn a_card_behind_another_on_a_free_lane_waits() {
        let front = card(1, TaskStatus::Open, Some("a"));
        let c = card(5, TaskStatus::Open, None);
        let ctx = Ctx::new(&[("a", Idle)], &[front, c.clone()], &[]);
        assert_eq!(decide(&c, "a", &ctx), Decision::Queue);
    }

    #[test]
    fn releases_an_assigned_card_dropped_on_open() {
        let ctx = Ctx::new(&[], &[], &[]);
        let j = |c: &TaskWithDeps| judge_lane(c, OPEN_LANE, false, true, &ctx.get());
        assert_eq!(
            j(&card(5, TaskStatus::Open, Some("a"))).decision,
            Decision::Release
        );
        // An active card can be released too.
        assert_eq!(
            j(&card(5, TaskStatus::Active, Some("a"))).decision,
            Decision::Release
        );
        assert_eq!(
            j(&card(5, TaskStatus::Open, None)),
            Judgement {
                decision: Decision::Invalid,
                reason: None
            },
            "already there: a plain snap-back"
        );
        let done = card(5, TaskStatus::Open, Some("a"));
        assert_eq!(
            judge_lane(&done, DONE_LANE, false, true, &ctx.get()).decision,
            Decision::Invalid,
            "Done is never a target"
        );
    }

    #[test]
    fn the_ready_lane_takes_live_cards_out_of_the_backlog() {
        let ctx = Ctx::new(&[("a", Idle)], &[], &[]);
        let j = |c: &TaskWithDeps| judge_lane(c, READY_LANE, false, true, &ctx.get());
        for c in [
            card(1, TaskStatus::Active, Some("a")),
            card(2, TaskStatus::Review, Some("a")),
            card(3, TaskStatus::Open, Some("a")),
            card(4, TaskStatus::Open, None),
        ] {
            assert_eq!(
                j(&c),
                Judgement {
                    decision: Decision::Ready,
                    reason: None
                }
            );
        }
        assert_eq!(
            j(&card(5, TaskStatus::Backlog, None)).reason.as_deref(),
            Some("#5 is in the backlog; reopen it first")
        );
        assert_eq!(
            j(&card(6, TaskStatus::Ready, None)),
            Judgement::invalid(None),
            "already there"
        );
        assert_eq!(Decision::Ready.chip_label(), "Ready");
    }

    #[test]
    fn a_ready_card_goes_back_out_to_a_worktree_or_to_open() {
        let c = card(7, TaskStatus::Ready, None);
        let ctx = Ctx::new(&[("a", Idle)], std::slice::from_ref(&c), &[]);
        assert_eq!(decide(&c, "a", &ctx), Decision::Dispatch);
        assert_eq!(
            judge_lane(&c, OPEN_LANE, false, true, &ctx.get()).decision,
            Decision::Release
        );
    }

    /// The backend reserves an open card to the worktree that already holds it (an
    /// idempotent no-op), so its own lane takes it as any other lane would; another lane
    /// is refused.
    #[test]
    fn a_card_in_review_goes_to_ready_not_open() {
        let ctx = Ctx::new(&[], &[], &[]);
        let c = card(8, TaskStatus::Review, Some("a"));
        assert_eq!(
            judge_lane(&c, OPEN_LANE, false, true, &ctx.get())
                .reason
                .as_deref(),
            Some("#8 is in review; move it to Ready or mark it done")
        );
    }

    #[test]
    fn a_ready_cards_menu_dispatches_and_picks_what_it_waits_on() {
        let mut c = card(9, TaskStatus::Ready, None);
        c.task.pending = Some("merge".into());
        let ctx = Ctx::new(&[("a", Idle)], std::slice::from_ref(&c), &[]);
        let shown = Shown::Ready {
            from: Some("a".into()),
            pending: Some("merge".into()),
        };
        let m = menu(&c, &shown, &["a"], None, &ctx);
        assert!(m.auto && !m.ready && !m.release);
        assert_eq!(m.pending, Some(Some(Pending::Merge)));
        assert_eq!(m.backlog, Some(BacklogItem::Move));
        // A live card elsewhere offers Move to Ready and no pending choices.
        let active = card(10, TaskStatus::Active, Some("a"));
        let shown = Shown::Active {
            worktree: Some("a".into()),
        };
        let m = menu(&active, &shown, &["a"], None, &ctx);
        assert!(m.ready && m.pending.is_none() && m.tail_separator());
        let done = card(11, TaskStatus::Done, None);
        assert!(!menu(&done, &Shown::Done, &["a"], None, &ctx).ready);
    }

    #[test]
    fn refuses_a_worktree_outside_the_dispatch_pool() {
        let c = card(5, TaskStatus::Open, None);
        let ctx = Ctx::new(&[("other", Idle)], std::slice::from_ref(&c), &[]);
        assert_eq!(
            judge(&c, "other", false, &ctx),
            Judgement {
                decision: Decision::Invalid,
                reason: Some("@other is not in the dispatch pool, so it takes no tasks".into())
            }
        );
    }

    #[test]
    fn refuses_blocked_backlog_terminal_active_and_sent_cards_with_a_reason() {
        let reason = |c: TaskWithDeps, lane: &str, sent: &[i64]| {
            let ctx = Ctx::new(&[("a", Idle), ("b", Idle)], std::slice::from_ref(&c), sent);
            judge(&c, lane, true, &ctx).reason.unwrap()
        };
        let mut b = card(5, TaskStatus::Open, None);
        b.blocked_by = vec![2];
        assert_eq!(reason(b, "a", &[]), "#5 is blocked by #2");
        assert_eq!(
            reason(card(5, TaskStatus::Backlog, None), "a", &[]),
            "#5 is in the backlog; reopen it first"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Done, None), "a", &[]),
            "#5 is done"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Active, Some("a")), "a", &[]),
            "#5 is already active on @a"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Active, Some("b")), "a", &[]),
            "#5 is active on @b; release it first"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Review, Some("a")), "b", &[]),
            "#5 is in review on @a; mark it done once reviewed"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Open, Some("a")), "a", &[5]),
            "#5 was already sent to @a; waiting for its claim"
        );
        assert_eq!(
            reason(card(5, TaskStatus::Open, Some("a")), "b", &[5]),
            "#5 was already sent to @a; release it first"
        );
    }

    #[test]
    fn chips_and_dispatch_flags() {
        let all = [
            Decision::Dispatch,
            Decision::Queue,
            Decision::Release,
            Decision::Invalid,
        ];
        let labels: Vec<_> = all.iter().map(|d| d.chip_label()).collect();
        assert_eq!(labels, ["Dispatch ↵", "Pending", "Release", "—"]);
        let applies: Vec<_> = all.iter().map(|d| d.applies_dispatch()).collect();
        assert_eq!(applies, [true, true, false, false]);
    }

    // ── decisionClasses ──────────────────────────────────────────────────────

    #[test]
    fn dispatch_is_solid_accent_and_stronger_under_the_pointer() {
        let off = decision_style(Some(Decision::Dispatch), false);
        let on = decision_style(Some(Decision::Dispatch), true);
        assert_eq!(off.border, DecisionBorder::Accent(0.6));
        assert_eq!(off.fill, DecisionFill::AccentDim);
        assert_eq!(on.border, DecisionBorder::Accent(1.0));
        assert_eq!(on.fill, DecisionFill::AccentStrong);
        assert!(!off.dashed && !on.dashed);
    }

    #[test]
    fn queue_is_dashed_accent() {
        let off = decision_style(Some(Decision::Queue), false);
        let on = decision_style(Some(Decision::Queue), true);
        assert!(off.dashed && on.dashed);
        assert_eq!(off.border, DecisionBorder::Accent(0.35));
        assert_eq!(on.border, DecisionBorder::Accent(0.6));
        assert_eq!(off.fill, DecisionFill::Raised);
    }

    #[test]
    fn release_is_dashed_neutral_and_fills_only_under_the_pointer() {
        let off = decision_style(Some(Decision::Release), false);
        let on = decision_style(Some(Decision::Release), true);
        assert_eq!(off.border, DecisionBorder::Line);
        assert!(off.dashed);
        assert_eq!(off.fill, DecisionFill::None);
        assert_eq!(on.fill, DecisionFill::Raised);
    }

    #[test]
    fn invalid_fades_and_no_drag_is_plain() {
        let inv = decision_style(Some(Decision::Invalid), true);
        assert_eq!(inv.border, DecisionBorder::None);
        assert_eq!(inv.opacity, 0.9);
        let none = decision_style(None, true);
        assert_eq!(none, DecisionStyle::PLAIN);
        assert_eq!(none.opacity, 1.0);
    }

    // ── DispatchMenu ─────────────────────────────────────────────────────────

    fn wts(m: &DispatchMenuModel) -> Vec<&str> {
        m.targets.iter().map(|t| t.worktree.as_str()).collect()
    }

    fn menu(
        c: &TaskWithDeps,
        shown: &Shown,
        n: &[&str],
        pool: Option<&[&str]>,
        ctx: &Ctx,
    ) -> DispatchMenuModel {
        let pool: Option<Vec<String>> = pool.map(names);
        dispatch_menu_targets(c, shown, &names(n), pool.as_deref(), &ctx.get())
    }

    #[test]
    fn auto_dispatch_leads_then_the_pool_lanes_in_tiers() {
        let c = card(1, TaskStatus::Open, None);
        let ctx = Ctx::new(
            &[
                ("main", Waiting),
                ("alpha", Offline),
                ("bravo", Idle),
                ("charlie", Busy),
                ("delta", Idle),
            ],
            std::slice::from_ref(&c),
            &[],
        );
        let all = ["main", "alpha", "bravo", "charlie", "delta", "echo"];
        let m = menu(&c, &Shown::Open, &all, None, &ctx);
        assert!(m.auto && !m.blocked && !m.empty_pool && !m.release);
        assert_eq!(m.backlog, Some(BacklogItem::Move));
        // Stable within a state: bravo before delta; alpha before echo (no session).
        assert_eq!(
            wts(&m),
            ["bravo", "delta", "charlie", "main", "alpha", "echo"]
        );
        let seps: Vec<bool> = m.targets.iter().map(|t| t.separator_before).collect();
        assert_eq!(seps, [true, false, true, false, true, false]);
        let verbs: Vec<&str> = m.targets.iter().map(|t| t.verb.as_str()).collect();
        assert_eq!(
            verbs,
            [
                "→ send now",
                "→ send now",
                "→ pending (busy)",
                "→ pending (waiting)",
                "→ pending (offline)",
                "→ pending (offline)"
            ]
        );
        let accent: Vec<bool> = m.targets.iter().map(|t| t.accent).collect();
        assert_eq!(accent, [true, true, false, false, false, false]);
    }

    #[test]
    fn worktrees_outside_the_pool_never_appear() {
        let c = card(1, TaskStatus::Open, None);
        let ctx = Ctx::new(
            &[("main", Idle), ("alpha", Idle)],
            std::slice::from_ref(&c),
            &[],
        );
        let m = menu(&c, &Shown::Open, &["main", "alpha"], Some(&["alpha"]), &ctx);
        assert_eq!(wts(&m), ["alpha"]);
        let none = menu(&c, &Shown::Open, &["main", "alpha"], Some(&[]), &ctx);
        assert!(none.empty_pool && !none.auto && none.targets.is_empty());
    }

    #[test]
    fn a_pending_card_keeps_its_own_lane_as_a_retry_and_offers_release() {
        let c = card(1, TaskStatus::Open, Some("a"));
        let ctx = Ctx::new(&[("a", Busy), ("b", Idle)], std::slice::from_ref(&c), &[]);
        let shown = Shown::Pending {
            worktree: "a".into(),
            reason: "pending: @a is busy".into(),
            failure: None,
        };
        let m = menu(&c, &shown, &["a", "b"], None, &ctx);
        assert_eq!(wts(&m), ["b", "a"]);
        assert_eq!(m.targets[1].verb, "→ retry");
        assert!(m.auto && m.release && m.tail_separator());
    }

    #[test]
    fn a_blocked_card_lists_no_targets() {
        let c = blocked(card(1, TaskStatus::Open, None));
        let ctx = Ctx::new(&[("a", Idle)], std::slice::from_ref(&c), &[]);
        let m = menu(&c, &Shown::Blocked { by: vec![1, 2] }, &["a"], None, &ctx);
        assert!(m.blocked && !m.auto);
        assert!(m.targets.is_empty());
        assert!(!m.release);
    }

    #[test]
    fn a_sent_or_active_card_offers_release_but_no_target() {
        let c = card(1, TaskStatus::Open, Some("a"));
        let ctx = Ctx::new(&[("a", Busy), ("b", Idle)], std::slice::from_ref(&c), &[1]);
        let m = menu(
            &c,
            &Shown::Sent {
                worktree: "a".into(),
            },
            &["a", "b"],
            None,
            &ctx,
        );
        assert!(m.targets.is_empty() && !m.auto && m.release);
        let a = card(2, TaskStatus::Active, Some("a"));
        let m = menu(
            &a,
            &Shown::Active {
                worktree: Some("a".into()),
            },
            &["a", "b"],
            None,
            &ctx,
        );
        assert!(m.targets.is_empty() && m.release);
        assert_eq!(m.backlog, None, "an active card can't go to the backlog");
        let r = card(3, TaskStatus::Review, Some("a"));
        let m = menu(
            &r,
            &Shown::Review {
                worktree: Some("a".into()),
            },
            &["a", "b"],
            None,
            &ctx,
        );
        assert!(m.targets.is_empty() && !m.auto && m.release);
        assert_eq!(m.backlog, None, "a card in review keeps its lane");
        assert!(m.tail_separator());
    }

    #[test]
    fn a_finished_card_offers_reopen_only() {
        let ctx = Ctx::new(&[("a", Idle)], &[], &[]);
        for status in [TaskStatus::Done, TaskStatus::Cancelled] {
            let mut c = card(4, status, Some("a"));
            c.blocked_by = vec![9];
            let m = menu(&c, &Shown::Done, &["a"], None, &ctx);
            assert!(m.finished && m.targets.is_empty() && !m.auto && !m.release);
            assert!(!m.blocked && !m.empty_pool);
            assert_eq!(m.backlog, Some(BacklogItem::ReopenFinished));
            assert!(!m.tail_separator(), "Reopen leads the menu");
        }
        assert_eq!(BacklogItem::ReopenFinished.label(), "Reopen");
        assert_eq!(BacklogItem::ReopenFinished.key_hint(), None);
    }

    #[test]
    fn d_and_b_pick_the_auto_dispatch_and_backlog_entries_when_offered() {
        let model = DispatchMenuModel {
            blocked: false,
            empty_pool: false,
            auto: true,
            targets: Vec::new(),
            release: false,
            ready: true,
            pending: None,
            backlog: Some(BacklogItem::Move),
            finished: false,
        };
        assert_eq!(model.shortcut("d"), Some(MenuShortcut::AutoDispatch));
        assert_eq!(
            model.shortcut("b"),
            Some(MenuShortcut::Backlog(BacklogItem::Move))
        );
        assert_eq!(model.shortcut("x"), None);
        assert_eq!(model.shortcut("D"), None);
        let reopen = DispatchMenuModel {
            auto: false,
            backlog: Some(BacklogItem::Reopen),
            ..model.clone()
        };
        assert_eq!(reopen.shortcut("d"), None, "no auto-pick on offer");
        assert_eq!(
            reopen.shortcut("b"),
            Some(MenuShortcut::Backlog(BacklogItem::Reopen))
        );
        // A finished card's Reopen has no key; a card with no backlog entry takes no `b`.
        let finished = DispatchMenuModel {
            auto: false,
            backlog: Some(BacklogItem::ReopenFinished),
            finished: true,
            ..model.clone()
        };
        assert_eq!(finished.shortcut("b"), None);
        let none = DispatchMenuModel {
            backlog: None,
            ..model
        };
        assert_eq!(none.shortcut("b"), None);
        assert_eq!(BacklogItem::Move.key_hint(), Some("b"));
    }

    #[test]
    fn a_backlog_card_offers_reopen_only() {
        let c = card(1, TaskStatus::Backlog, None);
        let ctx = Ctx::new(&[("a", Idle)], &[], &[]);
        let m = menu(&c, &Shown::Backlog, &["a"], None, &ctx);
        assert!(m.targets.is_empty() && !m.auto && !m.release);
        assert_eq!(m.backlog, Some(BacklogItem::Reopen));
        assert_eq!(BacklogItem::Reopen.label(), "Reopen from backlog");
        assert_eq!(BacklogItem::Move.label(), "Move to backlog");
    }
}
