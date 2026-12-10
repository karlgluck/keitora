//! Headless tests for the board's drag, its "Dispatch to…" menu and the Open lane's tag
//! filter, on the mock backend's `normal` scenario (main busy on #12 with #15 pending,
//! alpha waiting with #17 sent, bravo idle with #16 and #24 pending, charlie offline;
//! Open holds #18–#22, #18 urgent, #20 low, #21 blocked by #18). Every lane is in the
//! dispatch pool.
//!
//! Drags go through GPUI's real pointer path (`dispatch_event` with a press, a move past
//! the threshold, more moves and a release), as the rail's drag tests do.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use crate::board::dispatch_menu::{
    Decision, AUTO_ITEM, BACKLOG_ITEM, BLOCKED_NOTE, RELEASE_ITEM, REOPEN_FINISHED_ITEM,
};
use gpui::{
    point, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    Point, TestAppContext,
};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{px, Focusable, Pixels};
use keitora_demo::{Action, ActionKind};

use super::menu_item_id;
use super::tests::{open, open_sized, Rig};
use crate::board::lanes::READY_LANE;
use crate::focus::View;
use crate::ids;
use crate::state_file::StateFile;
use crate::toast::{self, Region, ToastKind};

/// Past GPUI's 2 px drag threshold.
const LIFT: f32 = 4.0;

fn moved(at: Point<Pixels>, pressed: bool) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: at,
        pressed_button: pressed.then_some(MouseButton::Left),
        modifiers: Modifiers::default(),
    })
}

impl Rig {
    fn input(&self, cx: &mut TestAppContext, event: PlatformInput) {
        self.win(cx, |w, cx| {
            w.dispatch_event(event, cx);
        });
        cx.run_until_parked();
    }

    pub(super) fn actions(&self) -> Vec<Action> {
        self.mock
            .action_log()
            .into_iter()
            .map(|a| a.action)
            .collect()
    }

    pub(super) fn centre(
        &self,
        cx: &mut TestAppContext,
        id: impl Into<gpui::ElementId>,
    ) -> Point<Pixels> {
        let id = id.into();
        self.win(cx, |w, cx| {
            w.render_frame(cx);
            w.find(id).bounds().center()
        })
    }

    /// Press on a card's title (clear of its id, caret and buttons) and move past the
    /// threshold: the drag is live.
    fn lift(&self, cx: &mut TestAppContext, id: i64) -> Point<Pixels> {
        let at = self.win(cx, |w, cx| {
            w.render_frame(cx);
            let b = w.find(ids::card(id)).bounds();
            point(b.left() + px(30.), b.top() + px(36.))
        });
        self.input(cx, moved(at, false));
        self.input(
            cx,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
        );
        let lifted = point(at.x, at.y + px(LIFT));
        self.input(cx, moved(lifted, true));
        lifted
    }

    fn move_to(&self, cx: &mut TestAppContext, at: Point<Pixels>) {
        self.input(cx, moved(at, true));
    }

    fn release_at(&self, cx: &mut TestAppContext, at: Point<Pixels>) {
        self.input(
            cx,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        );
    }

    /// The middle of a lane: a worktree row, `open`, `@ready` or `done`.
    fn lane_point(&self, cx: &mut TestAppContext, key: &str) -> Point<Pixels> {
        if crate::board::lanes::is_side_lane(key) {
            self.centre(cx, ids::board_lane(key))
        } else {
            // Over the row's name column, clear of its cards.
            let b = self.win(cx, |w, cx| {
                w.render_frame(cx);
                w.find(ids::board_row(key)).bounds()
            });
            point(b.left() + px(60.), b.center().y)
        }
    }

    /// Drag card `id` onto lane `key` and drop it there.
    fn drag_drop(&self, cx: &mut TestAppContext, id: i64, key: &str) {
        self.lift(cx, id);
        let to = self.lane_point(cx, key);
        self.move_to(cx, to);
        assert_eq!(
            self.over(cx).as_deref(),
            Some(key),
            "the pointer is over {key}"
        );
        self.release_at(cx, to);
    }

    fn over(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.read(|cx| {
            self.board
                .read(cx)
                .store()
                .drag()
                .and_then(|d| d.over.clone())
        })
    }

    fn dragging(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.board.read(cx).store().drag().is_some())
    }

    fn has_active_drag(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| cx.has_active_drag())
    }

    pub(super) fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.win(cx, |w, cx| w.press(key, cx));
        cx.run_until_parked();
    }

    pub(super) fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.win(cx, |w, cx| w.input(text, cx));
        cx.run_until_parked();
    }

    /// The chip a lane shows while a card is dragged: drawn, with its decision's label.
    fn chip(&self, cx: &mut TestAppContext, lane: &str) -> Option<String> {
        if !self.exists(cx, ids::decision_chip(lane)) {
            return None;
        }
        cx.read(|cx| {
            let s = self.board.read(cx).store();
            let d = s.drag()?.decisions.get(lane).copied()?;
            Some(d.chip_label().to_string())
        })
    }

    pub(super) fn menu_open(&self, cx: &mut TestAppContext) -> Option<i64> {
        cx.read(|cx| {
            let b = self.board.read(cx);
            b.menu().and(b.store().menu())
        })
    }

    fn filter_open(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.board.read(cx).open_lane().read(cx).filter_open())
    }

    fn query(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.board.read(cx).open_lane().read(cx).query().to_string())
    }

    fn open_count(&self, cx: &mut TestAppContext) -> usize {
        cx.read(|cx| self.board.read(cx).store().open_lane().unwrap().count)
    }

    /// Let the rows' drivers finish, then two plain frames.
    fn settle(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        self.draw(cx);
        self.draw(cx);
    }
}

// ── Drag ─────────────────────────────────────────────────────────────────────

#[gpui::test]
fn a_drag_shows_every_lanes_decision_and_lifts_a_copy(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.lift(cx, 18);
    assert!(r.has_active_drag(cx) && r.dragging(cx));
    assert!(r.exists(cx, ids::CARD_DRAG_PREVIEW));
    assert!(r.texts(cx).contains(&"#18 Crash on level load".to_string()));
    // The original stays in place, faded.
    assert!(
        cx.read(|cx| r.board.read(cx).store().open_lane().unwrap().cards[0]
            .flags
            .dragging)
    );
    // Urgent #18 would be bravo's front card on a free lane: sent now. Elsewhere it
    // waits as pending, offline charlie included.
    for (lane, want) in [
        ("bravo", "Dispatch ↵"),
        ("main", "Pending"),
        ("alpha", "Pending"),
        ("charlie", "Pending"),
        ("open", "—"),
    ] {
        assert!(r.exists(cx, ids::decision_chip(lane)), "{lane}");
        assert_eq!(r.chip(cx, lane).as_deref(), Some(want), "{lane}");
    }
    // Over bravo, it is the hovered target.
    let to = r.lane_point(cx, "bravo");
    r.move_to(cx, to);
    assert_eq!(r.over(cx).as_deref(), Some("bravo"));
    assert!(cx.read(|cx| r.board.read(cx).store().row("bravo").unwrap().over));
    r.press(cx, "escape");
    assert!(
        !r.exists(cx, ids::decision_chip("bravo")),
        "chips go with the drag"
    );
}

#[gpui::test]
fn a_drop_on_a_free_row_sends_and_flies_in(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 18, "bravo");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "bravo".into(),
            task_id: 18
        }]
    );
    assert!(!r.dragging(cx) && !r.has_active_drag(cx));
    assert!(r.row_ids(cx, "bravo").contains(&18));
    assert!(r.exists(cx, ids::card_badge(18, "sent")));
    assert!(r.texts(cx).contains(&"sent → @bravo".to_string()));
    let shown = cx
        .read(|cx| toast::shown(cx, Region::Notices))
        .expect("a toast");
    assert_eq!(shown.body, "Sent #18 to @bravo");
    assert_eq!(
        cx.read(|cx| r.board.read(cx).store().selected()),
        None,
        "a drag doesn't select"
    );
}

#[gpui::test]
fn a_drop_on_a_busy_row_assigns_it_pending_with_a_toast_and_no_fly_in(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 20, "main");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "main".into(),
            task_id: 20
        }]
    );
    let shown = cx
        .read(|cx| toast::shown(cx, Region::Notices))
        .expect("a toast");
    assert!(
        shown.body.starts_with("Assigned #20 to @main (pending"),
        "{}",
        shown.body
    );
    assert_eq!(shown.kind, ToastKind::Info);
    assert!(r.row_ids(cx, "main").contains(&20));
    assert!(r.exists(cx, ids::card_badge(20, "pending")));
    assert!(r.exists(cx, ids::card_badge(20, "note")), "it says why");
    assert!(cx.read(|cx| r.board.read(cx).store().fly_in().is_none()));
}

/// A pending card moves to another lane, and one dropped back on its own lane retries.
#[gpui::test]
fn a_pending_card_moves_lanes_and_retries_on_its_own(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 15, "charlie");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "charlie".into(),
            task_id: 15
        }]
    );
    assert!(r.row_ids(cx, "charlie").contains(&15));
    assert!(!r.row_ids(cx, "main").contains(&15));
    // #16 is bravo's front card on a free lane: dropped back there, it is sent.
    r.mock.clear_log();
    r.drag_drop(cx, 16, "bravo");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "bravo".into(),
            task_id: 16
        }]
    );
    assert!(r.exists(cx, ids::card_badge(16, "sent")));
}

#[gpui::test]
fn a_drop_on_open_releases_an_assigned_card(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 15, "open");
    assert_eq!(r.actions(), [Action::TaskRelease { id: 15 }]);
    assert!(r.open_ids(cx).contains(&15));
    assert!(!r.row_ids(cx, "main").contains(&15));
}

#[gpui::test]
fn a_drop_on_ready_pauses_a_card_and_remembers_its_worktree(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 15, READY_LANE);
    assert_eq!(
        r.actions(),
        [Action::TaskReady {
            id: 15,
            pending: None
        }]
    );
    let (ready, from) = cx.read(|cx| {
        let s = r.board.read(cx).store();
        let ids: Vec<i64> = s.ready_lane().unwrap().cards.iter().map(|c| c.id).collect();
        (ids, s.task(15).unwrap().last_worktree.clone())
    });
    assert_eq!(ready, [15]);
    assert_eq!(from.as_deref(), Some("main"));
    assert!(!r.row_ids(cx, "main").contains(&15));
    // Dropped there again: back where it was, nothing called.
    r.mock.clear_log();
    r.drag_drop(cx, 15, READY_LANE);
    assert!(r.actions().is_empty());
}

#[gpui::test]
fn refused_drops_call_nothing_snap_back_and_say_why(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    // An unassigned card on Open (back where it was: no toast); blocked; active; sent.
    for (id, lane) in [(20, "open"), (21, "bravo"), (12, "bravo"), (17, "bravo")] {
        r.drag_drop(cx, id, lane);
        assert!(r.actions().is_empty(), "#{id} on {lane}: {:?}", r.actions());
        assert!(!r.dragging(cx));
        let shown = cx.read(|cx| toast::shown(cx, Region::Notices));
        if lane == "open" {
            assert!(shown.is_none(), "a drop back where it was says nothing");
        } else {
            let body = shown.expect("a refusal says why").body;
            assert!(
                body.starts_with(&format!("Can't drop #{id} on @{lane}: ")),
                "{body}"
            );
        }
    }
    let last = cx.read(|cx| toast::shown(cx, Region::Notices)).unwrap();
    assert_eq!(
        last.body,
        "Can't drop #17 on @bravo: #17 was already sent to @alpha; release it first"
    );
    assert_eq!(r.row_ids(cx, "main"), [12, 15]);
    assert_eq!(r.row_ids(cx, "bravo"), [16, 24]);
    assert_eq!(r.open_ids(cx), [18, 19, 20, 21, 22]);
    assert!(!r.exists(cx, ids::BOARD_ERROR));
}

/// A lane outside the dispatch pool takes no drop, says so, and is no menu target.
#[gpui::test]
fn a_lane_outside_the_pool_refuses_drops_and_leaves_the_menu(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    let out = r
        .mock
        .keitora()
        .projects
        .set_worktree_dispatch("my-game", "bravo", false);
    futures::executor::block_on(out).unwrap();
    r.board.update(cx, |b, cx| b.reload(cx));
    cx.run_until_parked();
    assert!(r.texts(cx).contains(&"no dispatch".to_string()));
    r.mock.clear_log();
    r.drag_drop(cx, 18, "bravo");
    assert!(r.actions().is_empty(), "{:?}", r.actions());
    let shown = cx
        .read(|cx| toast::shown(cx, Region::Notices))
        .expect("a toast");
    assert_eq!(
        shown.body,
        "Can't drop #18 on @bravo: @bravo is not in the dispatch pool, so it takes no tasks"
    );
    r.board.update(cx, |b, cx| b.select(18, cx));
    r.press(cx, "d");
    let t = targets(&r.texts(cx));
    assert!(t.iter().all(|t| !t.starts_with("@bravo")), "{t:?}");
}

/// The rail's pool toggle shows on the board at once: the lane reads "no dispatch" when
/// it goes out and its status comes back when it goes in, with no reload asked for.
#[gpui::test]
fn the_rail_s_pool_toggle_shows_on_the_board_at_once(cx: &mut TestAppContext) {
    use crate::board::lane_state::WorktreeMenuItem;
    let r = open(cx, View::Board);
    assert!(!r.texts(cx).contains(&"no dispatch".to_string()));
    let toggle = |cx: &mut TestAppContext, on: bool| {
        cx.update(|cx| {
            r.rail.update(cx, |v, cx| {
                v.pick_lane_item("my-game", "bravo", WorktreeMenuItem::DispatchPool(on), cx)
            })
        });
        cx.run_until_parked();
    };
    toggle(cx, true);
    assert!(r.texts(cx).contains(&"no dispatch".to_string()));
    toggle(cx, false);
    assert!(!r.texts(cx).contains(&"no dispatch".to_string()));
}

/// A card dropped on the worktree that already holds it is applied as the store allows
/// (the backend's idempotent re-apply), and stays where it is.
#[gpui::test]
fn a_drop_on_its_own_assignee_reapplies_it(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.drag_drop(cx, 16, "bravo");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "bravo".into(),
            task_id: 16
        }]
    );
    assert!(!r.dragging(cx));
    assert_eq!(r.row_ids(cx, "bravo"), [16, 24]);
    assert!(!r.exists(cx, ids::BOARD_ERROR));
}

#[gpui::test]
fn escape_cancels_a_drag(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.lift(cx, 20);
    let to = r.lane_point(cx, "bravo");
    r.move_to(cx, to);
    r.press(cx, "escape");
    assert!(!r.has_active_drag(cx) && !r.dragging(cx));
    assert!(!r.exists(cx, ids::CARD_DRAG_PREVIEW));
    // The release that follows neither drops nor clicks.
    r.release_at(cx, to);
    assert!(r.actions().is_empty());
    assert_eq!(cx.read(|cx| r.board.read(cx).store().selected()), None);
}

#[gpui::test]
fn a_drop_outside_the_board_cancels(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.lift(cx, 20);
    // Over the rail: no lane, and no board drop handler.
    let rail = point(px(120.), px(300.));
    r.move_to(cx, rail);
    assert_eq!(r.over(cx), None);
    r.release_at(cx, rail);
    assert!(!r.dragging(cx));
    assert!(r.actions().is_empty());
    assert!(!r.exists(cx, ids::decision_chip("bravo")));
}

#[gpui::test]
fn a_drag_the_platform_ends_is_cancelled(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.lift(cx, 20);
    let to = r.lane_point(cx, "bravo");
    r.move_to(cx, to);
    r.win(cx, |w, cx| {
        cx.stop_active_drag(w);
    });
    cx.run_until_parked();
    r.draw(cx);
    assert!(!r.dragging(cx));
    assert!(!r.exists(cx, ids::decision_chip("bravo")));
}

#[gpui::test]
fn a_second_dispatch_in_flight_is_ignored(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock
        .delay(ActionKind::DispatchApply, Duration::from_millis(400));
    r.mock.clear_log();
    r.drag_drop(cx, 20, "bravo");
    r.drag_drop(cx, 20, "bravo");
    assert_eq!(r.actions().len(), 1, "{:?}", r.actions());
    r.timer.advance(Duration::from_millis(400));
    cx.run_until_parked();
    assert!(r.row_ids(cx, "bravo").contains(&20));
    // Once it lands, the task can be acted on again (it is third in bravo's row,
    // wrapped out of view, so this goes straight to the board).
    r.board.update(cx, |b, cx| b.release(20, cx));
    cx.run_until_parked();
    assert_eq!(r.actions().last(), Some(&Action::TaskRelease { id: 20 }));
}

#[gpui::test]
fn a_failed_drop_leaves_the_card_and_shows_and_toasts_the_error(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.fail_next(ActionKind::DispatchApply);
    r.drag_drop(cx, 20, "bravo");
    assert!(r.exists(cx, ids::BOARD_ERROR));
    // It toasts too (`useDispatchActions`), as a refusal.
    let shown = cx
        .read(|cx| toast::shown(cx, Region::Notices))
        .expect("a toast");
    assert_eq!(shown.kind, ToastKind::Error);
    assert!(
        shown.body.starts_with("Dispatch refused: "),
        "{}",
        shown.body
    );
    assert!(shown.body.contains("injected failure"), "{}", shown.body);
    assert!(r.open_ids(cx).contains(&20));
    assert!(!r.row_ids(cx, "bravo").contains(&20));
    assert!(cx.read(|cx| r.board.read(cx).store().fly_in().is_none()));
    // Nothing is left in flight: the next drop goes through and clears the error.
    r.drag_drop(cx, 20, "bravo");
    assert!(!r.exists(cx, ids::BOARD_ERROR));
    assert!(r.row_ids(cx, "bravo").contains(&20));
}

#[gpui::test]
fn hovering_notifies_only_the_rows_it_leaves_and_enters(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.settle(cx);
    let keys = ["main", "alpha", "bravo", "charlie"];
    let counts: Rc<RefCell<HashMap<&'static str, u32>>> = Rc::default();
    let _subs: Vec<_> = keys
        .iter()
        .map(|&k| {
            let row = cx.read(|cx| r.board.read(cx).row(k).unwrap().clone());
            let counts = counts.clone();
            cx.update(|cx| {
                cx.observe(&row, move |_, _| {
                    *counts.borrow_mut().entry(k).or_default() += 1;
                })
            })
        })
        .collect();
    let snapshot =
        |c: &Rc<RefCell<HashMap<&str, u32>>>| keys.map(|k| c.borrow().get(k).copied().unwrap_or(0));
    // Picking a card up notifies every row once (their chips).
    r.lift(cx, 20);
    assert_eq!(snapshot(&counts), [1, 1, 1, 1]);
    let main = r.lane_point(cx, "main");
    r.move_to(cx, main);
    assert_eq!(snapshot(&counts), [2, 1, 1, 1]);
    let alpha = r.lane_point(cx, "alpha");
    r.move_to(cx, alpha);
    assert_eq!(snapshot(&counts), [3, 2, 1, 1]);
    // A move within the same row notifies nobody.
    r.move_to(cx, point(alpha.x + px(10.), alpha.y));
    assert_eq!(snapshot(&counts), [3, 2, 1, 1]);

    // Render counts: GPUI refreshes the whole window on every pointer move during a
    // drag, so a hover change is driven here without one, and drawn with a plain frame.
    let bravo = r.lane_point(cx, "bravo");
    r.draw(cx);
    r.draw(cx);
    let before = r.row_renders(cx);
    r.board.update(cx, |b, cx| {
        b.drag_move(f32::from(bravo.x), f32::from(bravo.y), cx)
    });
    cx.run_until_parked();
    r.draw(cx);
    let after = r.row_renders(cx);
    for ((key, b), (_, a)) in before.iter().zip(&after) {
        match key.as_str() {
            "alpha" | "bravo" => assert!(a > b, "{key} re-rendered"),
            _ => assert_eq!(a, b, "{key} neither changed nor moved"),
        }
    }
    // Ending the drag notifies every row once more.
    r.press(cx, "escape");
    assert_eq!(snapshot(&counts), [4, 4, 3, 2]);
}

#[gpui::test]
fn holding_a_drag_near_the_rows_bottom_scrolls_them(cx: &mut TestAppContext) {
    let r = open_sized(cx, View::Board, StateFile::memory(), 420.);
    let scroll = cx.read(|cx| r.board.read(cx).rows_scroll().clone());
    assert!(f32::from(scroll.max_offset().y) > 0.0, "the rows overflow");
    r.lift(cx, 18);
    let view = scroll.bounds();
    let bottom = point(view.left() + px(60.), view.bottom() - px(3.));
    r.move_to(cx, bottom);
    let first = r.over(cx);
    for _ in 0..40 {
        cx.executor().advance_clock(crate::drag::AUTOSCROLL_TICK);
        cx.run_until_parked();
    }
    assert!(f32::from(scroll.offset().y) < 0.0, "scrolled down");
    assert_eq!(
        f32::from(scroll.offset().y),
        -f32::from(scroll.max_offset().y),
        "to the end"
    );
    // The rows moved under the still pointer: it is over the last row now.
    assert_ne!(r.over(cx), first);
    assert_eq!(r.over(cx).as_deref(), Some("charlie"));
    r.press(cx, "escape");
}

// ── Dispatch menu ────────────────────────────────────────────────────────────

/// The menu's targets as drawn, in order.
fn targets(texts: &[String]) -> Vec<String> {
    texts
        .iter()
        .filter(|t| t.starts_with('@') && t.contains(" → "))
        .cloned()
        .collect()
}

#[gpui::test]
fn the_caret_opens_the_menu_in_tiers_and_a_pick_dispatches(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.hover(cx, ids::card(18));
    r.click(cx, ids::card_caret(18));
    assert_eq!(r.menu_open(cx), Some(18));
    assert_eq!(
        cx.read(|cx| r.board.read(cx).store().selected()),
        None,
        "the caret doesn't select"
    );
    let texts = r.texts(cx);
    assert!(texts.contains(&"DISPATCH TO…".to_string()));
    assert!(
        texts.contains(&"Dispatch auto-pick · d".to_string()),
        "first"
    );
    assert_eq!(
        targets(&texts),
        [
            "@bravo → send now",
            "@main → pending (busy)",
            "@alpha → pending (waiting)",
            "@charlie → pending (offline)"
        ]
    );
    assert!(!texts.contains(&RELEASE_ITEM.to_string()), "unassigned");
    assert!(texts.contains(&BACKLOG_ITEM.to_string()));
    r.click(cx, menu_item_id("@bravo"));
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: "bravo".into(),
            task_id: 18
        }]
    );
    assert_eq!(r.menu_open(cx), None, "a pick closes it");
    assert!(r.row_ids(cx, "bravo").contains(&18));
    assert!(r.texts(cx).contains(&"sent → @bravo".to_string()));
}

/// The menu's first entry is the one-click Dispatch: the backend picks the lane.
#[gpui::test]
fn the_menus_dispatch_entry_lets_the_backend_pick(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    r.click(cx, menu_item_id(AUTO_ITEM));
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: String::new(),
            task_id: 20
        }]
    );
    assert!(!r.open_ids(cx).contains(&20), "it went to a lane");
}

/// Enter on the menu's entry dispatches once and nothing else: the key doesn't reach the
/// card underneath (a card is picked up by the pointer only), so no drag starts.
#[gpui::test]
fn enter_in_the_dispatch_menu_starts_no_card_drag(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    r.mock.clear_log();
    // The first item is the one-click Dispatch.
    r.press(cx, "down");
    r.press(cx, "enter");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: String::new(),
            task_id: 20
        }]
    );
    assert_eq!(r.menu_open(cx), None, "a pick closes it");
    assert!(!r.dragging(cx));
}

/// The "Dispatch to…" menu's rows reach assistive technology named: the heading a
/// `Heading`, each target a menu item named by its text, the offline target disabled.
#[gpui::test]
fn the_dispatch_menu_rows_are_named(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt;
    use gpui_kit::Role;
    let r = open(cx, View::Board);
    r.hover(cx, ids::card(20));
    r.click(cx, ids::card_caret(20));
    let rows: Vec<(Role, String, Option<bool>)> = r.win(cx, |w, cx| {
        w.render_frame(cx);
        w.elements()
            .into_iter()
            .filter(|e| matches!(e.role(), Some(Role::MenuItem | Role::Heading)))
            .map(|e| {
                (
                    e.role().unwrap(),
                    e.label().unwrap_or_default().to_string(),
                    e.disabled(),
                )
            })
            .collect()
    });
    assert_eq!(rows[0].0, Role::Heading);
    assert_eq!(rows[0].1, "DISPATCH TO…");
    let items: Vec<(&str, bool)> = rows[1..]
        .iter()
        .map(|(role, label, disabled)| {
            assert_eq!(*role, Role::MenuItem, "{label}");
            (label.as_str(), *disabled == Some(true))
        })
        .collect();
    // Low #20 is no lane's front card: every lane takes it as pending.
    assert_eq!(
        items,
        [
            ("Dispatch auto-pick · d", false),
            ("@bravo → pending (idle)", false),
            ("@main → pending (busy)", false),
            ("@alpha → pending (waiting)", false),
            ("@charlie → pending (offline)", false),
            ("Move to Ready", false),
            ("Move to backlog", false)
        ]
    );
}

#[gpui::test]
fn a_blocked_card_says_so_and_a_pending_card_offers_a_retry_and_release(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.hover(cx, ids::card(21));
    r.click(cx, ids::card_caret(21));
    let texts = r.texts(cx);
    assert!(texts.contains(&BLOCKED_NOTE.to_string()));
    assert!(targets(&texts).is_empty());
    assert!(!texts.contains(&"Dispatch auto-pick · d".to_string()));
    // The caret again closes it.
    r.click(cx, ids::card_caret(21));
    assert_eq!(r.menu_open(cx), None);

    r.mock.clear_log();
    r.hover(cx, ids::card(15));
    r.click(cx, ids::card_caret(15));
    assert_eq!(r.menu_open(cx), Some(15));
    let texts = r.texts(cx);
    // Its own row stays in as a retry; the others take it as a move.
    assert_eq!(
        targets(&texts),
        [
            "@bravo → pending (idle)",
            "@main → retry",
            "@alpha → pending (waiting)",
            "@charlie → pending (offline)"
        ]
    );
    let model = cx.read(|cx| r.board.read(cx).store().menu_model(15).unwrap());
    assert!(model.auto && model.release);
    r.click(cx, menu_item_id(RELEASE_ITEM));
    assert_eq!(r.actions(), [Action::TaskRelease { id: 15 }]);
    assert!(r.open_ids(cx).contains(&15));
}

#[gpui::test]
fn d_toggles_the_selected_cards_menu(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    // Nothing selected: nothing opens.
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), None);
    r.click(cx, ids::card(20));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    assert!(r.exists(cx, menu_item_id("@bravo")));
    // Escape closes it and the keyboard is back where the menu was opened from: the cards
    // region (the click on the card gave it the keyboard).
    r.press(cx, "escape");
    assert_eq!(r.menu_open(cx), None);
    assert!(r.cards_focused(cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    // A drag closes it.
    r.press(cx, "escape");
    r.press(cx, "d");
    r.lift(cx, 19);
    assert_eq!(r.menu_open(cx), None);
    r.press(cx, "escape");
}

#[gpui::test]
fn d_and_escape_work_after_a_project_switch_back_to_the_board(cx: &mut TestAppContext) {
    let r = open(cx, View::Focus);
    r.click(cx, ids::view_button("board"));
    r.switch_project(cx, "proj");
    r.click(cx, ids::view_button("focus"));
    assert!(r.pane_focused(cx));
    r.switch_project(cx, "my-game");
    assert_eq!(r.view(cx), View::Board);
    assert!(r.board_focused(cx));
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    r.press(cx, "escape");
    assert_eq!(r.menu_open(cx), None);
    r.lift(cx, 19);
    assert!(r.dragging(cx));
    r.press(cx, "escape");
    assert!(!r.dragging(cx), "Escape cancels the drag");
}

#[gpui::test]
fn the_board_takes_the_keyboard_back_when_its_menus_card_goes(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    assert!(!r.board_focused(cx), "the menu has the keyboard");
    let snap = cx.read(|cx| {
        let s = r.board.read(cx).store();
        keitora_surfaces::tasks::BoardSnapshot {
            project: s.inputs().project.clone().unwrap(),
            tasks: s.tasks().iter().filter(|t| t.id != 20).cloned().collect(),
            reservations: Vec::new(),
            ..Default::default()
        }
    });
    r.board.update(cx, |b, cx| {
        b.apply_snapshot_now(snap, cx);
    });
    r.draw(cx);
    assert_eq!(r.menu_open(cx), None);
    assert!(r.board_focused(cx));
}

#[gpui::test]
fn an_open_menu_follows_its_targets_and_a_stale_pick_does_nothing(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(18, cx));
    r.press(cx, "d");
    assert!(targets(&r.texts(cx)).contains(&"@bravo → send now".to_string()));
    // bravo goes offline while the menu is open.
    let mut sessions = cx.read(|cx| r.model.read(cx).store().snap.sessions.clone());
    for s in &mut sessions {
        if s.worktree == "bravo" {
            s.state = keitora_surfaces::SessionState::Offline;
        }
    }
    r.model.update(cx, |rail, cx| {
        rail.apply(vec![crate::store::Update::Sessions(sessions)], cx)
    });
    cx.run_until_parked();
    r.draw(cx);
    assert_eq!(r.menu_open(cx), Some(18), "the menu stays open");
    let t = targets(&r.texts(cx));
    assert!(
        t.contains(&"@bravo → pending (offline)".to_string()),
        "{t:?}"
    );
    // The rebuilt menu kept the keyboard: Escape closes it.
    r.press(cx, "escape");
    assert_eq!(r.menu_open(cx), None);
    // A pick for a card no lane takes now (active) does nothing.
    r.mock.clear_log();
    r.board.update(cx, |b, cx| b.menu_dispatch("bravo", 12, cx));
    cx.run_until_parked();
    assert!(r.actions().is_empty());
    r.board.update(cx, |b, cx| b.menu_release(20, cx));
    cx.run_until_parked();
    assert!(
        r.actions().is_empty(),
        "an unassigned card has nothing to release"
    );
}

/// `d, d`: `d` again while the menu has the keyboard picks its auto-pick Dispatch, closes
/// it and gives the board the keyboard back.
#[gpui::test]
fn d_d_auto_dispatches_the_selected_card(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    assert!(!r.board_focused(cx), "the menu has the keyboard");
    r.mock.clear_log();
    r.press(cx, "d");
    cx.run_until_parked();
    assert_eq!(r.menu_open(cx), None);
    assert!(r.board_focused(cx));
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: String::new(),
            task_id: 20
        }]
    );
}

/// A menu with no auto-pick Dispatch (a blocked card's) closes on `d` again, as before.
#[gpui::test]
fn d_again_closes_a_menu_without_auto_dispatch(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(21, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(21));
    let model = cx.read(|cx| r.board.read(cx).store().menu_model(21).unwrap());
    assert!(model.blocked && !model.auto);
    r.mock.clear_log();
    r.press(cx, "d");
    cx.run_until_parked();
    assert_eq!(r.menu_open(cx), None);
    assert!(r.board_focused(cx));
    assert_eq!(r.actions(), []);
}

/// `d, b`: `b` in the open menu is its backlog entry; it closes the menu.
#[gpui::test]
fn d_b_moves_the_selected_card_to_the_backlog(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(20));
    r.mock.clear_log();
    r.press(cx, "b");
    cx.run_until_parked();
    assert_eq!(r.menu_open(cx), None);
    assert!(r.board_focused(cx));
    assert_eq!(r.actions(), [Action::TaskBacklog { id: 20 }]);
}

/// Shift+D binds nothing on the board: one-click Dispatch from the keyboard is `d, d`.
#[gpui::test]
fn shift_d_does_nothing_on_the_board(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.board.update(cx, |b, cx| b.select(20, cx));
    r.mock.clear_log();
    r.press(cx, "shift-d");
    cx.run_until_parked();
    assert_eq!(r.menu_open(cx), None);
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn d_types_into_the_filter_field_instead(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::card(20));
    r.click(cx, ids::TAG_FILTER_BUTTON);
    assert!(r.filter_open(cx));
    r.type_text(cx, "d");
    assert_eq!(r.menu_open(cx), None);
    assert_eq!(r.query(cx), "d");
}

// ── Tag filter ───────────────────────────────────────────────────────────────

#[gpui::test]
fn the_filter_opens_focused_and_selects_without_closing(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    assert!(r.texts(cx).contains(&"filter: 0".to_string()));
    r.click(cx, ids::TAG_FILTER_BUTTON);
    assert!(r.filter_open(cx) && r.exists(cx, ids::TAG_FILTER_SEARCH));
    let input = cx
        .read(|cx| r.board.read(cx).open_lane().read(cx).search_input())
        .unwrap();
    let focus = cx.read(|cx| input.read(cx).focus_handle(cx));
    r.win(cx, |w, _| {
        assert!(focus.is_focused(w), "the search has the keyboard")
    });
    let texts = r.texts(cx);
    for tag in ["accessibility", "bug", "build", "controller", "crash", "ui"] {
        assert!(texts.contains(&format!("{tag}: off")), "{tag}");
    }
    assert_eq!(r.open_count(cx), 5);
    r.click(cx, ids::tag_option("bug"));
    assert!(r.filter_open(cx), "a toggle keeps it open");
    assert_eq!(r.open_ids(cx), [18, 21]);
    assert_eq!(r.open_count(cx), 2, "the chip counts what shows");
    let texts = r.texts(cx);
    assert!(texts.contains(&"bug: on".to_string()));
    assert!(texts.contains(&"filter: 1".to_string()));
    r.click(cx, ids::tag_option("build"));
    assert_eq!(r.open_ids(cx), [18, 20, 21]);
    r.click(cx, ids::tag_option("bug"));
    assert_eq!(r.open_ids(cx), [20]);
}

/// The trigger is a keyboard stop: Enter (or Space) on it opens the filter with its field
/// focused, and Escape closes it with the keyboard back on the trigger.
#[gpui::test]
fn the_filter_opens_and_closes_from_the_keyboard(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    let trigger = cx.read(|cx| {
        r.board
            .read(cx)
            .open_lane()
            .read(cx)
            .tag_filter_focus()
            .clone()
    });
    r.win(cx, |w, cx| trigger.focus(w, cx));
    cx.run_until_parked();
    for key in ["enter", "space"] {
        r.press(cx, key);
        assert!(r.filter_open(cx), "{key} opens the filter");
        let input = cx
            .read(|cx| r.board.read(cx).open_lane().read(cx).search_input())
            .unwrap();
        let field = cx.read(|cx| input.read(cx).focus_handle(cx));
        r.win(cx, |w, _| {
            assert!(field.is_focused(w), "{key}: the search has the keyboard")
        });
        assert_eq!(r.query(cx), "", "{key} typed nothing into the field");
        r.press(cx, "escape");
        assert!(!r.filter_open(cx), "{key}: Escape closes it");
        r.win(cx, |w, _| {
            assert!(
                trigger.is_focused(w),
                "{key}: the keyboard is back on the trigger"
            )
        });
    }
}

#[gpui::test]
fn the_search_narrows_the_list_and_resets_on_close(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::TAG_FILTER_BUTTON);
    r.click(cx, ids::tag_option("crash"));
    // Back to the field, then search.
    let input = cx
        .read(|cx| r.board.read(cx).open_lane().read(cx).search_input())
        .unwrap();
    r.win(cx, |w, cx| input.read(cx).focus_handle(cx).focus(w, cx));
    r.type_text(cx, "ui");
    assert_eq!(r.query(cx), "ui");
    let shown: Vec<String> = r
        .texts(cx)
        .into_iter()
        .filter(|t| {
            (t.ends_with(": on") || t.ends_with(": off"))
                && !t.starts_with("show done")
                && !t.starts_with("backlog")
        })
        .collect();
    // "build" holds "ui" too; "crash" stays listed because it is selected.
    assert_eq!(shown, ["build: off", "crash: on", "ui: off"]);
    r.type_text(cx, "zzz");
    assert!(
        !r.exists(cx, ids::TAG_FILTER_EMPTY),
        "the selection still shows"
    );
    r.click(cx, ids::tag_option("crash"));
    assert!(r.exists(cx, ids::TAG_FILTER_EMPTY));
    assert!(r.texts(cx).contains(&"No tags match".to_string()));
    // Escape in the field closes it and the search starts over next time.
    r.win(cx, |w, cx| input.read(cx).focus_handle(cx).focus(w, cx));
    r.press(cx, "escape");
    assert!(!r.filter_open(cx));
    assert_eq!(r.query(cx), "");
    r.click(cx, ids::TAG_FILTER_BUTTON);
    assert!(r.filter_open(cx));
    assert!(!r.exists(cx, ids::TAG_FILTER_EMPTY));
    assert_eq!(cx.read(|cx| input.read(cx).value().to_string()), "");
}

#[gpui::test]
fn clear_filter_clears_and_closes(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::TAG_FILTER_BUTTON);
    assert!(!r.exists(cx, ids::TAG_FILTER_CLEAR), "nothing to clear");
    r.click(cx, ids::tag_option("ui"));
    r.click(cx, ids::TAG_FILTER_CLEAR);
    assert!(!r.filter_open(cx));
    assert!(cx.read(|cx| r.board.read(cx).store().filter().is_empty()));
    assert_eq!(r.open_count(cx), 5);
}

#[gpui::test]
fn a_selected_tag_that_leaves_the_lane_is_pruned(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::TAG_FILTER_BUTTON);
    r.click(cx, ids::tag_option("crash"));
    assert_eq!(r.open_ids(cx), [18]);
    // Escape closes the filter; claiming #18 takes "crash" off the lane.
    r.press(cx, "escape");
    assert!(!r.filter_open(cx));
    r.board.update(cx, |b, cx| b.claim(18, cx));
    cx.run_until_parked();
    assert!(r.row_ids(cx, "main").contains(&18));
    assert!(cx.read(|cx| r.board.read(cx).store().filter().is_empty()));
    assert_eq!(r.open_ids(cx), [19, 20, 21, 22]);
    assert!(r.texts(cx).contains(&"filter: 0".to_string()));
}

#[gpui::test]
fn no_tags_means_no_filter(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    assert!(r.exists(cx, ids::TAG_FILTER_BUTTON));
    let switch = |cx: &mut TestAppContext, key: &str| {
        let fut = r.mock.keitora().projects.set_active_project(key);
        futures::executor::block_on(fut).unwrap();
        cx.run_until_parked();
    };
    switch(cx, "proj");
    assert!(!r.exists(cx, ids::TAG_FILTER_BUTTON));
    switch(cx, "my-game");
    assert!(r.exists(cx, ids::TAG_FILTER_BUTTON));
    assert!(!r.filter_open(cx));
}

#[gpui::test]
fn the_open_lane_shows_the_release_affordance_for_an_assigned_card(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.lift(cx, 15);
    assert_eq!(r.chip(cx, "open").as_deref(), Some("Release"));
    let open = cx.read(|cx| r.board.read(cx).store().open_lane().unwrap().decision);
    assert_eq!(open, Some(Decision::Release));
    r.press(cx, "escape");
    assert_eq!(
        cx.read(|cx| r.board.read(cx).store().row("bravo").unwrap().decision),
        None
    );
    let done = cx.read(|cx| r.board.read(cx).done_lane().read(cx).props().lane.decision);
    assert_eq!(done, None);
}

#[gpui::test]
fn a_card_dropped_on_the_inspector_does_nothing(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.lift(cx, 20);
    let to = r.centre(cx, ids::INSPECTOR);
    r.move_to(cx, to);
    assert_eq!(r.over(cx), None, "the panel is no drop target");
    r.release_at(cx, to);
    assert_eq!(r.actions(), []);
    assert!(!r.dragging(cx));
    assert!(r.open_ids(cx).contains(&20));
}

// ── The cards region (keyboard) ─────────────────────────────────────────────

impl Rig {
    fn focus_cards(&self, cx: &mut TestAppContext) {
        let f = cx.read(|cx| self.board.read(cx).cards_focus().clone());
        self.win(cx, |w, cx| w.focus(&f, cx));
        cx.run_until_parked();
    }

    fn cards_focused(&self, cx: &mut TestAppContext) -> bool {
        let f = cx.read(|cx| self.board.read(cx).cards_focus().clone());
        self.win(cx, |w, _| f.is_focused(w))
    }

    fn selected(&self, cx: &mut TestAppContext) -> Option<i64> {
        cx.read(|cx| self.board.read(cx).store().selected())
    }
}

#[gpui::test]
fn focusing_the_cards_selects_nothing_and_the_arrows_move_the_selection(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    let open_ids = r.open_ids(cx);
    assert!(open_ids.len() >= 3, "{open_ids:?}");
    r.focus_cards(cx);
    assert_eq!(r.selected(cx), None, "focus alone selects nothing");
    r.press(cx, "down");
    assert_eq!(r.selected(cx), Some(open_ids[0]), "the first card");
    r.press(cx, "down");
    assert_eq!(r.selected(cx), Some(open_ids[1]));
    r.press(cx, "up");
    assert_eq!(r.selected(cx), Some(open_ids[0]));
    r.press(cx, "end");
    assert_eq!(r.selected(cx), open_ids.last().copied());
    r.press(cx, "home");
    assert_eq!(r.selected(cx), Some(open_ids[0]));
    // Right crosses into the rows: their first shown row's first card.
    r.press(cx, "right");
    let first_row = cx.read(|cx| {
        r.board
            .read(cx)
            .store()
            .rows()
            .iter()
            .find(|row| !row.cards.is_empty())
            .map(|row| row.cards[0].id)
    });
    assert_eq!(r.selected(cx), first_row);
    assert!(r.cards_focused(cx), "the keyboard stays on the region");
}

#[gpui::test]
fn the_arrows_move_nothing_unless_the_region_itself_has_the_keyboard(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    // The board's root has the keyboard (as when the board opens): nothing moves.
    r.press(cx, "down");
    assert_eq!(r.selected(cx), None);
    // The Done lane's toggle, inside the region, has it: nothing moves either.
    r.click(cx, ids::BOARD_SHOW_DONE);
    let first = r.open_ids(cx)[0];
    r.click(cx, ids::card(first));
    assert!(
        r.cards_focused(cx),
        "a click on a card gives the region the keyboard"
    );
    // Inside the region the backlog toggle comes first, then the tag filter, the Ready
    // lane's sort button, then the Done lane's toggle.
    r.press(cx, "tab");
    assert_eq!(
        r.snapshot(cx, ids::BOARD_BACKLOG_TOGGLE).focused(),
        Some(true)
    );
    r.press(cx, "tab");
    assert_eq!(r.snapshot(cx, ids::TAG_FILTER_BUTTON).focused(), Some(true));
    r.press(cx, "tab");
    assert_eq!(r.snapshot(cx, ids::BOARD_READY_SORT).focused(), Some(true));
    r.press(cx, "tab");
    assert_eq!(r.snapshot(cx, ids::BOARD_DONE_TOGGLE).focused(), Some(true));
    assert!(!r.cards_focused(cx));
    r.press(cx, "down");
    assert_eq!(r.selected(cx), Some(first));
}

#[gpui::test]
fn enter_dispatches_an_open_card_with_one_click(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::card(20));
    r.mock.clear_log();
    r.press(cx, "enter");
    assert_eq!(
        r.actions(),
        [Action::DispatchApply {
            worktree: String::new(),
            task_id: 20
        }]
    );
    // A pending card offers nothing on Enter (Release stays in the menu).
    r.click(cx, ids::card(24));
    r.mock.clear_log();
    r.press(cx, "enter");
    assert!(r.actions().is_empty(), "{:?}", r.actions());
}

#[gpui::test]
fn a_held_enter_does_nothing(cx: &mut TestAppContext) {
    use gpui::{KeyDownEvent, Keystroke, PlatformInput};
    let r = open(cx, View::Board);
    r.click(cx, ids::card(20));
    r.mock.clear_log();
    r.win(cx, |w, cx| {
        w.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("enter").unwrap(),
                is_held: true,
                prefer_character_input: false,
            }),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(r.actions().is_empty(), "{:?}", r.actions());
}

#[gpui::test]
fn shift_f10_opens_the_menu_and_escape_gives_the_cards_the_keyboard_back(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::card(20));
    r.press(cx, "shift-f10");
    assert_eq!(r.menu_open(cx), Some(20));
    // The menu's own Left and Right never move the selection behind it.
    r.press(cx, "right");
    assert_eq!(r.selected(cx), Some(20));
    r.press(cx, "escape");
    assert_eq!(r.menu_open(cx), None);
    assert!(r.cards_focused(cx));
}

#[gpui::test]
fn a_done_card_s_menu_offers_only_reopen(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.click(cx, ids::BOARD_SHOW_DONE);
    let done = cx.read(|cx| {
        r.board
            .read(cx)
            .store()
            .done_lane()
            .and_then(|l| l.cards.first().map(|c| c.id))
    });
    let Some(done) = done else {
        panic!("the scenario has a done task");
    };
    r.click(cx, ids::card(done));
    assert_eq!(r.selected(cx), Some(done));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(done));
    assert!(r.exists(cx, menu_item_id(REOPEN_FINISHED_ITEM)));
    assert!(!r.exists(cx, menu_item_id(RELEASE_ITEM)));
    assert!(!r.exists(cx, menu_item_id(MARK_DONE)));
    r.mock.clear_log();
    r.click(cx, menu_item_id(REOPEN_FINISHED_ITEM));
    assert_eq!(r.actions(), [Action::TaskReopen { id: done }]);
}

/// Mark done is the Inspector's: an active card's menu doesn't offer it.
const MARK_DONE: &str = "Mark done";

#[gpui::test]
fn no_card_offers_mark_done(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    let active = cx.read(|cx| {
        r.board
            .read(cx)
            .store()
            .rows()
            .iter()
            .flat_map(|row| row.cards.iter())
            .find(|c| c.content.state.phase == crate::board::card::Phase::Active)
            .map(|c| c.id)
    });
    let Some(active) = active else {
        panic!("the scenario has an active task");
    };
    r.click(cx, ids::card(active));
    r.press(cx, "d");
    assert_eq!(r.menu_open(cx), Some(active));
    assert!(r.exists(cx, menu_item_id(RELEASE_ITEM)));
    assert!(!r.exists(cx, menu_item_id(MARK_DONE)));
}

#[gpui::test]
fn a_card_selected_from_the_keyboard_is_scrolled_into_view(cx: &mut TestAppContext) {
    let r = super::tests::open_sized(cx, View::Board, StateFile::memory(), 420.0);
    r.focus_cards(cx);
    r.press(cx, "down");
    r.press(cx, "right");
    assert_eq!(
        cx.read(|cx| r.board.read(cx).rows_scroll_offset()),
        0.0,
        "the first row shows"
    );
    // Down through the rows to the last one with cards.
    for _ in 0..12 {
        r.press(cx, "down");
    }
    let last_row = cx.read(|cx| {
        r.board
            .read(cx)
            .store()
            .rows()
            .iter()
            .rev()
            .find(|row| !row.cards.is_empty())
            .map(|row| row.cards.iter().map(|c| c.id).collect::<Vec<_>>())
            .unwrap_or_default()
    });
    assert!(
        last_row.contains(&r.selected(cx).unwrap()),
        "on the last row"
    );
    assert!(
        cx.read(|cx| r.board.read(cx).rows_scroll_offset()) < 0.0,
        "the rows scrolled to show it"
    );
}

#[gpui::test]
fn a_press_on_a_card_gives_the_cards_the_keyboard_so_escape_cancels_its_drag(
    cx: &mut TestAppContext,
) {
    let r = open(cx, View::Focus);
    r.click(cx, ids::view_button("board"));
    assert!(!r.cards_focused(cx));
    r.lift(cx, 19);
    assert!(
        r.cards_focused(cx),
        "the press gave the region the keyboard"
    );
    r.press(cx, "escape");
    assert!(
        cx.read(|cx| r.board.read(cx).store().drag().is_none()),
        "Escape cancelled the drag"
    );
}

/// The rows marked current, by key.
fn current_rows(r: &Rig, cx: &mut TestAppContext) -> Vec<String> {
    cx.read(|cx| {
        r.board
            .read(cx)
            .store()
            .rows()
            .iter()
            .filter(|row| row.current)
            .map(|row| row.key.to_string())
            .collect()
    })
}

fn rows_offset(r: &Rig, cx: &mut TestAppContext) -> f32 {
    cx.read(|cx| r.board.read(cx).rows_scroll_offset())
}

/// Select `name` in the rail as Ctrl+Up/Down does: the view stays.
fn rail_select(r: &Rig, cx: &mut TestAppContext, name: &str) {
    r.rail.update(cx, |rail, cx| {
        let model = rail.model().clone();
        model.update(cx, |m, cx| m.select_active_lane(name, false, cx));
    });
    cx.run_until_parked();
    r.draw(cx);
    r.draw(cx);
}

#[gpui::test]
fn the_current_worktree_row_follows_the_rail_and_scrolls_into_view(cx: &mut TestAppContext) {
    let r = open_sized(cx, View::Board, StateFile::memory(), 420.0);
    r.draw(cx);
    assert_eq!(current_rows(&r, cx), ["main"], "the rail starts on main");
    assert_eq!(rows_offset(&r, cx), 0.0, "main's row shows");

    rail_select(&r, cx, "charlie");
    assert_eq!(current_rows(&r, cx), ["charlie"], "the marker moved");
    assert!(rows_offset(&r, cx) < 0.0, "the rows scrolled to charlie");

    rail_select(&r, cx, "main");
    assert_eq!(current_rows(&r, cx), ["main"]);
    // Within the rows area's 1 px border: the least scroll that shows main's row whole.
    assert!(rows_offset(&r, cx) >= -1.0, "back up to main");
}

#[gpui::test]
fn entering_the_board_scrolls_the_current_worktree_row_into_view(cx: &mut TestAppContext) {
    let r = open_sized(cx, View::Focus, StateFile::memory(), 420.0);
    rail_select(&r, cx, "charlie");
    r.click(cx, ids::view_button("board"));
    r.draw(cx);
    r.draw(cx);
    assert_eq!(current_rows(&r, cx), ["charlie"]);
    assert!(
        rows_offset(&r, cx) < 0.0,
        "charlie's row was scrolled into view"
    );
}

/// Press and release the left button at `at`, without moving.
fn click_at(r: &Rig, cx: &mut TestAppContext, at: Point<Pixels>) {
    r.input(cx, moved(at, false));
    r.input(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
    );
    r.release_at(cx, at);
    r.draw(cx);
}

#[gpui::test]
fn clicking_a_worktree_row_makes_it_current_and_the_board_stays(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.draw(cx);
    assert_eq!(current_rows(&r, cx), ["main"]);

    let at = r.lane_point(cx, "bravo");
    click_at(&r, cx, at);
    assert_eq!(
        current_rows(&r, cx),
        ["bravo"],
        "the clicked row is current"
    );
    assert_eq!(
        cx.read(|cx| r
            .rail
            .read(cx)
            .model()
            .read(cx)
            .store()
            .focus_target()
            .worktree),
        Some("bravo".to_string()),
        "the rail followed"
    );
    assert_eq!(r.view(cx), View::Board, "the board stays up");
}

#[gpui::test]
fn clicking_a_card_selects_it_and_makes_its_worktree_current(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.draw(cx);
    let at = r.win(cx, |w, cx| {
        w.render_frame(cx);
        let b = w.find(ids::card(16)).bounds();
        point(b.left() + px(30.), b.top() + px(36.))
    });
    click_at(&r, cx, at);
    assert_eq!(cx.read(|cx| r.board.read(cx).store().selected()), Some(16));
    assert_eq!(
        current_rows(&r, cx),
        ["bravo"],
        "bravo's card click made bravo current"
    );
    assert_eq!(
        cx.read(|cx| r
            .rail
            .read(cx)
            .model()
            .read(cx)
            .store()
            .focus_target()
            .worktree),
        Some("bravo".to_string()),
        "the rail followed"
    );
    assert_eq!(
        cx.read(|cx| r.board.read(cx).store().selected()),
        Some(16),
        "kept"
    );
}

/// Moving to a worktree selects the first card in its row; an empty row selects none.
#[gpui::test]
fn moving_to_a_worktree_selects_the_first_card_in_its_row(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    let selected = |cx: &mut TestAppContext| cx.read(|cx| r.board.read(cx).store().selected());
    let go = |cx: &mut TestAppContext, name: &str| {
        cx.update(|cx| {
            let model = r.rail.read(cx).model().clone();
            model.update(cx, |m, cx| m.select_available_lane(name, cx))
        });
        cx.run_until_parked();
    };
    go(cx, "alpha");
    assert_eq!(selected(cx), Some(14), "alpha's active card leads its row");
    go(cx, "bravo");
    assert_eq!(selected(cx), Some(16));
    go(cx, "charlie");
    assert_eq!(selected(cx), None, "charlie's row is empty");
}

#[gpui::test]
fn a_card_dropped_back_on_its_own_row_leaves_the_current_worktree(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.draw(cx);
    r.lift(cx, 16);
    let to = r.lane_point(cx, "bravo");
    r.move_to(cx, to);
    r.release_at(cx, to);
    r.draw(cx);
    assert_eq!(current_rows(&r, cx), ["main"]);
}
