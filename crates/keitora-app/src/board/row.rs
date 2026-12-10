//! One worktree row (`board/WorktreeRow.tsx`): a 128 px band with the name column
//! (`WORKTREE` eyebrow, the name, flashing while a card flies in, and its status line, or
//! "no dispatch" outside the dispatch pool) and the row's compact cards wrapping beside
//! it, or a "no task" chip. An empty offline row is dimmed. The current worktree's row
//! (the rail's selected one) carries an accent bar on its left edge. A click on a row
//! outside its cards makes that worktree current; a card's click selects the card.
//!
//! Each row is its own entity, drawn by the board as a cached view, so a task change
//! re-renders only the rows whose props changed. The fly-in fade (0.22 s) runs on one
//! animation driver per row, as the rail's groups do, and reads its progress from the
//! executor's clock; under reduced motion it doesn't run and the cards draw at rest.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, Animation, AnimationExt, ClickEvent, Context, FontWeight, IntoElement, Render, Role,
    ScrollHandle, SharedString, TestSupportExt, Window,
};

use super::card::{
    decision_chip, decision_look, task_card, CardHooks, CardLook, HoverHook, WindowMeasure,
    COMPACT_MIN,
};
use super::store::RowProps;
use super::test_text;
use crate::ids;
use crate::motion;
use crate::theme::RailTheme;

/// A worktree row's height.
pub const ROW_HEIGHT: f32 = 128.0;
/// The name column's width.
pub const NAME_WIDTH: f32 = 118.0;
/// Why a row outside the dispatch pool takes no tasks, and how to change that.
pub const NO_DISPATCH_HINT: &str =
    "Not in the dispatch pool: it takes no tasks (worktree menu → Accept dispatched tasks)";
/// The current worktree's accent bar width.
pub const CURRENT_BAR: f32 = 3.0;
/// What a screen reader hears on the current worktree's cards list.
pub const CURRENT_DESCRIPTION: &str = "current worktree";
/// The fly-in fade: opacity 0 → 1.
pub const FLY_FADE: Duration = Duration::from_millis(220);

/// A row's animation driver while a card fades in: loops on the shared clock
/// and re-renders the row at most `PULSE_FPS` times a second. Its own value is unused;
/// the cards read their progress from the executor's clock (`RowMotion`). Moving the
/// one-shot fade into the scene, as the rail's pulses are, so the row stops re-rendering
/// for it is follow-up work.
fn driver() -> Animation {
    Animation::new(motion::BLOCK_PULSE)
        .repeat_synced()
        .with_max_fps(motion::PULSE_FPS)
}

/// The driver of a row with nothing animating: done after its first frame, so it never
/// re-renders anything, and the cards keep the same element ids either way.
fn idle() -> Animation {
    Animation::new(Duration::from_millis(1))
}

/// How far the pointer may move between press and release for a row click: GPUI's drag
/// threshold. A card dragged and dropped back on its own row is no click on the row.
const CLICK_SLOP: f32 = 2.0;

/// Whether a click on a row makes its worktree current: a press and release in place
/// (not the end of a card's drag), or a keyboard activation.
pub fn row_click_selects(e: &ClickEvent) -> bool {
    match e {
        ClickEvent::Mouse(m) => {
            let d = m.up.position - m.down.position;
            let (dx, dy) = (f32::from(d.x), f32::from(d.y));
            dx * dx + dy * dy <= CLICK_SLOP * CLICK_SLOP
        }
        ClickEvent::Keyboard(_) | ClickEvent::Touch(_) => true,
    }
}

/// A card's opacity `elapsed` into its fly-in fade; `None` once it is fully shown.
pub fn fade_opacity(elapsed: Duration) -> Option<f32> {
    (elapsed < FLY_FADE).then(|| elapsed.as_secs_f32() / FLY_FADE.as_secs_f32())
}

/// When the row's fly-in started, kept across props updates.
#[derive(Default, Debug)]
pub struct RowMotion {
    /// The flying-in card, and since when.
    fly_since: Option<(i64, Instant)>,
}

impl RowMotion {
    /// Note the card that just flew in, at `now`.
    pub fn track(&mut self, props: &RowProps, now: Instant) {
        let fly = props
            .cards
            .iter()
            .find(|c| c.fly_in.is_some())
            .map(|c| c.id);
        self.fly_since = match (fly, self.fly_since) {
            (Some(id), Some((was, since))) if was == id => Some((id, since)),
            (Some(id), _) => Some((id, now)),
            (None, _) => None,
        };
    }

    /// A card's animated opacity at `now` (1 at rest), and whether anything still runs.
    pub fn opacity(&self, id: i64, now: Instant) -> (f32, bool) {
        let fade = self
            .fly_since
            .filter(|(f, _)| *f == id)
            .and_then(|(_, at)| fade_opacity(now.saturating_duration_since(at)));
        (fade.unwrap_or(1.0), fade.is_some())
    }
}

pub struct RowView {
    props: RowProps,
    hooks: Rc<CardHooks>,
    /// The card under the pointer, and the hook its cards report it through.
    hovered: Option<i64>,
    hover: HoverHook,
    ids: RowIds,
    motion: RowMotion,
    /// The cards box's scroll, for revealing a card the keyboard selected (and where
    /// each card sits, for moving between rows).
    scroll: ScrollHandle,
    #[cfg(any(test, feature = "perf"))]
    renders: u64,
}

/// The row's element ids, made once.
struct RowIds {
    row: SharedString,
    status: SharedString,
    pulse: SharedString,
    cards: SharedString,
    chip: SharedString,
}

impl RowView {
    /// Scroll card `id` into view in the row's box (the keyboard selected it), and draw.
    pub fn reveal(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(ix) = self.props.cards.iter().position(|c| c.id == id) {
            self.scroll.scroll_to_item(ix);
            cx.notify();
        }
    }

    /// Each card's horizontal centre as last laid out (none before the first layout), for
    /// moving between rows to the nearest card.
    pub fn card_centres(&self) -> Vec<Option<f32>> {
        (0..self.props.cards.len())
            .map(|ix| {
                self.scroll
                    .bounds_for_item(ix)
                    .map(|b| f32::from(b.center().x))
            })
            .collect()
    }

    pub fn new(props: RowProps, hooks: Rc<CardHooks>, cx: &mut Context<Self>) -> Self {
        let mut motion = RowMotion::default();
        motion.track(&props, cx.background_executor().now());
        let me = cx.weak_entity();
        let hover: HoverHook = Rc::new(move |id, on, cx| {
            let _ = me.update(cx, |r, cx| r.set_hovered(id, on, cx));
        });
        let row = ids::board_row(&props.key);
        RowView {
            scroll: ScrollHandle::new(),
            ids: RowIds {
                cards: format!("{row}-cards").into(),
                status: format!("{row}-status").into(),
                row,
                pulse: ids::row_pulse(&props.key),
                chip: ids::decision_chip(&props.key),
            },
            props,
            hooks,
            hovered: None,
            hover,
            motion,
            #[cfg(any(test, feature = "perf"))]
            renders: 0,
        }
    }

    /// New props from the store; re-renders this row only.
    pub fn set_props(&mut self, props: RowProps, cx: &mut Context<Self>) {
        self.motion.track(&props, cx.background_executor().now());
        self.props = props;
        cx.notify();
    }

    /// The pointer entered or left one of the row's cards: its caret and Release show
    /// while it is over it.
    fn set_hovered(&mut self, id: i64, on: bool, cx: &mut Context<Self>) {
        let next = hover_next(self.hovered, id, on);
        if next != self.hovered {
            self.hovered = next;
            cx.notify();
        }
    }

    #[cfg(any(test, feature = "perf"))]
    pub fn renders(&self) -> u64 {
        self.renders
    }

    #[cfg(test)]
    pub fn props(&self) -> &RowProps {
        &self.props
    }
}

/// The hovered card after the pointer entered (`on`) or left card `id`: leaving a card
/// that is no longer the hovered one changes nothing.
pub fn hover_next(hovered: Option<i64>, id: i64, on: bool) -> Option<i64> {
    match (on, hovered) {
        (true, _) => Some(id),
        (false, Some(h)) if h == id => None,
        (false, h) => h,
    }
}

impl Render for RowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(any(test, feature = "perf"))]
        {
            self.renders += 1;
        }
        let b = &RailTheme::of(cx).derived().board;
        let p = &self.props;
        let reduce = cx.reduce_motion();
        let now = cx.background_executor().now();
        let measure = WindowMeasure(window);
        let mut running = false;
        let n = p.cards.len();
        let cards: Vec<_> = p
            .cards
            .iter()
            .enumerate()
            .map(|(ix, c)| {
                let (opacity, live) = if reduce {
                    (1.0, false)
                } else {
                    self.motion.opacity(c.id, now)
                };
                running |= live;
                let look = CardLook {
                    compact: true,
                    fill: true,
                    anim_opacity: opacity,
                    hovered: self.hovered == Some(c.id),
                    width: Some(c.natural_width(true, &measure)),
                    set: (ix + 1, n),
                };
                task_card(c, look, &self.hooks, &self.hover, b, window)
            })
            .collect();
        let label_name = p.label.clone();
        let empty = p.cards.is_empty().then(|| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .min_w(px(COMPACT_MIN))
                .h_full()
                .rounded(px(4.))
                .border_1()
                .border_dashed()
                .border_color(b.empty_border)
                .px(px(10.))
                .text_size(px(10.))
                .text_color(b.tx3)
                .child("no task")
        });
        let name = div()
            .w(px(NAME_WIDTH))
            .flex_none()
            .rounded(px(8.))
            .px(px(4.))
            .py(px(2.))
            .pr(px(12.))
            .when(p.flash, |d| d.bg(b.accent_dim))
            .child(
                div()
                    .text_size(px(8.))
                    .line_height(px(11.))
                    .text_color(b.tx3)
                    .child("WORKTREE"),
            )
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(15.))
                    .line_height(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(b.tx1)
                    .child(p.label.clone()),
            )
            .child({
                let status = p.status.clone();
                test_text(
                    div()
                        .id(self.ids.status.clone())
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(9.5))
                        .line_height(px(13.))
                        .text_color(b.tx3)
                        .when(!p.in_pool, |d| d.aria_description(NO_DISPATCH_HINT))
                        .child(p.status.clone())
                        .test_support(),
                    move || status,
                )
            })
            .when_some(p.decision, |d, dec| {
                d.child(
                    div()
                        .flex()
                        .mt(px(4.))
                        .child(decision_chip(self.ids.chip.clone(), dec, b)),
                )
            });
        // While a card is dragged, the divider gives way to the decision's border (all
        // sides, rounded), so the two never fight over the colour.
        let look = p.decision.map(|d| decision_look(d, p.over, b));
        let opacity =
            if p.empty_offline { 0.6 } else { 1.0 } * look.as_ref().map_or(1.0, |l| l.opacity);
        let label = p.label.clone();
        let select = {
            let (hook, key) = (self.hooks.select_worktree.clone(), p.key.clone());
            move |e: &ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                if row_click_selects(e) {
                    hook(&key, cx);
                }
            }
        };
        let row = div()
            .id(self.ids.row.clone())
            .on_click(select)
            .when(!p.current, |d| d.cursor_pointer())
            .flex()
            .flex_none()
            .items_stretch()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(14.))
            .py(px(6.))
            .when_some(look, |d, l| {
                d.rounded(px(8.))
                    .border_1()
                    .border_color(l.border)
                    .when(l.dashed, |d| d.border_dashed())
                    .bg(l.fill)
            })
            .when(p.decision.is_none() && !p.last, |d| {
                d.border_b_1().border_color(b.line)
            })
            .when(opacity < 1.0, |d| d.opacity(opacity))
            .child(name)
            .child(
                div()
                    .id(self.ids.cards.clone())
                    // The row's cards as a list (the board's cards region moves through
                    // them).
                    .role(Role::ListBox)
                    .aria_label(label_name)
                    .when(p.current, |d| d.aria_description(CURRENT_DESCRIPTION))
                    .aria_orientation(gpui_kit::accesskit::Orientation::Horizontal)
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .max_h_full()
                    .gap(px(8.))
                    .overflow_y_scroll()
                    .children(cards)
                    .children(empty),
            )
            .when(p.current, |d| {
                d.relative().child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(CURRENT_BAR))
                        .bg(b.accent),
                )
            })
            .test_support();
        // Always wrapped, so the cards' element ids don't change as animations start
        // and stop.
        test_text(row, move || label).with_animation(
            self.ids.pulse.clone(),
            if running { driver() } else { idle() },
            |row, _| row,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::card::{CardContent, CardFlags, CardState, CardView};
    use keitora_surfaces::card_state::CardState as Shown;
    use keitora_surfaces::tasks::{Task, TaskStatus, TaskWithDeps};
    use keitora_surfaces::SessionState;

    #[test]
    fn the_driver_loops_synced_and_capped() {
        let a = driver();
        assert!(!a.oneshot && a.synced);
        assert_eq!(a.max_fps, Some(motion::PULSE_FPS));
        assert!(idle().oneshot);
    }

    fn card(id: i64, fly: bool) -> CardView {
        let mut t = Task::new(id, "t", TaskStatus::Open);
        t.assigned_to = Some("alpha".into());
        let t = TaskWithDeps::new(t);
        let shown = Shown::Sent {
            worktree: "alpha".into(),
        };
        let state = CardState {
            open: true,
            reserved: true,
            release: true,
            caret: true,
            ..CardState::default()
        };
        CardView {
            content: Rc::new(CardContent::new(&t, state, &shown, fly.then_some("alpha"))),
            flags: CardFlags::default(),
        }
    }

    fn props(cards: Vec<CardView>) -> RowProps {
        RowProps {
            key: "alpha".into(),
            label: "alpha".into(),
            state: SessionState::Idle,
            status: "idle · ready".into(),
            in_pool: true,
            empty_offline: false,
            cards: cards.into(),
            flash: false,
            last: false,
            decision: None,
            over: false,
            current: false,
        }
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn hovering_follows_the_card_entered_last() {
        assert_eq!(hover_next(None, 1, true), Some(1));
        assert_eq!(hover_next(Some(1), 2, true), Some(2));
        // Leaving a card after entering the next one keeps the next.
        assert_eq!(hover_next(Some(2), 1, false), Some(2));
        assert_eq!(hover_next(Some(2), 2, false), None);
    }

    #[test]
    fn the_fade_runs_for_its_duration() {
        assert_eq!(fade_opacity(MS(0)), Some(0.0));
        assert!((fade_opacity(MS(110)).unwrap() - 0.5).abs() < 1e-3);
        assert_eq!(fade_opacity(MS(220)), None);
    }

    #[test]
    fn a_flying_card_fades_in_from_when_it_arrived() {
        let t0 = Instant::now();
        let mut m = RowMotion::default();
        m.track(&props(vec![card(2, true)]), t0);
        let (o, live) = m.opacity(2, t0 + MS(110));
        assert!(live && (o - 0.5).abs() < 1e-3);
        assert_eq!(m.opacity(3, t0 + MS(110)), (1.0, false));
        assert_eq!(m.opacity(2, t0 + MS(300)), (1.0, false));
        m.track(&props(vec![card(2, false)]), t0 + MS(400));
        assert_eq!(m.opacity(2, t0 + MS(410)), (1.0, false));
    }

    fn mouse_click(dy: f32) -> ClickEvent {
        use gpui_kit::{
            point, Modifiers, MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent,
        };
        let at = point(px(10.), px(10.));
        ClickEvent::Mouse(MouseClickEvent {
            down: MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            },
            up: MouseUpEvent {
                button: MouseButton::Left,
                position: point(at.x, at.y + px(dy)),
                modifiers: Modifiers::default(),
                click_count: 1,
            },
        })
    }

    #[test]
    fn a_row_click_is_a_press_and_release_in_place() {
        assert!(row_click_selects(&mouse_click(0.0)));
        assert!(row_click_selects(&mouse_click(CLICK_SLOP)));
        // A card dragged and dropped back on its own row.
        assert!(!row_click_selects(&mouse_click(30.0)));
    }
}
