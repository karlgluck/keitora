//! `BoardStore`: plain data, no GPUI. It holds the active project's board (tasks, the
//! sent reservations, the backlog, the standing failed sends and the dispatch pool), the
//! board's own UI state (the inline error, the selected card, show done, show backlog,
//! the Done lane's collapse, the tag filter and the fly-in), and what it reads from the rail (`BoardInputs`: the active project, its
//! worktree names and sessions, and the actor). From those it derives the lanes
//! (`build_lanes`), every card's one state (`card_states`) and, per worktree row, a
//! `RowProps`: everything that row renders. A
//! row is "changed" exactly when its props differ, so a task change re-renders only the
//! rows it touches.
//!
//! Snapshots are stamped with their project (`tasks_for_project`): one for another
//! project is dropped. A project switch seeds the board from a per-project cache, so a
//! switch back shows the last board at once while the fresh read is in flight.
//!
//! A card drag lives here too: the dragged card, each lane's `judge_lane` decision for
//! it, and the lane under the pointer. Starting or ending a drag changes every row's
//! props once (their decision chips); moving between lanes changes only the old and the
//! new lane's `over` flag, patched in place without a rebuild.
//!
//! **Sharing.** A lane's cards are an `Rc<[CardView]>`, each card's content an
//! `Rc<CardContent>` built only when what the card shows changes: a rebuild reuses the
//! last content of every card it would draw the same, and a lane's slice when all its
//! cards are the same. So props compare by pointer, and handing them to a view is a
//! refcount bump. A selection, the menu and a drag's start and end patch the flags of the
//! cards they touch (and the lanes' decisions) in place, without a rebuild.

pub mod intents;
mod task_cache;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::SharedString;

use crate::board::dispatch_menu::{
    dispatch_menu_targets, judge_lane, Decision, DispatchMenuModel, Judgement, LaneCtx,
};
use crate::board::lanes::{
    build_lanes, is_side_lane, lane_status_text, row_status_text, Lane, LaneKind, DONE_LANE,
    OPEN_LANE, READY_LANE,
};
use crate::board::ready_view::{apply_ready_view, status_choices, ReadyView};
use crate::board::store::task_cache::{tasks_for_project, TaskCache};
use crate::board::tag_filter::{active_selection, available_tags, filter_tasks_by_tags};
use keitora_surfaces::card_state::{card_states, sent_ids, CardState as Shown};
use keitora_surfaces::tasks::{
    follow_pending, pr_merged, watched_pr_urls, BoardSnapshot, DispatchFailure, Pending, PrStatus,
    Reservation, TaskStatus, TaskWithDeps,
};
use keitora_surfaces::{SessionState, WorktreeSession};

use super::card::{
    card_state, fly_for, same_cards, CardContent, CardContext, CardFlags, CardView, Cards,
};

/// What the board reads from the rail.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardInputs {
    /// The active project's resolved name, once its worktrees are loaded.
    pub project: Option<String>,
    /// The active project's worktrees, in the rail's order.
    pub worktree_names: Vec<String>,
    /// The active project's sessions, by worktree.
    pub sessions: HashMap<String, WorktreeSession>,
    /// The selected worktree: who claims a task.
    pub actor: Option<String>,
}

/// A card that was just injected into a worktree: its fly-in line and fade, and the
/// row's header flash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlyIn {
    pub id: i64,
    pub worktree: String,
}

/// A card being dragged: each lane's decision for it, and the lane under the pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct CardDragState {
    pub id: i64,
    /// By lane key: every worktree row, `open`, `@ready` and `done`.
    pub decisions: HashMap<String, Decision>,
    /// The lane under the pointer.
    pub over: Option<String>,
}

/// A side lane (Open, Ready or Done) as the board view draws it.
#[derive(Clone, Debug)]
pub struct SideLane {
    pub key: SharedString,
    pub label: SharedString,
    pub status: SharedString,
    /// The cards shown (on Open, those the tag filter lets through).
    pub count: usize,
    pub cards: Cards,
    /// The lane's decision for the card being dragged.
    pub decision: Option<Decision>,
    /// The dragged card is over this lane (Open or Ready: Done is never a target).
    pub over: bool,
    /// Open only: every tag on the lane's cards (no filter control without any).
    pub tags: Rc<[String]>,
    /// Open only: the selected tags still present on the lane.
    pub selected_tags: Rc<[String]>,
    /// Open only: the backlog toggle, on or off, and how many backlog cards there are.
    pub backlog: Option<(bool, usize)>,
    /// Ready only: the sort button's title, and whether it hides any status.
    pub ready_sort: Option<(SharedString, bool)>,
}

impl Default for SideLane {
    fn default() -> Self {
        SideLane {
            key: SharedString::default(),
            label: SharedString::default(),
            status: SharedString::default(),
            count: 0,
            cards: Rc::new([]),
            decision: None,
            over: false,
            tags: Rc::new([]),
            selected_tags: Rc::new([]),
            backlog: None,
            ready_sort: None,
        }
    }
}

impl PartialEq for SideLane {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key
            && self.label == o.label
            && self.status == o.status
            && self.count == o.count
            && self.decision == o.decision
            && self.over == o.over
            && same_cards(&self.cards, &o.cards)
            && self.tags == o.tags
            && self.selected_tags == o.selected_tags
            && self.backlog == o.backlog
            && self.ready_sort == o.ready_sort
    }
}

impl SideLane {
    /// The tag filter (Open) or the status filter (Ready) narrows the lane.
    pub fn filtered(&self) -> bool {
        !self.selected_tags.is_empty() || self.ready_sort.as_ref().is_some_and(|(_, on)| *on)
    }
}

/// Everything one worktree row renders from.
#[derive(Clone, Debug)]
pub struct RowProps {
    pub key: SharedString,
    pub label: SharedString,
    pub state: SessionState,
    /// The row's status line (`laneStatusText`, or "no dispatch" outside the pool).
    pub status: SharedString,
    /// In the dispatch pool: it may receive tasks.
    pub in_pool: bool,
    /// No tasks, and its session is absent or offline: the row is dimmed.
    pub empty_offline: bool,
    pub cards: Cards,
    /// A card was just injected here: the name column flashes.
    pub flash: bool,
    /// The last row draws no divider under it.
    pub last: bool,
    /// The row's decision for the card being dragged.
    pub decision: Option<Decision>,
    /// The dragged card is over this row.
    pub over: bool,
    /// The rail's selected worktree (the one the terminal views are on): the row is
    /// marked, and scrolled into view when the board opens.
    pub current: bool,
}

impl PartialEq for RowProps {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key
            && self.label == o.label
            && self.state == o.state
            && self.status == o.status
            && self.in_pool == o.in_pool
            && self.empty_offline == o.empty_offline
            && self.flash == o.flash
            && self.last == o.last
            && self.decision == o.decision
            && self.over == o.over
            && self.current == o.current
            && same_cards(&self.cards, &o.cards)
    }
}

/// What an update changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardChanges {
    /// Rows whose props changed (new rows included).
    pub rows: BTreeSet<String>,
    /// The rows changed in order or membership.
    pub list: bool,
    /// Something the board view itself draws changed (the header, or which lanes show).
    pub board: bool,
    /// The Open lane changed.
    pub open: bool,
    /// The Ready lane changed.
    pub ready: bool,
    /// The Done lane changed (its cards, or its collapse).
    pub done: bool,
    /// The active project changed: the board must be read again.
    pub project: bool,
}

impl BoardChanges {
    /// Both changes.
    pub fn merge(mut self, o: BoardChanges) -> BoardChanges {
        self.rows.extend(o.rows);
        self.list |= o.list;
        self.board |= o.board;
        self.open |= o.open;
        self.ready |= o.ready;
        self.done |= o.done;
        self.project |= o.project;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
            && !self.list
            && !self.board
            && !self.open
            && !self.ready
            && !self.done
            && !self.project
    }
}

#[derive(Default)]
pub struct BoardStore {
    /// Moves on every applied board read (identical or not): what the inspector reads
    /// its task again on.
    revision: u64,
    inputs: BoardInputs,
    tasks: Vec<TaskWithDeps>,
    reservations: Vec<Reservation>,
    /// The backlog (kept out of `tasks`): shown in the Open lane while `show_backlog`.
    backlog: Vec<TaskWithDeps>,
    /// Pending cards whose latest send failed.
    failures: Vec<DispatchFailure>,
    /// The dispatch pool; `None`: every worktree.
    pool: Option<Vec<String>>,
    /// The fork's dispatch workflow is off: the board offers only what upstream's does (no
    /// one-click Dispatch, Move to Ready or backlog toggle; no Ready lane while it is
    /// empty).
    workflow_off: bool,
    /// The last board seen per project, to seed a switch back.
    cache: TaskCache,
    reservation_cache: HashMap<String, Vec<Reservation>>,
    extras_cache: HashMap<String, Extras>,
    /// The failed sends already seen, and their project: each new one is toasted once.
    seen_failures: Option<(String, HashSet<FailureKey>)>,
    /// Failed sends the last read found new, for the next settle to toast.
    fresh_failures: Vec<DispatchFailure>,
    /// Every card's one state, by task id (the last recompute's).
    shown: HashMap<i64, Shown>,
    /// The project whose snapshot has landed.
    loaded_for: Option<String>,
    error: Option<String>,
    selected: Option<i64>,
    /// The selected task when the board doesn't list it (an archived one, opened from a
    /// dependency link): a read keeps it selected rather than dropping it.
    off_board: Option<i64>,
    show_done: bool,
    show_backlog: bool,
    /// How the Ready lane sorts and filters its cards.
    ready_view: ReadyView,
    done_collapsed: bool,
    /// The Open lane's selected tags (as chosen; pruned to the tags present).
    filter: Vec<String>,
    fly_in: Option<FlyIn>,
    /// The card being dragged.
    drag: Option<CardDragState>,
    /// The card whose "Dispatch to…" menu is open.
    menu: Option<i64>,
    /// Tasks with a claim, release, dispatch or backlog move in flight: a second one is
    /// ignored.
    inflight: HashSet<i64>,
    /// The live state of the Ready cards' PRs, by URL, as last looked up.
    pr_statuses: HashMap<String, PrStatus>,
    /// The PRs last looked up, and when: the same set isn't looked up again sooner than
    /// [`PR_LOOKUP_GAP`] (each lookup runs `gh`).
    pr_asked: Option<(Vec<String>, Instant)>,
    // Derived.
    open: Option<SideLane>,
    ready: Option<SideLane>,
    done: Option<SideLane>,
    rows: Vec<RowProps>,
}

/// What [`BoardStore::uncover`] says to turn on so a card shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uncover {
    /// Turn the backlog toggle on.
    pub backlog: bool,
    /// Turn show done on.
    pub done: bool,
    /// Expand the collapsed Done lane.
    pub expand_done: bool,
}

impl BoardStore {
    pub fn new(show_done: bool) -> Self {
        let mut s = BoardStore {
            show_done,
            ..BoardStore::default()
        };
        s.recompute();
        s
    }

    pub fn inputs(&self) -> &BoardInputs {
        &self.inputs
    }

    /// The project's tasks, as last read.
    pub fn tasks(&self) -> &[TaskWithDeps] {
        &self.tasks
    }

    /// Every tag in use on the project's tasks, the backlog's included, as the New task
    /// form offers them.
    pub fn project_tags(&self) -> Vec<String> {
        available_tags(self.tasks.iter().chain(&self.backlog))
    }

    /// A task on the board or in the backlog.
    pub fn task(&self, id: i64) -> Option<&TaskWithDeps> {
        self.tasks
            .iter()
            .chain(self.backlog.iter())
            .find(|t| t.id == id)
    }

    /// The state card `id` shows (open for one the board hasn't judged).
    pub fn shown(&self, id: i64) -> Shown {
        self.shown.get(&id).cloned().unwrap_or(Shown::Open)
    }

    /// Whether worktree `key` is in the dispatch pool.
    pub fn in_pool(&self, key: &str) -> bool {
        self.pool
            .as_ref()
            .is_none_or(|p| p.iter().any(|w| w == key))
    }

    /// The dispatch pool has one of the board's worktrees: one-click Dispatch can pick.
    /// Never while the fork's dispatch workflow is off (it has no one-click Dispatch).
    pub fn can_dispatch(&self) -> bool {
        !self.workflow_off && self.inputs.worktree_names.iter().any(|w| self.in_pool(w))
    }

    /// The fork's dispatch workflow is off (as the last board read said).
    #[cfg(test)]
    pub fn workflow_off(&self) -> bool {
        self.workflow_off
    }

    /// The backlog shows in the Open lane: its toggle is on, and the fork's dispatch
    /// workflow (whose toggle it is) is on.
    pub fn show_backlog(&self) -> bool {
        self.show_backlog && !self.workflow_off
    }

    /// The active project's snapshot has landed.
    #[cfg(any(test, feature = "screenshot", feature = "perf"))]
    pub fn loaded(&self) -> bool {
        self.inputs.project.is_some() && self.loaded_for == self.inputs.project
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn selected(&self) -> Option<i64> {
        self.selected
    }

    pub fn show_done(&self) -> bool {
        self.show_done
    }

    pub fn done_collapsed(&self) -> bool {
        self.done_collapsed
    }

    pub fn fly_in(&self) -> Option<&FlyIn> {
        self.fly_in.as_ref()
    }

    pub fn open_lane(&self) -> Option<&SideLane> {
        self.open.as_ref()
    }

    /// The Ready lane: paused cards, waiting on a next step.
    pub fn ready_lane(&self) -> Option<&SideLane> {
        self.ready.as_ref()
    }

    /// The Done lane, while show done is on.
    pub fn done_lane(&self) -> Option<&SideLane> {
        self.done.as_ref().filter(|_| self.show_done)
    }

    pub fn rows(&self) -> &[RowProps] {
        &self.rows
    }

    /// The index of the current worktree's row (the rail's selected worktree), if it
    /// has one.
    pub fn current_row(&self) -> Option<usize> {
        self.rows.iter().position(|r| r.current)
    }

    pub fn row(&self, key: &str) -> Option<&RowProps> {
        self.rows.iter().find(|r| r.key == key)
    }

    /// Every lane's cards: the rows', Open's and Done's (shown or not).
    fn lanes_cards(&self) -> impl Iterator<Item = &Cards> {
        self.rows
            .iter()
            .map(|r| &r.cards)
            .chain(self.open.iter().map(|l| &l.cards))
            .chain(self.ready.iter().map(|l| &l.cards))
            .chain(self.done.iter().map(|l| &l.cards))
    }

    /// A card's flags from the selection, the drag and the menu.
    fn flags(&self, id: i64) -> CardFlags {
        flags_for(
            id,
            self.selected,
            self.drag.as_ref().map(|d| d.id),
            self.menu,
        )
    }

    // ── Inputs ───────────────────────────────────────────────────────────────

    /// New inputs from the rail. A change of project seeds the board from the cache
    /// (empty for a project not seen yet) and forgets the old project's selection,
    /// messages and fly-in.
    pub fn set_inputs(&mut self, inputs: BoardInputs) -> BoardChanges {
        if inputs == self.inputs {
            return BoardChanges::default();
        }
        let project_changed = inputs.project != self.inputs.project;
        self.inputs = inputs;
        if project_changed {
            let p = self.inputs.project.clone().unwrap_or_default();
            self.tasks = self.cache.get(&p).map(<[_]>::to_vec).unwrap_or_default();
            self.reservations = self.reservation_cache.get(&p).cloned().unwrap_or_default();
            let extras = self.extras_cache.get(&p).cloned().unwrap_or_default();
            (self.backlog, self.failures, self.pool, self.workflow_off) = (
                extras.backlog,
                extras.failures,
                extras.pool,
                extras.workflow_off,
            );
            self.selected = None;
            self.off_board = None;
            self.error = None;
            self.fly_in = None;
            self.drag = None;
            self.menu = None;
            self.pr_asked = None;
            // The new project's board isn't read yet, even when the cache seeds it.
            self.loaded_for = None;
        }
        let mut ch = self.recompute();
        ch.project = project_changed;
        ch.board |= project_changed;
        ch
    }

    /// A snapshot read. One stamped with another project than the active one is
    /// dropped (`None`); otherwise it replaces the board, is cached for the project, and
    /// clears the inline error (the board is readable again).
    pub fn apply_snapshot(&mut self, snap: BoardSnapshot) -> Option<BoardChanges> {
        let tasks = tasks_for_project(Some(&snap), self.inputs.project.as_deref())?.clone();
        let first = self.loaded_for.as_deref() != Some(snap.project.as_str());
        self.cache.set(&snap.project, &tasks);
        self.reservation_cache
            .insert(snap.project.clone(), snap.reservations.clone());
        let extras = Extras {
            backlog: snap.backlog,
            failures: snap.failures,
            pool: snap.pool,
            workflow_off: snap.dispatch_workflow_off,
        };
        self.extras_cache
            .insert(snap.project.clone(), extras.clone());
        self.note_failures(&snap.project, &extras.failures);
        self.tasks = tasks;
        self.reservations = snap.reservations;
        (self.backlog, self.failures, self.pool, self.workflow_off) = (
            extras.backlog,
            extras.failures,
            extras.pool,
            extras.workflow_off,
        );
        self.loaded_for = Some(snap.project);
        self.revision += 1;
        if self
            .selected
            .is_some_and(|id| self.task(id).is_none() && self.off_board != Some(id))
        {
            self.selected = None;
        }
        if self.menu.is_some_and(|id| self.task(id).is_none()) {
            self.menu = None;
        }
        let mut ch = self.recompute();
        ch.board |= first | self.error.take().is_some();
        Some(ch)
    }

    /// Note the failed sends a read of `project` found: the first read of a project only
    /// learns them (they show on their cards), a later one keeps the new ones to toast.
    fn note_failures(&mut self, project: &str, failures: &[DispatchFailure]) {
        let keys = failures.iter().map(failure_key);
        match self.seen_failures.as_mut() {
            Some((p, seen)) if p == project => {
                let fresh = new_failures(seen, failures);
                self.fresh_failures.extend(fresh.into_iter().cloned());
                seen.extend(keys);
            }
            _ => self.seen_failures = Some((project.to_string(), keys.collect())),
        }
    }

    /// The failed sends found since the last call, to toast once each.
    pub fn take_fresh_failures(&mut self) -> Vec<DispatchFailure> {
        std::mem::take(&mut self.fresh_failures)
    }

    /// How many board reads have applied.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    // ── UI state ─────────────────────────────────────────────────────────────

    /// Select a card (`None` clears): only the old and the new card's lanes change.
    pub fn select(&mut self, id: Option<i64>) -> BoardChanges {
        if self.off_board != id {
            self.off_board = None;
        }
        if self.selected == id {
            return BoardChanges::default();
        }
        let old = std::mem::replace(&mut self.selected, id);
        self.patch_flags(&[old, id])
    }

    /// Open task `id` from elsewhere (a dependency link): select it, and keep it selected
    /// across reads when the board doesn't list it (the inspector still reads it).
    pub fn open(&mut self, id: i64) -> BoardChanges {
        let ch = self.select(Some(id));
        if self.task(id).is_none() {
            self.off_board = Some(id);
        }
        ch
    }

    /// What has to be turned on for task `id`'s card to show: the backlog toggle for a
    /// backlog task (never while the dispatch workflow is off: it has no backlog toggle),
    /// show done (and the Done lane expanded) for a finished one. Nothing for a task the
    /// board doesn't list.
    pub fn uncover(&self, id: i64) -> Uncover {
        let Some(t) = self.task(id) else {
            return Uncover::default();
        };
        match t.status {
            TaskStatus::Backlog => Uncover {
                backlog: !self.show_backlog && !self.workflow_off,
                ..Uncover::default()
            },
            TaskStatus::Done | TaskStatus::Cancelled => Uncover {
                done: !self.show_done,
                expand_done: self.done_collapsed,
                ..Uncover::default()
            },
            _ => Uncover::default(),
        }
    }

    pub fn set_show_done(&mut self, on: bool) -> BoardChanges {
        if self.show_done == on {
            return BoardChanges::default();
        }
        self.show_done = on;
        BoardChanges {
            board: true,
            ..BoardChanges::default()
        }
    }

    /// How the Ready lane sorts and filters its cards.
    pub fn ready_view(&self) -> &ReadyView {
        &self.ready_view
    }

    /// Sort and filter the Ready lane by `view`.
    pub fn set_ready_view(&mut self, view: ReadyView) -> BoardChanges {
        if self.ready_view == view {
            return BoardChanges::default();
        }
        self.ready_view = view;
        self.recompute()
    }

    /// The statuses the Ready lane's Show list offers: every one a Ready card has, plus
    /// every hidden one.
    pub fn ready_choices(&self) -> Vec<String> {
        let ready = self
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Ready)
            .map(|t| &t.task);
        status_choices(ready, &self.ready_view.hidden)
    }

    /// Show the backlog in the Open lane, or hide it.
    pub fn set_show_backlog(&mut self, on: bool) -> BoardChanges {
        if self.show_backlog == on {
            return BoardChanges::default();
        }
        self.show_backlog = on;
        self.recompute()
    }

    pub fn toggle_done_collapsed(&mut self) -> BoardChanges {
        self.done_collapsed = !self.done_collapsed;
        BoardChanges {
            done: true,
            ..BoardChanges::default()
        }
    }

    /// Set (or clear) the inline error.
    pub fn set_error(&mut self, e: Option<String>) -> BoardChanges {
        if self.error == e {
            return BoardChanges::default();
        }
        self.error = e;
        BoardChanges {
            board: true,
            ..BoardChanges::default()
        }
    }

    /// A board read for `project` failed. Its error shows only while that project is
    /// still the active one: a read issued before a switch says nothing about this board.
    pub fn read_failed(&mut self, project: Option<&str>, message: String) -> BoardChanges {
        if self.inputs.project.as_deref() != project {
            return BoardChanges::default();
        }
        self.set_error(Some(message))
    }

    /// A fresh inject: fly the card in on its row.
    pub fn set_fly_in(&mut self, fly: Option<FlyIn>) -> BoardChanges {
        if self.fly_in == fly {
            return BoardChanges::default();
        }
        self.fly_in = fly;
        self.recompute()
    }

    // ── Drag ─────────────────────────────────────────────────────────────────

    pub fn drag(&self) -> Option<&CardDragState> {
        self.drag.as_ref()
    }

    /// The sessions' states by worktree, and the ids of the cards sent and unclaimed.
    fn lane_parts(&self) -> (HashMap<String, SessionState>, HashSet<i64>) {
        let states = self
            .inputs
            .sessions
            .iter()
            .map(|(w, s)| (w.clone(), s.state))
            .collect();
        (states, sent_ids(&self.reservations))
    }

    /// Judge dropping task `t` on lane `key` with the rules' parts.
    fn judge_with(
        &self,
        t: &TaskWithDeps,
        key: &str,
        parts: &(HashMap<String, SessionState>, HashSet<i64>),
    ) -> Judgement {
        let ctx = LaneCtx {
            states: &parts.0,
            tasks: &self.tasks,
            sent: &parts.1,
        };
        judge_lane(t, key, !is_side_lane(key), self.in_pool(key), &ctx)
    }

    /// Each lane's decision for dropping `id` (`None` for a task not on the board).
    fn decisions_for(&self, id: i64) -> Option<HashMap<String, Decision>> {
        let t = self.task(id)?;
        let parts = self.lane_parts();
        let keys = self
            .inputs
            .worktree_names
            .iter()
            .map(String::as_str)
            .chain([OPEN_LANE, READY_LANE, DONE_LANE]);
        Some(
            keys.map(|k| (k.to_string(), self.judge_with(t, k, &parts).decision))
                .collect(),
        )
    }

    /// Pick up a card: every lane shows its decision. `None` for a terminal or backlog
    /// card, or one not on the board (none can be dragged).
    pub fn begin_drag(&mut self, id: i64) -> Option<BoardChanges> {
        let t = self.task(id)?;
        if t.status.is_terminal() || t.status == TaskStatus::Backlog {
            return None;
        }
        let decisions = self.decisions_for(id)?;
        let old = self.drag.as_ref().map(|d| d.id);
        self.drag = Some(CardDragState {
            id,
            decisions,
            over: None,
        });
        // A drag closes the card menu, as a press outside it would.
        let menu = self.menu.take();
        let ch = self.patch_flags(&[Some(id), old, menu]);
        Some(ch.merge(self.patch_decisions()))
    }

    /// The pointer is now over `key` (or no lane). Only the old and the new lane change:
    /// their `over` flag is patched in place.
    pub fn set_over(&mut self, key: Option<String>) -> BoardChanges {
        let Some(drag) = self.drag.as_mut() else {
            return BoardChanges::default();
        };
        if drag.over == key {
            return BoardChanges::default();
        }
        let old = std::mem::replace(&mut drag.over, key.clone());
        let mut ch = BoardChanges::default();
        for (k, on) in [(old, false), (key, true)] {
            let Some(k) = k else { continue };
            if k == OPEN_LANE {
                if let Some(l) = self.open.as_mut() {
                    l.over = on;
                    ch.open = true;
                }
            } else if k == READY_LANE {
                if let Some(l) = self.ready.as_mut() {
                    l.over = on;
                    ch.ready = true;
                }
            } else if let Some(r) = self.rows.iter_mut().find(|r| r.key == k) {
                r.over = on;
                ch.rows.insert(k);
            }
        }
        ch
    }

    /// Where the card would land now: the lane under the pointer, its decision, and the
    /// card.
    pub fn drop_target(&self) -> Option<(String, Decision, i64)> {
        let d = self.drag.as_ref()?;
        let key = d.over.clone()?;
        let decision = *d.decisions.get(&key)?;
        Some((key, decision, d.id))
    }

    /// The drag is over (dropped or cancelled): every lane loses its decision.
    pub fn end_drag(&mut self) -> BoardChanges {
        let Some(d) = self.drag.take() else {
            return BoardChanges::default();
        };
        self.patch_flags(&[Some(d.id)])
            .merge(self.patch_decisions())
    }

    /// Each lane's decision and `over` from the drag as it is now, patched in place.
    fn patch_decisions(&mut self) -> BoardChanges {
        let drag = self.drag.as_ref();
        let decision = |key: &str| drag.and_then(|d| d.decisions.get(key).copied());
        let over = |key: &str| drag.is_some_and(|d| d.over.as_deref() == Some(key));
        let mut ch = BoardChanges::default();
        for r in &mut self.rows {
            let (d, o) = (decision(&r.key), over(&r.key));
            if (r.decision, r.over) != (d, o) {
                (r.decision, r.over) = (d, o);
                ch.rows.insert(r.key.to_string());
            }
        }
        for (lane, changed) in [
            (&mut self.open, &mut ch.open),
            (&mut self.ready, &mut ch.ready),
            (&mut self.done, &mut ch.done),
        ] {
            if let Some(l) = lane.as_mut() {
                let (d, o) = (decision(&l.key), over(&l.key));
                if (l.decision, l.over) != (d, o) {
                    (l.decision, l.over) = (d, o);
                    *changed = true;
                }
            }
        }
        ch
    }

    /// The flags of cards `ids` from the store as it is now, patched in place: only the
    /// lanes holding one of them get a new slice, and only those change.
    fn patch_flags(&mut self, ids: &[Option<i64>]) -> BoardChanges {
        let (sel, drag, menu) = (self.selected, self.drag.as_ref().map(|d| d.id), self.menu);
        let touched = |c: &CardView| ids.contains(&Some(c.content.id));
        let patch = |cards: &mut Cards| -> bool {
            let stale = |c: &CardView| touched(c) && c.flags != flags_for(c.id, sel, drag, menu);
            if !cards.iter().any(stale) {
                return false;
            }
            *cards = cards
                .iter()
                .map(|c| CardView {
                    content: c.content.clone(),
                    flags: flags_for(c.id, sel, drag, menu),
                })
                .collect();
            true
        };
        let mut ch = BoardChanges::default();
        for r in &mut self.rows {
            if patch(&mut r.cards) {
                ch.rows.insert(r.key.to_string());
            }
        }
        if let Some(l) = self.open.as_mut() {
            ch.open = patch(&mut l.cards);
        }
        if let Some(l) = self.ready.as_mut() {
            ch.ready = patch(&mut l.cards);
        }
        if let Some(l) = self.done.as_mut() {
            ch.done = patch(&mut l.cards);
        }
        ch
    }

    /// What dropping (or picking) `id` on lane `key` would do now, from the board and
    /// the sessions as they are: a menu built earlier may have gone stale.
    pub fn decision(&self, id: i64, key: &str) -> Option<Decision> {
        self.judge(id, key).map(|j| j.decision)
    }

    /// [`Self::decision`] with the reason for a refusal.
    pub fn judge(&self, id: i64, key: &str) -> Option<Judgement> {
        let t = self.task(id)?;
        Some(self.judge_with(t, key, &self.lane_parts()))
    }

    // ── Dispatch menu ────────────────────────────────────────────────────────

    pub fn menu(&self) -> Option<i64> {
        self.menu
    }

    /// Open the "Dispatch to…" menu on a card (`None` closes it): only the old and the
    /// new card's lanes change.
    pub fn set_menu(&mut self, id: Option<i64>) -> BoardChanges {
        if self.menu == id {
            return BoardChanges::default();
        }
        let old = std::mem::replace(&mut self.menu, id);
        self.patch_flags(&[old, id])
    }

    /// The menu for a card, from its state, the rail's worktrees and sessions, and the
    /// dispatch pool.
    pub fn menu_model(&self, id: i64) -> Option<DispatchMenuModel> {
        let t = self.task(id)?;
        let parts = self.lane_parts();
        let ctx = LaneCtx {
            states: &parts.0,
            tasks: &self.tasks,
            sent: &parts.1,
        };
        let mut model = dispatch_menu_targets(
            t,
            &self.shown(id),
            &self.inputs.worktree_names,
            self.pool.as_deref(),
            &ctx,
        );
        // The auto-pick and Ready are the fork's dispatch workflow.
        if self.workflow_off {
            model.auto = false;
            model.ready = false;
        }
        Some(model)
    }

    // ── Ready cards' PRs ─────────────────────────────────────────────────────

    /// The PRs to look up now, if any: those of the Ready cards, unless the same set was asked for less than [`PR_LOOKUP_GAP`] before
    /// `now`. Asking marks them asked at `now`.
    pub fn pr_lookup(&mut self, now: Instant) -> Option<Vec<String>> {
        let urls = watched_pr_urls(self.tasks.iter().map(|t| &t.task));
        if urls.is_empty() {
            self.pr_asked = None;
            return None;
        }
        if let Some((asked, at)) = &self.pr_asked {
            if *asked == urls && now.saturating_duration_since(*at) < PR_LOOKUP_GAP {
                return None;
            }
        }
        self.pr_asked = Some((urls.clone(), now));
        Some(urls)
    }

    /// A lookup of `urls` came back with `found` (a PR that couldn't be read is left out,
    /// and keeps its last state).
    pub fn set_pr_statuses(&mut self, urls: &[String], found: Vec<PrStatus>) -> BoardChanges {
        let mut changed = false;
        for s in found {
            if urls.contains(&s.url) && self.pr_statuses.get(&s.url) != Some(&s) {
                self.pr_statuses.insert(s.url.clone(), s);
                changed = true;
            }
        }
        if changed {
            self.recompute()
        } else {
            BoardChanges::default()
        }
    }

    /// The live state of the PR at `url`, as last looked up.
    #[cfg(test)]
    pub fn pr_status(&self, url: &str) -> Option<&PrStatus> {
        self.pr_statuses.get(url)
    }

    /// The Ready cards whose wait has moved on with their PR (a CI Playtest whose PR
    /// reached the merge queue now waits on the Merge), with what they wait on now. A
    /// card with a call in flight is left for the next look.
    pub fn pending_moves(&self) -> Vec<(i64, Pending)> {
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Ready && !self.inflight.contains(&t.id))
            .filter_map(|t| {
                let status = self.pr_statuses.get(t.pr_url.as_deref()?)?;
                let pending = t.pending.as_deref().and_then(Pending::parse);
                follow_pending(pending, status).map(|p| (t.id, p))
            })
            .collect()
    }

    // ── Tag filter ───────────────────────────────────────────────────────────

    #[cfg(test)]
    pub fn filter(&self) -> &[String] {
        &self.filter
    }

    /// Select a tag, or deselect it.
    pub fn toggle_tag(&mut self, tag: &str) -> BoardChanges {
        match self.filter.iter().position(|t| t == tag) {
            Some(i) => {
                self.filter.remove(i);
            }
            None => self.filter.push(tag.to_string()),
        }
        self.recompute()
    }

    pub fn clear_filter(&mut self) -> BoardChanges {
        if self.filter.is_empty() {
            return BoardChanges::default();
        }
        self.filter.clear();
        self.recompute()
    }

    // ── Derivation ───────────────────────────────────────────────────────────

    /// Rebuild the lanes and every row's props; report what changed.
    pub fn recompute(&mut self) -> BoardChanges {
        // The fly-in ends when its card leaves `open` (the agent claimed it) or goes.
        if let Some(f) = &self.fly_in {
            let open = self
                .task(f.id)
                .is_some_and(|t| t.status == TaskStatus::Open);
            if !open {
                self.fly_in = None;
            }
        }
        let (states, _) = self.lane_parts();
        self.shown = card_states(
            &self.tasks,
            &self.backlog,
            &self.inputs.worktree_names,
            &states,
            &self.reservations,
            &self.failures,
            self.pool.as_deref(),
        );
        let lanes = if self.show_backlog() && !self.backlog.is_empty() {
            let all: Vec<TaskWithDeps> = self.tasks.iter().chain(&self.backlog).cloned().collect();
            build_lanes(
                &all,
                &self.inputs.worktree_names,
                &self.inputs.sessions,
                true,
            )
        } else {
            build_lanes(
                &self.tasks,
                &self.inputs.worktree_names,
                &self.inputs.sessions,
                false,
            )
        };
        let can_dispatch = self.can_dispatch();
        // A drag in flight follows the board: its decisions are worked out again from
        // the card as it is now (gone: no lane takes it).
        if let Some(id) = self.drag.as_ref().map(|d| d.id) {
            let decisions = self.decisions_for(id).unwrap_or_default();
            if let Some(d) = self.drag.as_mut() {
                d.decisions = decisions;
            }
        }
        let drag = self.drag.as_ref();
        let decision = |key: &str| drag.and_then(|d| d.decisions.get(key).copied());
        let over = |key: &str| drag.is_some_and(|d| d.over.as_deref() == Some(key));
        // The contents built last time, by card: reused when they would show the same.
        let old: HashMap<i64, &Rc<CardContent>> = self
            .lanes_cards()
            .flat_map(|cards| cards.iter())
            .map(|c| (c.content.id, &c.content))
            .collect();
        // A lane's cards; its last slice when every card is the same.
        let cards = |lane: &Lane, tasks: &[TaskWithDeps], last: Option<&Cards>| -> Cards {
            let c = CardContext {
                lane_key: &lane.key,
                worktree_lane: lane.kind == LaneKind::Worktree,
                fly_in: self.fly_in.as_ref(),
                actor: self.inputs.actor.is_some(),
                can_dispatch,
            };
            let built: Vec<CardView> = tasks
                .iter()
                .map(|t| {
                    let open = Shown::Open;
                    let shown = self.shown.get(&t.id).unwrap_or(&open);
                    let fly = fly_for(t, &c);
                    let pr = t.pr_url.as_deref().and_then(|u| self.pr_statuses.get(u));
                    // Mark Done on a merged Ready card is the fork's dispatch workflow's.
                    let merged = !self.workflow_off && pr.is_some_and(pr_merged);
                    let state = card_state(t, &c, shown).with_merged_pr(merged);
                    let content = match old.get(&t.id) {
                        Some(o) if o.matches_with_pr(t, state, shown, fly, pr) => Rc::clone(o),
                        _ => Rc::new(CardContent::with_pr(t, state, shown, fly, pr)),
                    };
                    CardView {
                        content,
                        flags: self.flags(t.id),
                    }
                })
                .collect();
            match last {
                Some(l) if **l == *built => l.clone(),
                _ => built.into(),
            }
        };
        let text = |last: Option<&SharedString>, s: &str| match last {
            Some(l) if **l == *s => l.clone(),
            _ => SharedString::from(s.to_string()),
        };
        let list = |last: Option<&Rc<[String]>>, v: Vec<String>| -> Rc<[String]> {
            match last {
                Some(l) if **l == *v => l.clone(),
                _ => v.into(),
            }
        };
        let mut open = None;
        let mut ready = None;
        let mut done = None;
        let mut pruned = None;
        let mut rows = Vec::with_capacity(lanes.len());
        for lane in &lanes {
            match lane.kind {
                LaneKind::Unassigned => {
                    // The tag filter narrows the Open lane only; the chip counts what shows.
                    let tags = available_tags(&lane.tasks);
                    let active = active_selection(&self.filter, &tags);
                    let shown = filter_tasks_by_tags(&lane.tasks, &active);
                    if active.len() != self.filter.len() {
                        pruned = Some(active.clone());
                    }
                    let last = self.open.as_ref();
                    open = Some(SideLane {
                        key: text(last.map(|l| &l.key), &lane.key),
                        label: text(last.map(|l| &l.label), &lane.label),
                        status: text(last.map(|l| &l.status), &lane_status_text(lane)),
                        count: shown.len(),
                        cards: cards(lane, &shown, last.map(|l| &l.cards)),
                        decision: decision(&lane.key),
                        over: over(&lane.key),
                        tags: list(last.map(|l| &l.tags), tags),
                        selected_tags: list(last.map(|l| &l.selected_tags), active),
                        // The toggle is the fork's dispatch workflow's.
                        backlog: (!self.workflow_off)
                            .then_some((self.show_backlog, self.backlog.len())),
                        ready_sort: None,
                    });
                }
                // Without the workflow, Ready shows only while it holds cards, so they
                // can be moved out.
                LaneKind::Ready if self.workflow_off && lane.count == 0 => {}
                LaneKind::Ready => {
                    // The sort and status filter; the chip counts what shows.
                    let view = &self.ready_view;
                    let shown = apply_ready_view(&lane.tasks, view);
                    let last = self.ready.as_ref();
                    let title = view.title();
                    ready = Some(SideLane {
                        key: text(last.map(|l| &l.key), &lane.key),
                        label: text(last.map(|l| &l.label), &lane.label),
                        status: text(last.map(|l| &l.status), &lane_status_text(lane)),
                        count: shown.len(),
                        cards: cards(lane, &shown, last.map(|l| &l.cards)),
                        decision: decision(&lane.key),
                        over: over(&lane.key),
                        ready_sort: Some((
                            text(
                                last.and_then(|l| l.ready_sort.as_ref()).map(|(t, _)| t),
                                &title,
                            ),
                            view.filtering(),
                        )),
                        ..SideLane::default()
                    });
                }
                LaneKind::Done => {
                    let last = self.done.as_ref();
                    done = Some(SideLane {
                        key: text(last.map(|l| &l.key), &lane.key),
                        label: text(last.map(|l| &l.label), &lane.label),
                        status: text(last.map(|l| &l.status), &lane_status_text(lane)),
                        count: lane.count,
                        cards: cards(lane, &lane.tasks, last.map(|l| &l.cards)),
                        decision: decision(&lane.key),
                        ..SideLane::default()
                    });
                }
                LaneKind::Worktree => rows.push(RowProps {
                    key: text(self.row(&lane.key).map(|r| &r.key), &lane.key),
                    label: text(self.row(&lane.key).map(|r| &r.label), &lane.label),
                    state: lane.state(),
                    status: text(
                        self.row(&lane.key).map(|r| &r.status),
                        &row_status_text(lane, self.in_pool(&lane.key)),
                    ),
                    in_pool: self.in_pool(&lane.key),
                    empty_offline: lane.is_empty_offline,
                    cards: cards(lane, &lane.tasks, self.row(&lane.key).map(|r| &r.cards)),
                    flash: self.fly_in.as_ref().is_some_and(|f| f.worktree == lane.key),
                    last: false,
                    decision: decision(&lane.key),
                    over: over(&lane.key),
                    current: self.inputs.actor.as_deref() == Some(lane.key.as_str()),
                }),
            }
        }
        // A selected tag that left the lane is forgotten, so it can't come back by
        // itself when a card carrying it returns.
        if let Some(active) = pruned {
            self.filter = active;
        }
        if let Some(r) = rows.last_mut() {
            r.last = true;
        }
        let mut ch = BoardChanges {
            list: rows.len() != self.rows.len()
                || rows.iter().zip(&self.rows).any(|(a, b)| a.key != b.key),
            open: open != self.open,
            ready: ready != self.ready,
            done: done != self.done,
            ..BoardChanges::default()
        };
        for r in &rows {
            if self.row(&r.key) != Some(r) {
                ch.rows.insert(r.key.to_string());
            }
        }
        self.open = open;
        self.ready = ready;
        self.done = done;
        self.rows = rows;
        ch
    }
}

/// The least time between two lookups of the same Ready cards' PRs.
pub const PR_LOOKUP_GAP: Duration = Duration::from_secs(30);

/// A project's board besides its tasks and reservations, cached for a switch back.
#[derive(Clone, Debug, Default)]
struct Extras {
    backlog: Vec<TaskWithDeps>,
    failures: Vec<DispatchFailure>,
    pool: Option<Vec<String>>,
    workflow_off: bool,
}

/// A failed send's identity: its task, lane and time.
pub type FailureKey = (i64, String, String);

fn failure_key(f: &DispatchFailure) -> FailureKey {
    (f.task_id, f.worktree.clone(), f.at.clone())
}

/// The failures in `now` not in `seen` (`newFailures`), so each failed send is toasted
/// once, the auto-send's included.
pub fn new_failures<'a>(
    seen: &HashSet<FailureKey>,
    now: &'a [DispatchFailure],
) -> Vec<&'a DispatchFailure> {
    now.iter()
        .filter(|f| !seen.contains(&failure_key(f)))
        .collect()
}

/// A card's flags from the selected card, the dragged card and the menu's card.
fn flags_for(
    id: i64,
    selected: Option<i64>,
    dragging: Option<i64>,
    menu: Option<i64>,
) -> CardFlags {
    CardFlags {
        selected: selected == Some(id),
        dragging: dragging == Some(id),
        menu_open: menu == Some(id),
    }
}

/// The board inputs from the rail's snapshot: only the active project's, once its
/// worktrees are loaded.
pub fn board_inputs(
    active: Option<&str>,
    ready: bool,
    worktrees: &[String],
    sessions: &[WorktreeSession],
    actor: Option<&str>,
) -> BoardInputs {
    let Some(project) = active.filter(|_| ready) else {
        return BoardInputs::default();
    };
    BoardInputs {
        project: Some(project.to_string()),
        worktree_names: worktrees.to_vec(),
        sessions: sessions
            .iter()
            .filter(|s| s.project == project)
            .map(|s| (s.worktree.clone(), s.clone()))
            .collect(),
        actor: actor.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::card::{Phase, MARK_DONE, PR};
    use keitora_surfaces::tasks::{Priority, StatusTone, Task};

    fn session(project: &str, wt: &str, state: SessionState) -> WorktreeSession {
        serde_json::from_value(serde_json::json!({
            "project": project, "worktree": wt, "state": state,
        }))
        .unwrap()
    }

    fn task(id: i64, status: TaskStatus, assigned: Option<&str>) -> TaskWithDeps {
        let mut t = Task::new(id, &format!("task {id}"), status);
        t.assigned_to = assigned.map(str::to_string);
        TaskWithDeps::new(t)
    }

    fn inputs(project: &str, actor: Option<&str>) -> BoardInputs {
        board_inputs(
            Some(project),
            true,
            &["main".to_string(), "alpha".into(), "bravo".into()],
            &[
                session(project, "main", SessionState::Busy),
                session(project, "alpha", SessionState::Idle),
                session("other-proj", "bravo", SessionState::Idle),
            ],
            actor,
        )
    }

    fn snap(project: &str, tasks: Vec<TaskWithDeps>) -> BoardSnapshot {
        BoardSnapshot {
            project: project.into(),
            tasks,
            reservations: Vec::new(),
            ..Default::default()
        }
    }

    fn loaded(project: &str, tasks: Vec<TaskWithDeps>) -> BoardStore {
        let mut s = BoardStore::new(false);
        s.set_inputs(inputs(project, Some("main")));
        s.apply_snapshot(snap(project, tasks)).unwrap();
        s
    }

    impl BoardStore {
        /// The Done lane whether or not show done is on.
        fn done_lane_any(&self) -> &SideLane {
            self.done.as_ref().unwrap()
        }
    }

    fn row_ids(s: &BoardStore, key: &str) -> Vec<i64> {
        s.row(key).unwrap().cards.iter().map(|c| c.id).collect()
    }

    #[test]
    fn inputs_keep_only_the_active_projects_sessions_and_wait_for_ready() {
        let i = inputs("proj", Some("main"));
        assert_eq!(i.project.as_deref(), Some("proj"));
        assert_eq!(
            i.sessions.len(),
            2,
            "the other project's session is left out"
        );
        assert_eq!(
            board_inputs(Some("proj"), false, &[], &[], Some("main")),
            BoardInputs::default()
        );
    }

    fn ready_task(id: i64, pending: &str, pr: &str) -> TaskWithDeps {
        let mut t = task(id, TaskStatus::Ready, None);
        t.task.pending = Some(pending.into());
        t.task.pr_url = Some(pr.into());
        t.task.last_worktree = Some("alpha".into());
        t
    }

    fn pr(url: &str, merge: &str, ci: &str) -> PrStatus {
        PrStatus {
            url: url.into(),
            merge: merge.into(),
            ci: ci.into(),
        }
    }

    const PR1: &str = "https://github.com/me/proj/pull/1";

    #[test]
    fn ready_cards_sit_in_the_ready_lane_and_take_drops() {
        let mut s = loaded(
            "proj",
            vec![
                ready_task(1, "merge", PR1),
                task(2, TaskStatus::Active, Some("alpha")),
            ],
        );
        let ready = s.ready_lane().unwrap();
        assert_eq!(ready.cards.iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
        assert_eq!(&*ready.label, "Ready");
        assert_eq!(
            s.shown(1).clone(),
            Shown::Ready {
                from: Some("alpha".into()),
                pending: Some("merge".into()),
            }
        );
        assert_eq!(s.content(1).state.phase, Phase::Ready);
        s.begin_drag(2).unwrap();
        assert_eq!(s.decision(2, READY_LANE), Some(Decision::Ready));
        let ch = s.set_over(Some(READY_LANE.into()));
        assert!(ch.ready && s.ready_lane().unwrap().over);
        assert_eq!(
            s.drop_target(),
            Some((READY_LANE.into(), Decision::Ready, 2))
        );
    }

    #[test]
    fn ready_prs_are_looked_up_no_sooner_than_the_gap() {
        let mut s = loaded("proj", vec![ready_task(1, "merge", PR1)]);
        let t0 = Instant::now();
        assert_eq!(s.pr_lookup(t0), Some(vec![PR1.to_string()]));
        assert_eq!(s.pr_lookup(t0 + Duration::from_secs(5)), None);
        assert_eq!(s.pr_lookup(t0 + PR_LOOKUP_GAP), Some(vec![PR1.to_string()]));
        // Nothing to watch: nothing to look up.
        let mut idle = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        assert_eq!(idle.pr_lookup(t0), None);
    }

    /// The Ready lane follows its view: hidden statuses are left out (the chip counts
    /// what shows), and "by status" orders the rest by what each card waits on.
    #[test]
    fn the_ready_lane_sorts_and_filters_by_status() {
        use crate::board::ready_view::{ReadySort, NO_STATUS};
        let mut none = task(3, TaskStatus::Ready, None);
        none.task.last_worktree = Some("alpha".into());
        let mut s = loaded(
            "proj",
            vec![
                ready_task(1, "merge", PR1),
                ready_task(2, "planning", PR1),
                none,
            ],
        );
        let ids = |s: &BoardStore| -> Vec<i64> {
            s.ready_lane().unwrap().cards.iter().map(|c| c.id).collect()
        };
        let before = ids(&s);
        let lane = s.ready_lane().unwrap();
        assert_eq!(
            lane.ready_sort,
            Some(("Sort Ready: Priority".into(), false))
        );
        assert_eq!(s.ready_choices(), ["planning", "merge", NO_STATUS]);
        s.set_ready_view(ReadyView {
            sort: ReadySort::Status,
            hidden: vec![],
        });
        assert_eq!(ids(&s), [2, 1, 3]);
        let ch = s.set_ready_view(ReadyView {
            sort: ReadySort::Status,
            hidden: vec!["merge".into()],
        });
        assert!(ch.ready);
        let lane = s.ready_lane().unwrap();
        assert_eq!(ids(&s), [2, 3]);
        assert_eq!(lane.count, 2);
        assert!(lane.filtered());
        assert_eq!(
            lane.ready_sort,
            Some(("Sort Ready: By status · 1 status hidden".into(), true))
        );
        // The hidden status stays listed, so it can be turned back on.
        assert_eq!(s.ready_choices(), ["planning", "merge", NO_STATUS]);
        s.set_ready_view(ReadyView::default());
        assert_eq!(ids(&s), before);
        // Only the Ready lane has the button.
        assert_eq!(s.open_lane().unwrap().ready_sort, None);
    }

    #[test]
    fn a_looked_up_pr_shows_on_its_ready_card() {
        let mut s = loaded("proj", vec![ready_task(1, "merge", PR1)]);
        let c = s.content(1);
        assert_eq!(c.note.as_deref(), Some("Merge · from @alpha"));
        assert_eq!(c.chip.as_ref().map(|(t, _)| &**t), Some("Merge"));
        assert_eq!(c.chip_tone, Some(StatusTone::Green));
        let urls = [PR1.to_string()];
        let ch = s.set_pr_statuses(&urls, vec![pr(PR1, "tests_failing", "no_ci_push")]);
        assert!(ch.ready);
        // The PR's state takes the step's place in the chip, in its color.
        let c = s.content(1);
        assert_eq!(c.note.as_deref(), Some("Merge · from @alpha"));
        assert_eq!(c.chip.as_ref().map(|(t, _)| &**t), Some("Tests Failing"));
        assert_eq!(c.chip_tone, Some(StatusTone::Red));
        // The same state again changes nothing.
        let again = s.set_pr_statuses(&urls, vec![pr(PR1, "tests_failing", "no_ci_push")]);
        assert!(again.is_empty());
        assert!(s.pr_status(PR1).is_some());
    }

    #[test]
    fn a_pr_lookup_runs_only_with_prs_to_look_up_and_a_failed_one_keeps_the_last() {
        use crate::board::controller::{BoardDone, BoardIntent};
        let mut s = loaded("proj", vec![ready_task(1, "merge", PR1)]);
        assert!(!s.begin(&BoardIntent::PrStatuses { urls: vec![] }).run);
        let urls = vec![PR1.to_string()];
        assert!(s.begin(&BoardIntent::PrStatuses { urls: urls.clone() }).run);
        let ok = BoardDone::PrStatuses(Ok(vec![pr(PR1, "queued", "building")]));
        s.settle(BoardIntent::PrStatuses { urls: urls.clone() }, ok);
        let failed = BoardDone::PrStatuses(Err(keitora_surfaces::BackendError::Failed(
            "gh: offline".into(),
        )));
        let f = s.settle(BoardIntent::PrStatuses { urls }, failed);
        assert!(f.changes.is_empty() && f.notices.is_empty());
        assert_eq!(s.pr_status(PR1).map(|p| p.merge.as_str()), Some("queued"));
    }

    #[test]
    fn a_ci_playtest_whose_pr_is_queued_moves_on_to_merge() {
        let mut s = loaded(
            "proj",
            vec![
                ready_task(1, "ci_playtest", PR1),
                ready_task(2, "merge", PR1),
            ],
        );
        assert!(s.pending_moves().is_empty(), "nothing looked up yet");
        s.set_pr_statuses(&[PR1.to_string()], vec![pr(PR1, "queued", "building")]);
        assert_eq!(s.pending_moves(), [(1, Pending::Merge)]);
    }

    #[test]
    fn a_merged_ready_card_offers_mark_done_in_place_of_dispatch() {
        use crate::board::controller::{BoardDone, BoardIntent};
        use keitora_surfaces::tasks::{DoneResult, MergedDoneResult, ParkOutcome};
        let mut s = loaded("proj", vec![ready_task(1, "editor_playtest", PR1)]);
        // Every Ready card's PR is followed, whatever it waits on.
        assert_eq!(s.pr_lookup(Instant::now()), Some(vec![PR1.to_string()]));
        let card = |s: &BoardStore| s.ready_lane().unwrap().cards[0].clone();
        assert!(!card(&s).state.mark_done);
        s.set_pr_statuses(&[PR1.to_string()], vec![pr(PR1, "merged", "no_ci_push")]);
        let c = card(&s);
        assert!(c.state.mark_done && !c.state.dispatch);
        assert_eq!(c.buttons(), [MARK_DONE, PR]);
        // Marked done: the toast says the worktree was parked.
        let intent = BoardIntent::MarkMergedDone { id: 1 };
        assert!(s.begin(&intent).run);
        assert!(!s.begin(&intent).run, "one call at a time");
        let done = MergedDoneResult {
            done: DoneResult {
                task: task(1, TaskStatus::Done, None).task,
                unblocked: Vec::new(),
            },
            worktree: Some("alpha".into()),
            park: Some(ParkOutcome::Parked {
                branch: "llm/me/alpha-parking".into(),
            }),
        };
        let f = s.settle(intent, BoardDone::MergedDone(Ok(Box::new(done))));
        assert!(f.reload && !s.in_flight(1));
        assert_eq!(
            f.notices[0].toast().body,
            "Marked #1 done and parked @alpha"
        );
        // With the fork's dispatch workflow off, a merged card offers no Mark Done.
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![ready_task(1, "editor_playtest", PR1)],
            dispatch_workflow_off: true,
            ..Default::default()
        })
        .unwrap();
        assert!(!card(&s).state.mark_done);
    }

    impl BoardStore {
        /// The content of card `id`, wherever it is drawn.
        fn content(&self, id: i64) -> Rc<CardContent> {
            self.lanes_cards()
                .flat_map(|cards| cards.iter())
                .find(|c| c.id == id)
                .map(|c| c.content.clone())
                .unwrap()
        }
    }

    #[test]
    fn a_snapshot_builds_one_row_per_worktree_and_the_side_lanes() {
        let s = loaded(
            "proj",
            vec![
                task(1, TaskStatus::Open, None),
                task(2, TaskStatus::Active, Some("main")),
                task(3, TaskStatus::Done, Some("main")),
            ],
        );
        assert!(s.loaded());
        let keys: Vec<_> = s.rows().iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["main", "alpha", "bravo"]);
        assert_eq!(row_ids(&s, "main"), [2]);
        assert_eq!(s.open_lane().unwrap().count, 1);
        assert!(s.done_lane().is_none(), "Done shows only with show done on");
        assert!(s.row("bravo").unwrap().empty_offline);
        assert_eq!(s.row("main").unwrap().state, SessionState::Busy);
    }

    #[test]
    fn a_snapshot_stamped_with_another_project_is_dropped() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        assert!(s
            .apply_snapshot(snap("other-proj", vec![task(9, TaskStatus::Open, None)]))
            .is_none());
        assert_eq!(s.tasks().len(), 1);
        assert_eq!(s.tasks()[0].id, 1);
    }

    #[test]
    fn a_switch_back_seeds_from_the_cache() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        s.select(Some(1));
        let ch = s.set_inputs(inputs("other-proj", Some("main")));
        assert!(ch.project && ch.board);
        assert!(s.tasks().is_empty(), "an unseen project starts empty");
        assert!(!s.loaded());
        assert_eq!(
            s.selected(),
            None,
            "the selection belongs to the old project"
        );
        s.apply_snapshot(snap("other-proj", vec![task(5, TaskStatus::Open, None)]))
            .unwrap();
        s.set_inputs(inputs("proj", Some("main")));
        assert_eq!(s.tasks()[0].id, 1, "seeded at once from the cache");
        assert!(
            !s.loaded(),
            "but not counted as loaded until the fresh read lands"
        );
    }

    #[test]
    fn a_switch_back_is_not_loaded_until_its_own_read_lands() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        s.set_inputs(inputs("other-proj", Some("main")));
        s.set_inputs(inputs("proj", Some("main")));
        assert!(!s.loaded(), "the old read was for an earlier visit");
        let ch = s
            .apply_snapshot(snap("proj", vec![task(1, TaskStatus::Open, None)]))
            .unwrap();
        assert!(s.loaded());
        assert!(ch.board, "the first read of a visit redraws the header");
    }

    #[test]
    fn a_snapshot_that_applies_clears_the_error() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        s.set_error(Some("boom".into()));
        assert!(s.apply_snapshot(snap("other-proj", vec![])).is_none());
        assert_eq!(s.error(), Some("boom"), "a dropped read leaves it");
        let ch = s
            .apply_snapshot(snap("proj", vec![task(1, TaskStatus::Open, None)]))
            .unwrap();
        assert_eq!(s.error(), None);
        assert!(ch.board);
    }

    #[test]
    fn a_failed_read_for_another_project_is_ignored() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        assert!(s.read_failed(Some("other-proj"), "boom".into()).is_empty());
        assert_eq!(s.error(), None);
        assert!(s.read_failed(Some("proj"), "boom".into()).board);
        assert_eq!(s.error(), Some("boom"));
    }

    #[test]
    fn a_decision_follows_the_sessions_as_they_are_now() {
        let mut s = drag_board();
        assert_eq!(s.decision(1, "alpha"), Some(Decision::Dispatch));
        assert_eq!(s.decision(1, "main"), Some(Decision::Queue));
        assert_eq!(s.decision(2, "open"), Some(Decision::Release));
        assert_eq!(s.decision(99, "alpha"), None);
        let mut i = inputs("proj", Some("main"));
        i.sessions.get_mut("alpha").unwrap().state = SessionState::Offline;
        s.set_inputs(i);
        // An offline lane takes the card as pending.
        assert_eq!(s.decision(1, "alpha"), Some(Decision::Queue));
    }

    #[test]
    fn unchanged_inputs_change_nothing() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        assert!(s.set_inputs(inputs("proj", Some("main"))).is_empty());
        assert!(s
            .apply_snapshot(snap("proj", vec![task(1, TaskStatus::Open, None)]))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_task_change_marks_only_its_row() {
        let mut s = loaded(
            "proj",
            vec![
                task(1, TaskStatus::Open, Some("main")),
                task(2, TaskStatus::Open, Some("alpha")),
            ],
        );
        let ch = s
            .apply_snapshot(snap(
                "proj",
                vec![
                    task(1, TaskStatus::Open, Some("main")),
                    task(2, TaskStatus::Active, Some("alpha")),
                ],
            ))
            .unwrap();
        assert_eq!(ch.rows, BTreeSet::from(["alpha".to_string()]));
        assert!(!ch.list && !ch.board && !ch.open && !ch.done);
    }

    #[test]
    fn a_session_change_that_keeps_the_state_marks_nothing() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, Some("main"))]);
        let mut i = inputs("proj", Some("main"));
        i.sessions.get_mut("main").unwrap().last_heartbeat = "2026-10-16 12:00:00".into();
        let ch = s.set_inputs(i);
        assert!(ch.is_empty());
    }

    #[test]
    fn selection_marks_the_old_and_new_rows() {
        let mut s = loaded(
            "proj",
            vec![
                task(1, TaskStatus::Open, Some("main")),
                task(2, TaskStatus::Open, Some("alpha")),
                task(3, TaskStatus::Open, None),
            ],
        );
        let ch = s.select(Some(1));
        assert_eq!(ch.rows, BTreeSet::from(["main".to_string()]));
        let ch = s.select(Some(2));
        assert_eq!(
            ch.rows,
            BTreeSet::from(["alpha".to_string(), "main".to_string()])
        );
        let ch = s.select(Some(3));
        assert!(ch.open && ch.rows.contains("alpha"));
        assert!(s.open_lane().unwrap().cards[0].flags.selected);
        assert!(s.select(Some(3)).is_empty());
    }

    #[test]
    fn a_selected_task_that_goes_is_forgotten() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        s.select(Some(1));
        s.apply_snapshot(snap("proj", vec![])).unwrap();
        assert_eq!(s.selected(), None);
    }

    #[test]
    fn a_task_opened_off_the_board_stays_selected_across_reads() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        // #7 isn't on the board (archived): opened, it stays selected through a read.
        s.open(7);
        assert_eq!(s.selected(), Some(7));
        s.apply_snapshot(snap("proj", vec![task(1, TaskStatus::Open, None)]))
            .unwrap();
        assert_eq!(s.selected(), Some(7));
        // Selecting a card ends that: a later read no longer keeps #7.
        s.select(Some(1));
        s.select(Some(7));
        s.apply_snapshot(snap("proj", vec![task(1, TaskStatus::Open, None)]))
            .unwrap();
        assert_eq!(s.selected(), None);
        // A listed task opened is selected like a click.
        s.open(1);
        s.apply_snapshot(snap("proj", vec![])).unwrap();
        assert_eq!(s.selected(), None, "it went: forgotten");
    }

    #[test]
    fn uncover_turns_on_what_hides_a_card() {
        let mut s = BoardStore::new(false);
        s.set_inputs(inputs("proj", Some("main")));
        let mut sn = snap(
            "proj",
            vec![
                task(1, TaskStatus::Open, None),
                task(2, TaskStatus::Done, None),
                task(3, TaskStatus::Cancelled, None),
            ],
        );
        sn.backlog = vec![task(4, TaskStatus::Backlog, None)];
        s.apply_snapshot(sn.clone()).unwrap();
        let none = Uncover::default();
        assert_eq!(s.uncover(1), none);
        assert_eq!(s.uncover(9), none, "not on the board");
        assert_eq!(
            s.uncover(4),
            Uncover {
                backlog: true,
                ..none
            }
        );
        let done = Uncover { done: true, ..none };
        assert_eq!(s.uncover(2), done);
        assert_eq!(s.uncover(3), done);
        s.set_show_done(true);
        s.toggle_done_collapsed();
        assert_eq!(
            s.uncover(2),
            Uncover {
                expand_done: true,
                ..none
            }
        );
        s.set_show_backlog(true);
        assert_eq!(s.uncover(4), none);
        // Without the dispatch workflow there is no backlog toggle to turn on.
        s.set_show_backlog(false);
        sn.dispatch_workflow_off = true;
        s.apply_snapshot(sn).unwrap();
        assert_eq!(s.uncover(4), none);
    }

    #[test]
    fn the_fly_in_flashes_its_row_and_ends_when_the_card_leaves_open() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, Some("alpha"))]);
        let ch = s.set_fly_in(Some(FlyIn {
            id: 1,
            worktree: "alpha".into(),
        }));
        assert_eq!(ch.rows, BTreeSet::from(["alpha".to_string()]));
        assert!(s.row("alpha").unwrap().flash);
        assert_eq!(
            s.row("alpha").unwrap().cards[0].fly_in.as_deref(),
            Some("alpha")
        );
        s.apply_snapshot(snap(
            "proj",
            vec![task(1, TaskStatus::Active, Some("alpha"))],
        ))
        .unwrap();
        assert_eq!(s.fly_in(), None, "the agent's claim clears it");
        assert!(!s.row("alpha").unwrap().flash);
    }

    #[test]
    fn show_done_and_collapse_are_the_boards_own() {
        let mut s = loaded("proj", vec![task(3, TaskStatus::Done, None)]);
        assert!(s.done_lane().is_none());
        assert!(s.set_show_done(true).board);
        assert_eq!(s.done_lane().unwrap().count, 1);
        assert!(s.set_show_done(true).is_empty());
        assert!(!s.done_collapsed());
        assert!(s.toggle_done_collapsed().done);
        assert!(s.done_collapsed());
    }

    #[test]
    fn messages_report_a_change_only_when_they_change() {
        let mut s = BoardStore::new(false);
        assert!(s.set_error(Some("boom".into())).board);
        assert!(s.set_error(Some("boom".into())).is_empty());
        assert_eq!(s.error(), Some("boom"));
        assert!(s.set_error(None).board);
    }

    #[test]
    fn the_open_lane_counts_what_the_filter_shows() {
        let mut t1 = task(1, TaskStatus::Open, None);
        t1.task.tags = vec!["bug".into()];
        let mut s = loaded("proj", vec![t1, task(2, TaskStatus::Open, None)]);
        assert_eq!(s.open_lane().unwrap().count, 2);
        s.filter = vec!["bug".into()];
        s.recompute();
        assert_eq!(s.open_lane().unwrap().count, 1);
        // A selected tag that disappears no longer filters.
        s.filter = vec!["gone".into()];
        s.recompute();
        assert_eq!(s.open_lane().unwrap().count, 2);
    }

    fn drag_board() -> BoardStore {
        let mut blocked = task(4, TaskStatus::Open, None);
        blocked.blocked_by = vec![1];
        loaded(
            "proj",
            vec![
                task(1, TaskStatus::Open, None),
                task(2, TaskStatus::Open, Some("main")),
                task(3, TaskStatus::Active, Some("bravo")),
                blocked,
                task(5, TaskStatus::Done, None),
            ],
        )
    }

    #[test]
    fn a_drag_gives_every_lane_its_decision_once() {
        let mut s = drag_board();
        let ch = s.begin_drag(1).unwrap();
        // Every row's props change (their chips), and both side lanes.
        assert_eq!(ch.rows.len(), 3);
        assert!(ch.open && ch.done);
        let d = |s: &BoardStore, k: &str| s.row(k).unwrap().decision;
        // main is busy, alpha idle, bravo another project's (offline here: pending).
        assert_eq!(d(&s, "main"), Some(Decision::Queue));
        assert_eq!(d(&s, "alpha"), Some(Decision::Dispatch));
        assert_eq!(d(&s, "bravo"), Some(Decision::Queue));
        assert_eq!(
            s.open_lane().unwrap().decision,
            Some(Decision::Invalid),
            "an unassigned card has nothing to release"
        );
        assert_eq!(s.done_lane_any().decision, Some(Decision::Invalid));
        assert!(s.open_lane().unwrap().cards[0].flags.dragging);
        // The end clears every decision.
        let ch = s.end_drag();
        assert_eq!(ch.rows.len(), 3);
        assert!(s.rows().iter().all(|r| r.decision.is_none() && !r.over));
        assert!(!s.open_lane().unwrap().cards[0].flags.dragging);
        assert!(s.end_drag().is_empty());
    }

    #[test]
    fn refused_cards_are_invalid_everywhere_the_store_refuses() {
        let mut s = drag_board();
        // Pending on main: a retry there, a move to alpha (free) or bravo; Open releases.
        s.begin_drag(2).unwrap();
        let d = |s: &BoardStore, k: &str| s.row(k).unwrap().decision;
        assert_eq!(d(&s, "main"), Some(Decision::Queue));
        assert_eq!(d(&s, "alpha"), Some(Decision::Dispatch));
        assert_eq!(d(&s, "bravo"), Some(Decision::Queue));
        assert_eq!(s.open_lane().unwrap().decision, Some(Decision::Release));
        // Active, and blocked.
        for id in [3, 4] {
            s.begin_drag(id).unwrap();
            assert!(
                s.rows()
                    .iter()
                    .all(|r| r.decision == Some(Decision::Invalid)),
                "#{id}"
            );
        }
        // A terminal card, or one not on the board, can't be picked up.
        assert!(s.begin_drag(5).is_none());
        assert!(s.begin_drag(99).is_none());
    }

    #[test]
    fn hovering_changes_only_the_old_and_the_new_lane() {
        let mut s = drag_board();
        s.begin_drag(1).unwrap();
        let ch = s.set_over(Some("main".into()));
        assert_eq!(ch.rows, BTreeSet::from(["main".to_string()]));
        assert!(!ch.open && !ch.list && !ch.board);
        let ch = s.set_over(Some("alpha".into()));
        assert_eq!(
            ch.rows,
            BTreeSet::from(["alpha".to_string(), "main".to_string()])
        );
        assert!(s.row("alpha").unwrap().over && !s.row("main").unwrap().over);
        assert!(s.set_over(Some("alpha".into())).is_empty());
        let ch = s.set_over(Some("open".into()));
        assert!(ch.open && ch.rows.contains("alpha"));
        assert!(s.open_lane().unwrap().over);
        // Done is never marked; leaving every lane unmarks the last.
        let ch = s.set_over(Some("done".into()));
        assert!(ch.open && ch.rows.is_empty());
        assert_eq!(
            s.drop_target(),
            Some(("done".to_string(), Decision::Invalid, 1))
        );
        s.set_over(None);
        assert_eq!(s.drop_target(), None);
        // The patch is what a rebuild gives.
        s.set_over(Some("alpha".into()));
        let patched = s.rows().to_vec();
        s.recompute();
        assert_eq!(s.rows(), patched.as_slice());
    }

    /// Every lane as it stands, to compare a patch with a rebuild.
    fn lanes(s: &BoardStore) -> (Vec<RowProps>, Option<SideLane>, Option<SideLane>) {
        (s.rows().to_vec(), s.open.clone(), s.done.clone())
    }

    #[test]
    fn flag_patches_are_what_a_rebuild_gives() {
        let mut s = drag_board();
        let steps: [fn(&mut BoardStore) -> BoardChanges; 6] = [
            |s| s.select(Some(2)),
            |s| s.set_menu(Some(1)),
            |s| s.select(Some(1)),
            |s| s.begin_drag(4).unwrap(),
            |s| s.end_drag(),
            |s| s.set_menu(Some(2)),
        ];
        for (i, step) in steps.iter().enumerate() {
            let ch = step(&mut s);
            assert!(!ch.is_empty(), "step {i} changed something");
            let patched = lanes(&s);
            let rebuilt = s.recompute();
            assert!(
                rebuilt.is_empty(),
                "step {i}: a rebuild finds nothing to change"
            );
            assert_eq!(lanes(&s), patched, "step {i}");
        }
    }

    #[test]
    fn a_selection_touches_only_the_lanes_of_its_cards() {
        let mut s = drag_board();
        let before = lanes(&s);
        let ch = s.select(Some(2));
        assert_eq!(ch.rows, BTreeSet::from(["main".to_string()]));
        assert!(!ch.open && !ch.done);
        let after = lanes(&s);
        for (a, b) in before.0.iter().zip(&after.0) {
            assert_eq!(Rc::ptr_eq(&a.cards, &b.cards), a.key != "main", "{}", a.key);
        }
        assert!(Rc::ptr_eq(
            &before.1.unwrap().cards,
            &after.1.unwrap().cards
        ));
        // The content is shared; only the flags moved.
        let (old, new) = (&before.0[0].cards[0], &after.0[0].cards[0]);
        assert!(Rc::ptr_eq(&old.content, &new.content));
        assert!(new.flags.selected && !old.flags.selected);
    }

    #[test]
    fn a_rebuild_reuses_every_card_it_would_draw_the_same() {
        let mut s = loaded(
            "proj",
            vec![
                task(1, TaskStatus::Open, Some("main")),
                task(2, TaskStatus::Open, Some("alpha")),
                task(3, TaskStatus::Open, None),
            ],
        );
        let before = lanes(&s);
        let mut changed = task(2, TaskStatus::Active, Some("alpha"));
        changed.task.title = "renamed".into();
        s.apply_snapshot(snap(
            "proj",
            vec![
                task(1, TaskStatus::Open, Some("main")),
                changed,
                task(3, TaskStatus::Open, None),
            ],
        ))
        .unwrap();
        let after = lanes(&s);
        let row = |l: &(Vec<RowProps>, _, _), k: &str| {
            l.0.iter().find(|r| r.key == k).unwrap().cards.clone()
        };
        assert!(
            Rc::ptr_eq(&row(&before, "main"), &row(&after, "main")),
            "untouched row"
        );
        assert!(Rc::ptr_eq(
            &before.1.as_ref().unwrap().cards,
            &after.1.as_ref().unwrap().cards
        ));
        let (a, b) = (row(&before, "alpha"), row(&after, "alpha"));
        assert!(!Rc::ptr_eq(&a[0].content, &b[0].content));
        assert_eq!(&*b[0].title, "renamed");
    }

    #[test]
    fn changes_merge() {
        let a = BoardChanges {
            rows: BTreeSet::from(["main".to_string()]),
            open: true,
            ..BoardChanges::default()
        };
        let b = BoardChanges {
            rows: BTreeSet::from(["alpha".to_string()]),
            board: true,
            ..BoardChanges::default()
        };
        let m = a.merge(b);
        assert_eq!(m.rows.len(), 2);
        assert!(m.open && m.board && !m.done && !m.list && !m.project);
    }

    #[test]
    fn a_drop_target_carries_the_lanes_decision() {
        let mut s = drag_board();
        assert_eq!(s.drop_target(), None, "no drag");
        assert!(s.set_over(Some("alpha".into())).is_empty());
        s.begin_drag(1).unwrap();
        s.set_over(Some("alpha".into()));
        assert_eq!(
            s.drop_target(),
            Some(("alpha".to_string(), Decision::Dispatch, 1))
        );
    }

    #[test]
    fn a_drag_follows_the_board_and_ends_on_a_project_switch() {
        let mut s = drag_board();
        s.begin_drag(1).unwrap();
        // The card was claimed meanwhile: every worktree now refuses it.
        s.apply_snapshot(snap(
            "proj",
            vec![task(1, TaskStatus::Active, Some("main"))],
        ))
        .unwrap();
        assert_eq!(s.row("alpha").unwrap().decision, Some(Decision::Invalid));
        s.set_inputs(inputs("other-proj", Some("main")));
        assert!(s.drag().is_none());
    }

    #[test]
    fn the_menu_marks_its_card_and_closes_when_the_card_goes() {
        let mut s = drag_board();
        let ch = s.set_menu(Some(2));
        assert_eq!(ch.rows, BTreeSet::from(["main".to_string()]));
        assert!(s.row("main").unwrap().cards[0].flags.menu_open);
        assert!(s.set_menu(Some(2)).is_empty());
        let m = s.menu_model(2).unwrap();
        assert!(m.release && !m.blocked);
        // A drag closes it.
        s.begin_drag(1).unwrap();
        assert_eq!(s.menu(), None);
        s.end_drag();
        s.set_menu(Some(1));
        s.apply_snapshot(snap("proj", vec![task(2, TaskStatus::Open, None)]))
            .unwrap();
        assert_eq!(s.menu(), None);
        assert!(s.menu_model(1).is_none());
    }

    #[test]
    fn the_tag_filter_toggles_clears_and_prunes() {
        let tagged = |id: i64, tags: &[&str]| {
            let mut t = task(id, TaskStatus::Open, None);
            t.task.tags = tags.iter().map(|s| s.to_string()).collect();
            t
        };
        let mut s = loaded(
            "proj",
            vec![
                tagged(1, &["bug"]),
                tagged(2, &["ui", "Bug"]),
                tagged(3, &[]),
            ],
        );
        let open = |s: &BoardStore| s.open_lane().unwrap().clone();
        assert_eq!(*open(&s).tags, ["Bug", "bug", "ui"]);
        assert!(!open(&s).filtered());
        let ch = s.toggle_tag("ui");
        assert!(ch.open);
        assert_eq!(open(&s).count, 1);
        assert_eq!(*open(&s).selected_tags, ["ui"]);
        s.toggle_tag("bug");
        assert_eq!(open(&s).count, 2, "tags OR together");
        s.toggle_tag("ui");
        assert_eq!(s.filter(), ["bug"]);
        assert!(s.clear_filter().open);
        assert!(s.clear_filter().is_empty());
        assert_eq!(open(&s).count, 3);
        // A selected tag whose cards leave is forgotten.
        s.toggle_tag("ui");
        s.apply_snapshot(snap("proj", vec![tagged(1, &["bug"])]))
            .unwrap();
        assert!(s.filter().is_empty());
        assert!(!open(&s).filtered());
        assert_eq!(open(&s).count, 1);
        s.apply_snapshot(snap("proj", vec![tagged(1, &["bug"]), tagged(2, &["ui"])]))
            .unwrap();
        assert_eq!(open(&s).count, 2, "it doesn't come back by itself");
    }

    #[test]
    fn every_card_shows_one_state_on_its_row() {
        let mut low = task(1, TaskStatus::Open, Some("main"));
        low.task.priority = Priority::Low;
        let mut s = BoardStore::new(false);
        s.set_inputs(inputs("proj", Some("main")));
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![
                low,
                task(2, TaskStatus::Open, Some("alpha")),
                task(3, TaskStatus::Open, Some("alpha")),
                task(4, TaskStatus::Active, Some("main")),
            ],
            reservations: vec![Reservation {
                task_id: 3,
                worktree: "alpha".into(),
            }],
            failures: vec![DispatchFailure {
                task_id: 2,
                worktree: "alpha".into(),
                reason: "could not send to @alpha (x); it stays pending".into(),
                at: "t1".into(),
            }],
            ..Default::default()
        })
        .unwrap();
        let card = |key: &str, id: i64| {
            s.row(key)
                .unwrap()
                .cards
                .iter()
                .find(|c| c.id == id)
                .unwrap()
                .clone()
        };
        // Pending on a busy row, behind main's active task.
        let p = card("main", 1);
        assert_eq!(p.state.phase, Phase::Pending);
        assert_eq!(p.note.as_deref(), Some("@main is working on #4"));
        // A failed send on alpha: Retry, its reason as the note.
        let f = card("alpha", 2);
        assert!(f.state.failed() && f.state.retry);
        assert_eq!(
            f.note.as_deref(),
            Some("could not send to @alpha (x); it stays pending")
        );
        // Sent.
        let sent = card("alpha", 3);
        assert!(sent.state.emphasized && sent.state.phase == Phase::Sent);
        // Active: neither reserved nor offering a button.
        let a = card("main", 4).state;
        assert_eq!(a.phase, Phase::Active);
        assert!(!a.reserved && !a.claim && !a.release && !a.dispatch);
    }

    #[test]
    fn the_backlog_shows_in_open_only_while_its_toggle_is_on() {
        let mut s = loaded("proj", vec![task(1, TaskStatus::Open, None)]);
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![task(1, TaskStatus::Open, None)],
            backlog: vec![task(7, TaskStatus::Backlog, None)],
            ..Default::default()
        })
        .unwrap();
        let ids = |s: &BoardStore| -> Vec<i64> {
            s.open_lane().unwrap().cards.iter().map(|c| c.id).collect()
        };
        assert_eq!(ids(&s), [1]);
        assert_eq!(s.open_lane().unwrap().backlog, Some((false, 1)));
        assert!(s.task(7).is_some(), "a backlog task is still known");
        assert_eq!(s.shown(7), Shown::Backlog);
        let ch = s.set_show_backlog(true);
        assert!(ch.open);
        assert_eq!(ids(&s), [1, 7], "after the open cards");
        let b = s.open_lane().unwrap().cards[1].clone();
        assert!(b.state.reopen && !b.state.drag);
        assert!(s.begin_drag(7).is_none(), "a backlog card isn't dragged");
        assert_eq!(s.open_lane().unwrap().backlog, Some((true, 1)));
    }

    #[test]
    fn project_tags_include_the_backlogs() {
        let tagged = |id, status, tags: &[&str]| {
            let mut t = task(id, status, None);
            t.task.tags = tags.iter().map(|s| s.to_string()).collect();
            t
        };
        let mut s = loaded("proj", vec![]);
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![tagged(1, TaskStatus::Open, &["ui", "bug"])],
            backlog: vec![tagged(7, TaskStatus::Backlog, &["backend", "ui"])],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.project_tags(), ["backend", "bug", "ui"]);
    }

    #[test]
    fn a_lane_outside_the_pool_refuses_a_drop_and_says_no_dispatch() {
        let mut s = loaded("proj", vec![]);
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![task(1, TaskStatus::Open, None)],
            pool: Some(vec!["alpha".into()]),
            ..Default::default()
        })
        .unwrap();
        assert!(!s.in_pool("main") && s.in_pool("alpha") && s.can_dispatch());
        assert_eq!(&*s.row("main").unwrap().status, "no dispatch");
        assert!(!s.row("main").unwrap().in_pool);
        assert_eq!(&*s.row("alpha").unwrap().status, "idle · ready");
        let j = s.judge(1, "main").unwrap();
        assert_eq!(j.decision, Decision::Invalid);
        assert_eq!(
            j.reason.as_deref(),
            Some("@main is not in the dispatch pool, so it takes no tasks")
        );
        assert_eq!(s.decision(1, "alpha"), Some(Decision::Dispatch));
        let m = s.menu_model(1).unwrap();
        let wts: Vec<&str> = m.targets.iter().map(|t| t.worktree.as_str()).collect();
        assert_eq!(wts, ["alpha"]);
        assert!(m.auto);
        // An empty pool: no one-click Dispatch.
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![task(1, TaskStatus::Open, None)],
            pool: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        assert!(!s.can_dispatch());
        assert!(!s.open_lane().unwrap().cards[0].state.dispatch);
        assert!(s.menu_model(1).unwrap().empty_pool);
    }

    #[test]
    fn with_the_dispatch_workflow_off_the_board_offers_only_upstreams() {
        let mut s = loaded("proj", vec![]);
        s.set_show_backlog(true);
        let off = |tasks| BoardSnapshot {
            project: "proj".into(),
            tasks,
            backlog: vec![task(7, TaskStatus::Backlog, None)],
            dispatch_workflow_off: true,
            ..Default::default()
        };
        s.apply_snapshot(off(vec![task(1, TaskStatus::Open, None)]))
            .unwrap();
        assert!(s.workflow_off());
        // No one-click Dispatch, on the card or in its menu, and no Move to Ready.
        assert!(!s.can_dispatch());
        assert!(!s.open_lane().unwrap().cards[0].state.dispatch);
        let m = s.menu_model(1).unwrap();
        assert!(!m.auto && !m.ready, "{m:?}");
        assert_eq!(m.shortcut("d"), None);
        assert!(!m.targets.is_empty(), "the worktrees still take it");
        // No backlog toggle, and the backlog stays out of Open even with it on.
        let open = s.open_lane().unwrap();
        assert_eq!(open.backlog, None);
        assert_eq!(open.cards.iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
        // An empty Ready lane is gone; one holding cards stays, so they can be moved out.
        assert!(s.ready_lane().is_none());
        s.apply_snapshot(off(vec![ready_task(2, "merge", PR1)]))
            .unwrap();
        assert!(s.ready_lane().is_some());
        // Back on: everything returns.
        s.apply_snapshot(BoardSnapshot {
            project: "proj".into(),
            tasks: vec![task(1, TaskStatus::Open, None)],
            backlog: vec![task(7, TaskStatus::Backlog, None)],
            ..Default::default()
        })
        .unwrap();
        assert!(s.can_dispatch() && s.ready_lane().is_some());
        assert!(s.menu_model(1).unwrap().auto);
        assert_eq!(s.open_lane().unwrap().backlog, Some((true, 1)));
    }

    fn failure(id: i64, at: &str) -> DispatchFailure {
        DispatchFailure {
            task_id: id,
            worktree: "alpha".into(),
            reason: "x".into(),
            at: at.into(),
        }
    }

    #[test]
    fn new_failures_are_those_not_seen_by_task_lane_and_time() {
        let seen: HashSet<FailureKey> = [(1, "alpha".to_string(), "t1".to_string())].into();
        let now = [failure(1, "t1"), failure(1, "t2"), failure(2, "t1")];
        let fresh: Vec<_> = new_failures(&seen, &now).into_iter().cloned().collect();
        assert_eq!(fresh, [failure(1, "t2"), failure(2, "t1")]);
    }

    #[test]
    fn a_failed_send_is_toasted_once_but_not_those_standing_at_the_first_read() {
        let with = |f: Vec<DispatchFailure>| BoardSnapshot {
            project: "proj".into(),
            tasks: vec![task(1, TaskStatus::Open, Some("alpha"))],
            failures: f,
            ..Default::default()
        };
        let mut s = BoardStore::new(false);
        s.set_inputs(inputs("proj", Some("main")));
        s.apply_snapshot(with(vec![failure(1, "t1")])).unwrap();
        assert!(
            s.take_fresh_failures().is_empty(),
            "standing: shown on its card"
        );
        s.apply_snapshot(with(vec![failure(1, "t1")])).unwrap();
        assert!(s.take_fresh_failures().is_empty(), "seen");
        s.apply_snapshot(with(vec![failure(1, "t2")])).unwrap();
        assert_eq!(s.take_fresh_failures(), [failure(1, "t2")]);
        assert!(s.take_fresh_failures().is_empty(), "taken once");
    }
}
