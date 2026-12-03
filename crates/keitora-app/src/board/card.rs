//! A task card (`board/TaskCard.tsx`): what it shows, built once when its task or lane
//! changes, and its two variants: full for the Open and Done lanes, compact (stretched to
//! the row's height) for the worktree rows.
//!
//! Every card shows one state (`keitora_surfaces::card_state`): open, backlog, pending
//! (with why it waits, or why its last send failed), sent, active, review, ready, blocked
//! or done, as a chip in its head and, for a pending card, a note under its title (a card
//! in review shows its branch there instead; a Ready card what it waits on, the worktree it
//! came from and, waiting on Merge or CI Playtest, its PR's live state). A card pending or
//! sent on its row is reserved (a dashed rail and border, the priority as a dot); a sent
//! one gets the brighter accent, a failed one the urgent border. Its actions are what its
//! state allows: Dispatch (one click, the backend picks a pool worktree) and Claim on an
//! open card, Retry on a failed one, Release on a reserved one (on hover unless it
//! failed), Reopen on a backlog card, Dispatch on a Ready card (back to the worktree it
//! left) or, once its PR is merged, Mark Done in Dispatch's place (which also parks that
//! worktree), and a card in review's or Ready card's PR, when it has one. Mark done for
//! any other card lives in the Inspector. Buttons stop the press, so they never select
//! the card or start a drag.
//!
//! A card that isn't terminal (nor in the backlog) is a drag source (GPUI's
//! `on_drag`, lifting a [`CardPreview`]). Every card has a caret that opens its menu:
//! "Dispatch to…"; a done or cancelled card's offers only Reopen. While dragged a card
//! stays in place at 40%. The open menu is drawn by the card that owns it, anchored under
//! its caret, from the board's [`MenuSlot`].
//!
//! **Cost.** GPUI redraws the whole window on every pointer move of a drag and on every
//! focus change, and a redraw renders every card again, cached views or not. So a card
//! is split into [`CardContent`] (its text, element ids and states, built once and shared
//! through an `Rc`) and [`CardFlags`] (selected, dragged, menu open: `Copy`), and its
//! render only clones `Arc`s and reads colours. It is drawn with as few elements as it
//! can be: the caret and Release exist only while the card is hovered (or the caret's
//! menu is open, or the card is selected), the tags are one element ([`Chips`]), and a
//! compact card takes its width from its text, measured once, so layout never has to.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

use crate::board::dispatch_menu::{
    bare_reason, decision_style, Decision, DecisionBorder, DecisionFill,
};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::prelude::*;
use gpui_kit::{
    anchored, deferred, div, font, point, px, quad, svg, Anchor, App, BorderStyle, BoxShadow,
    Context, Div, Element, ElementId, Entity, FocusHandle, FontWeight, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, MouseButton, Pixels, Point, Refineable, Render,
    Role, ShapedLine, SharedString, Stateful, Style, StyleRefinement, TestSupportExt, TextAlign,
    TextRun, Window,
};
use keitora_surfaces::card_state::CardState as Shown;
use keitora_surfaces::tasks::{
    ready_status, Pending, PrStatus, Priority, StatusTone, TaskStatus, TaskWithDeps,
};

use super::store::FlyIn;
use super::test_text;
use crate::assets::{icon, MONO_FONT, UI_FONT};
use crate::ids;
use crate::theme::BoardColors;

/// Tags shown on one line; the rest collapse into "+N more".
pub const MAX_VISIBLE_TAGS: usize = 3;
/// A compact card's width range (`min-w-[188px] max-w-[260px]`).
pub const COMPACT_MIN: f32 = 188.0;
pub const COMPACT_MAX: f32 = 260.0;
/// `--radius-chip`.
const RADIUS: f32 = 8.0;

/// What a lane confers on every card in it.
#[derive(Clone, Copy, Debug)]
pub struct CardContext<'a> {
    pub lane_key: &'a str,
    pub worktree_lane: bool,
    pub fly_in: Option<&'a FlyIn>,
    /// There is an actor to claim as.
    pub actor: bool,
    /// The dispatch pool has a worktree: one-click Dispatch can pick one.
    pub can_dispatch: bool,
}

/// Which of the states a card shows (its [`Shown`] state without its text).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Phase {
    #[default]
    Open,
    Backlog,
    Pending,
    /// Pending, and its last send failed.
    Failed,
    Sent,
    Active,
    /// Its agent finished; a human reviews it and marks it done.
    Review,
    /// Paused in Ready on a next step.
    Ready,
    Blocked,
    Done,
}

impl Phase {
    pub fn of(shown: &Shown) -> Phase {
        match shown {
            Shown::Open => Phase::Open,
            Shown::Backlog => Phase::Backlog,
            Shown::Pending {
                failure: Some(_), ..
            } => Phase::Failed,
            Shown::Pending { .. } => Phase::Pending,
            Shown::Sent { .. } => Phase::Sent,
            Shown::Active { .. } => Phase::Active,
            Shown::Review { .. } => Phase::Review,
            Shown::Ready { .. } => Phase::Ready,
            Shown::Blocked { .. } => Phase::Blocked,
            Shown::Done => Phase::Done,
        }
    }
}

/// A card's states, from its task, its lane and what it shows (`TaskCard`'s derivations).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CardState {
    pub phase: Phase,
    pub open: bool,
    pub terminal: bool,
    /// Pending or sent on the row it is in.
    pub reserved: bool,
    /// Sent: the brighter accent.
    pub emphasized: bool,
    /// The one-click Dispatch button.
    pub dispatch: bool,
    /// Mark Done: a Ready card whose PR is merged (in Dispatch's place).
    pub mark_done: bool,
    /// Retry: a failed send, on its row.
    pub retry: bool,
    /// Reopen: a backlog card.
    pub reopen: bool,
    pub claim: bool,
    pub release: bool,
    /// It has the menu caret (every card: a finished one's menu offers Reopen).
    pub caret: bool,
    /// Neither terminal nor in the backlog: it can be dragged (a card in review only to
    /// Ready).
    pub drag: bool,
}

impl CardState {
    pub fn failed(&self) -> bool {
        self.phase == Phase::Failed
    }

    pub fn backlog(&self) -> bool {
        self.phase == Phase::Backlog
    }
}

/// A card's states in its lane, showing `shown`.
pub fn card_state(t: &TaskWithDeps, c: &CardContext, shown: &Shown) -> CardState {
    let phase = Phase::of(shown);
    let open = t.status == TaskStatus::Open;
    let terminal = t.status.is_terminal();
    let on_lane = match shown {
        Shown::Pending { worktree, .. } | Shown::Sent { worktree } => {
            c.worktree_lane && worktree == c.lane_key
        }
        _ => false,
    };
    let backlog = phase == Phase::Backlog;
    let free = !on_lane && !backlog && open && !t.is_blocked();
    // A Ready card dispatches again (to the worktree it left, when that is in the pool).
    let resumable = phase == Phase::Ready && !t.is_blocked();
    CardState {
        phase,
        open,
        terminal,
        reserved: on_lane,
        emphasized: on_lane && phase == Phase::Sent,
        dispatch: ((free && phase == Phase::Open) || resumable) && c.can_dispatch,
        mark_done: false,
        retry: on_lane && phase == Phase::Failed,
        reopen: backlog,
        claim: free && c.actor,
        release: on_lane,
        caret: true,
        drag: !terminal && !backlog,
    }
}

impl CardState {
    /// This state, given whether the card's PR is merged (and Mark Done offered at all):
    /// a merged Ready card is finished, so Mark Done takes Dispatch's place.
    pub fn with_merged_pr(mut self, merged: bool) -> Self {
        if merged && self.phase == Phase::Ready {
            self.mark_done = true;
            self.dispatch = false;
        }
        self
    }
}

/// The state chip's text and its tooltip (`stateChip`): none for an open, blocked or done
/// card (a blocked one has its own pill, a done one its check). A Ready card's chip names
/// what it waits on (given its PR's state, `pr`), colored to match: see [`ready_chip`].
pub fn state_chip(
    shown: &Shown,
    pr: Option<&PrStatus>,
) -> Option<(Cow<'static, str>, String, Option<StatusTone>)> {
    if let Shown::Ready { from, .. } = shown {
        let title = match from {
            Some(w) => format!("paused; dispatching it resumes on @{w} when that is in the pool"),
            None => "paused until its next step is done".to_string(),
        };
        return Some(match ready_chip(shown, pr) {
            Some((text, tone)) => (text.into(), title, Some(tone)),
            None => ("ready".into(), title, None),
        });
    }
    let (text, title) = plain_chip(shown)?;
    Some((text.into(), title, None))
}

/// A Ready card's chip text and color: its PR's merge state while it waits on Merge, the
/// `[ci]` build while it waits on CI Playtest, else the step itself; `None` when it waits
/// on nothing (the chip then just says "ready").
pub fn ready_chip(shown: &Shown, pr: Option<&PrStatus>) -> Option<(String, StatusTone)> {
    match shown {
        Shown::Ready { pending, .. } => ready_status(pending.as_deref(), pr),
        _ => None,
    }
}

/// The chip of a card that isn't Ready: fixed text and its tooltip.
fn plain_chip(shown: &Shown) -> Option<(&'static str, String)> {
    match shown {
        Shown::Pending {
            reason, failure, ..
        } => Some(match failure {
            Some(f) => ("send failed", f.clone()),
            None => ("pending", bare_reason(reason).to_string()),
        }),
        Shown::Sent { worktree } => Some((
            "sent ✓",
            format!("typed into @{worktree}; waiting for its claim"),
        )),
        Shown::Active { worktree } => Some((
            "active",
            match worktree {
                Some(w) => format!("claimed by @{w}"),
                None => "claimed".to_string(),
            },
        )),
        Shown::Review { worktree } => Some((
            "review",
            match worktree {
                Some(w) => format!("@{w} finished; mark it done once reviewed"),
                None => "The agent finished; mark it done once reviewed".to_string(),
            },
        )),
        Shown::Backlog => Some((
            "backlog",
            "hidden from dispatch; reopen it to work on it".to_string(),
        )),
        _ => None,
    }
}

/// Why a pending card waits, or why its last send failed.
pub fn pending_note(shown: &Shown) -> Option<&str> {
    match shown {
        Shown::Pending {
            reason, failure, ..
        } => Some(failure.as_deref().unwrap_or_else(|| bare_reason(reason))),
        _ => None,
    }
}

/// The line under a card's title: a pending card's [`pending_note`], the branch of a card
/// in review (what the reviewer looks at), or a Ready card's [`ready_note`].
pub fn card_note<'a>(t: &'a TaskWithDeps, shown: &'a Shown) -> Option<Cow<'a, str>> {
    match shown {
        Shown::Review { .. } => t.branch.as_deref().map(Cow::Borrowed),
        Shown::Ready { .. } => ready_note(shown).map(Cow::Owned),
        _ => pending_note(shown).map(Cow::Borrowed),
    }
}

/// A Ready card's line: what it waits on and the worktree it came from, e.g. "Merge ·
/// from @alpha". Its PR's live state is in the state chip.
pub fn ready_note(shown: &Shown) -> Option<String> {
    let Shown::Ready { from, pending } = shown else {
        return None;
    };
    let pending = pending.as_deref().and_then(Pending::parse);
    let mut parts = vec![pending.map_or("waiting on…", Pending::label).to_string()];
    if let Some(w) = from {
        parts.push(format!("from @{w}"));
    }
    Some(parts.join(" · "))
}

/// The PR a card in review or in Ready links to (a cleared one, `""`, is none).
fn review_pr<'a>(t: &'a TaskWithDeps, shown: &Shown) -> Option<&'a str> {
    match shown {
        Shown::Review { .. } | Shown::Ready { .. } => t.pr_url.as_deref().filter(|u| !u.is_empty()),
        _ => None,
    }
}

/// A status tone's place in [`BoardColors::tones`].
fn tone_index(tone: StatusTone) -> usize {
    StatusTone::ALL
        .iter()
        .position(|t| *t == tone)
        .unwrap_or(StatusTone::ALL.len() - 1)
}

/// The badge id kind of a state chip.
fn chip_kind(phase: Phase) -> &'static str {
    match phase {
        Phase::Pending => "pending",
        Phase::Failed => "failed",
        Phase::Sent => "sent",
        Phase::Active => "active",
        Phase::Review => "review",
        Phase::Ready => "ready",
        Phase::Backlog => "backlog",
        Phase::Open | Phase::Blocked | Phase::Done => "state",
    }
}

/// The worktree a card was just injected into, if it is this card.
pub fn fly_for<'a>(t: &TaskWithDeps, c: &CardContext<'a>) -> Option<&'a str> {
    c.fly_in
        .filter(|f| f.id == t.id)
        .map(|f| f.worktree.as_str())
}

/// A card's element ids: the ones its states use (the rest stay empty).
#[derive(Clone, Debug, Default)]
pub struct CardIds {
    pub card: SharedString,
    pub caret: SharedString,
    pub dispatch: SharedString,
    pub mark_done: SharedString,
    pub retry: SharedString,
    pub reopen: SharedString,
    pub pr: SharedString,
    pub claim: SharedString,
    pub release: SharedString,
    pub badge: SharedString,
    pub note: SharedString,
    pub blocked: SharedString,
    pub fly: SharedString,
}

/// Everything a card shows that a selection, the menu or a drag doesn't change. Built
/// when its task or its lane's view of it changes, shared by every update after that.
#[derive(Debug)]
pub struct CardContent {
    pub id: i64,
    pub priority: Priority,
    pub state: CardState,
    /// The state it shows, as the board worked it out.
    pub shown: Shown,
    /// `#id`.
    pub id_label: SharedString,
    pub title: SharedString,
    /// The first `MAX_VISIBLE_TAGS` tags.
    pub tags: Box<[SharedString]>,
    /// How many more tags there are, and their chip ("+N more").
    pub more_tags: usize,
    pub more: Option<SharedString>,
    /// The blockers, and their pill ("blocked by #a, #b").
    pub blocked_by: Box<[i64]>,
    pub blocked: Option<SharedString>,
    /// The state chip and its tooltip.
    pub chip: Option<(SharedString, SharedString)>,
    /// A Ready card's chip color, by what it waits on.
    pub chip_tone: Option<StatusTone>,
    /// A pending card's note: why it waits, or why its send failed; a card in review's
    /// branch; a Ready card's wait.
    pub note: Option<SharedString>,
    /// A card in review's PR, opened by its PR button.
    pub pr_url: Option<SharedString>,
    /// The worktree this card was just injected into, and its line ("sent → @wt", while
    /// the card is still open).
    pub fly_in: Option<SharedString>,
    pub fly: Option<SharedString>,
    pub ids: CardIds,
    /// The natural widths (full, compact), measured on first use.
    widths: [Cell<Option<f32>>; 2],
}

impl CardContent {
    /// [`Self::with_pr`] with no PR state known.
    #[cfg(test)]
    pub fn new(t: &TaskWithDeps, state: CardState, shown: &Shown, fly_in: Option<&str>) -> Self {
        Self::with_pr(t, state, shown, fly_in, None)
    }

    /// A card's content, with the live state of its PR, which a Ready card shows.
    pub fn with_pr(
        t: &TaskWithDeps,
        state: CardState,
        shown: &Shown,
        fly_in: Option<&str>,
        pr: Option<&PrStatus>,
    ) -> Self {
        let id = t.id;
        let blocked = t.is_blocked().then(|| {
            let ids: Vec<String> = t.blocked_by.iter().map(|b| format!("#{b}")).collect();
            SharedString::from(format!("blocked by {}", ids.join(", ")))
        });
        let has_blocked = blocked.is_some();
        let more_tags = t.tags.len().saturating_sub(MAX_VISIBLE_TAGS);
        let fly = fly_in
            .filter(|_| state.open)
            .map(|w| SharedString::from(format!("sent → @{w}")));
        let (chip, chip_tone) = match state_chip(shown, pr) {
            Some((text, title, tone)) => (Some((text.into(), title.into())), tone),
            None => (None, None),
        };
        let note = card_note(t, shown).map(|n| SharedString::from(n.into_owned()));
        let pr_url = review_pr(t, shown).map(|u| SharedString::from(u.to_string()));
        // The one badge a card carries besides the blocked pill: its state chip, or the
        // done check.
        let badge = if chip.is_some() {
            ids::card_badge(id, chip_kind(state.phase))
        } else if state.terminal {
            ids::card_badge(id, "done")
        } else {
            SharedString::default()
        };
        let when =
            |on: bool, f: fn(i64) -> SharedString| if on { f(id) } else { SharedString::default() };
        let badge_when = |on: bool, kind: &str| {
            if on {
                ids::card_badge(id, kind)
            } else {
                SharedString::default()
            }
        };
        CardContent {
            id,
            priority: t.priority,
            state,
            shown: shown.clone(),
            id_label: format!("#{id}").into(),
            title: t.title.clone().into(),
            tags: t
                .tags
                .iter()
                .take(MAX_VISIBLE_TAGS)
                .map(|s| SharedString::from(s.clone()))
                .collect(),
            more_tags,
            more: (more_tags > 0).then(|| format!("+{more_tags} more").into()),
            blocked_by: t.blocked_by.clone().into(),
            blocked,
            ids: CardIds {
                card: ids::card(id),
                caret: when(state.caret, ids::card_caret),
                dispatch: when(state.dispatch, ids::card_dispatch),
                mark_done: when(state.mark_done, ids::card_mark_done),
                retry: when(state.retry, ids::card_retry),
                reopen: when(state.reopen, ids::card_reopen),
                pr: when(pr_url.is_some(), ids::card_pr),
                claim: when(state.claim, ids::card_claim),
                release: when(state.release, ids::card_release),
                badge,
                note: badge_when(note.is_some(), "note"),
                blocked: badge_when(has_blocked, "blocked"),
                fly: badge_when(fly.is_some(), "fly"),
            },
            chip,
            chip_tone,
            note,
            pr_url,
            fly_in: fly_in.map(|w| SharedString::from(w.to_string())),
            fly,
            widths: Default::default(),
        }
    }

    /// [`Self::matches_with_pr`] with no PR state known.
    #[cfg(test)]
    pub fn matches(
        &self,
        t: &TaskWithDeps,
        state: CardState,
        shown: &Shown,
        fly_in: Option<&str>,
    ) -> bool {
        self.matches_with_pr(t, state, shown, fly_in, None)
    }

    /// This content still shows `t` in `state`, its PR in state `pr` (compared without
    /// allocating, but for a Ready card's line and chip): the recompute reuses it.
    pub fn matches_with_pr(
        &self,
        t: &TaskWithDeps,
        state: CardState,
        shown: &Shown,
        fly_in: Option<&str>,
        pr: Option<&PrStatus>,
    ) -> bool {
        self.id == t.id
            && self.state == state
            && self.shown == *shown
            && self.priority == t.priority
            && *self.title == *t.title
            && self.more_tags == t.tags.len().saturating_sub(MAX_VISIBLE_TAGS)
            && self.tags.iter().map(|s| &**s).eq(t
                .tags
                .iter()
                .take(MAX_VISIBLE_TAGS)
                .map(String::as_str))
            && *self.blocked_by == *t.blocked_by
            && self.note.as_deref() == card_note(t, shown).as_deref()
            && self.ready_chip_matches(shown, pr)
            && self.pr_url.as_deref() == review_pr(t, shown)
            && self.fly_in.as_deref() == fly_in
    }

    /// A Ready card's chip still says what `pr` makes it say (any other card's chip
    /// follows its shown state alone).
    fn ready_chip_matches(&self, shown: &Shown, pr: Option<&PrStatus>) -> bool {
        if !matches!(shown, Shown::Ready { .. }) {
            return true;
        }
        let text = self.chip.as_ref().map(|(text, _)| &**text);
        match ready_chip(shown, pr) {
            Some((t, tone)) => text == Some(t.as_str()) && self.chip_tone == Some(tone),
            None => text == Some("ready") && self.chip_tone.is_none(),
        }
    }

    /// The card's natural width (`w-fit`), full or compact, measured once.
    pub fn natural_width(&self, compact: bool, m: &dyn Measure) -> f32 {
        let cell = &self.widths[usize::from(compact)];
        if let Some(w) = cell.get() {
            return w;
        }
        let w = card_width(self, compact, m);
        cell.set(Some(w));
        w
    }

    /// The labels of the card's action buttons, in order: what its action row shows
    /// (Release included while it waits for a hover).
    pub fn buttons(&self) -> Vec<&'static str> {
        let s = self.state;
        let mut out = Vec::new();
        if s.release {
            if s.retry {
                out.push("Retry");
            }
            out.push("Release");
        } else if s.reopen {
            out.push("Reopen");
        } else if s.phase == Phase::Review {
            if self.pr_url.is_some() {
                out.push(PR);
            }
        } else if s.phase == Phase::Ready {
            if s.mark_done {
                out.push(MARK_DONE);
            } else if s.dispatch {
                out.push("Dispatch");
            }
            if self.pr_url.is_some() {
                out.push(PR);
            }
        } else {
            if s.dispatch {
                out.push("Dispatch");
            }
            if s.claim {
                out.push("Claim");
            }
        }
        out
    }
}

/// A card in review's or Ready card's PR link.
pub const PR: &str = "PR ↗";
/// A merged Ready card's Mark Done button.
pub const MARK_DONE: &str = "Mark Done";

/// What changes as the user interacts: patched in place, never rebuilt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CardFlags {
    pub selected: bool,
    /// This card is being dragged: it stays in place, faded.
    pub dragging: bool,
    /// Its "Dispatch to…" menu is open.
    pub menu_open: bool,
}

/// A card as a lane draws it: its shared content and its flags. Two are equal when they
/// share the content and the flags, so comparing a lane's cards is pointer compares.
#[derive(Clone, Debug)]
pub struct CardView {
    pub content: Rc<CardContent>,
    pub flags: CardFlags,
}

impl PartialEq for CardView {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.content, &other.content) && self.flags == other.flags
    }
}

impl Deref for CardView {
    type Target = CardContent;

    fn deref(&self) -> &CardContent {
        &self.content
    }
}

/// A lane's cards, shared between the store and the views that draw them.
pub type Cards = Rc<[CardView]>;

/// The same cards: the one slice, or the same cards in the same order.
pub fn same_cards(a: &Cards, b: &Cards) -> bool {
    Rc::ptr_eq(a, b) || **a == **b
}

/// The same contents in the same order, whatever their flags: what a lane's width
/// depends on.
pub fn same_contents(a: &Cards, b: &Cards) -> bool {
    Rc::ptr_eq(a, b)
        || (a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| Rc::ptr_eq(&x.content, &y.content)))
}

// ── Width ────────────────────────────────────────────────────────────────────

/// What a text run measures: its width at a font size, in the UI or the mono font.
pub trait Measure {
    fn width(&self, text: &str, size: f32, mono: bool) -> f32;
}

/// Text widths from the window's text system (the bundled Inter and JetBrains Mono).
pub struct WindowMeasure<'a>(pub &'a Window);

impl Measure for WindowMeasure<'_> {
    fn width(&self, text: &str, size: f32, mono: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let run = text_run(
            text.len(),
            if mono { MONO_FONT } else { UI_FONT },
            Hsla::default(),
        );
        let line = self.0.text_system().shape_line(
            SharedString::from(text.to_string()),
            px(size),
            &[run],
            None,
        );
        f32::from(line.width).ceil()
    }
}

fn text_run(len: usize, family: &'static str, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font(family),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// A pill's width: its text, 8 px padding a side, and a 1 px border when it has one.
fn pill_width(m: &dyn Measure, text: &str, size: f32, bordered: bool) -> f32 {
    m.width(text, size, false) + 16.0 + if bordered { 2.0 } else { 0.0 }
}

/// The type sizes of a full and a compact card.
struct Sizes {
    id: f32,
    badge: f32,
    title: f32,
    pad_x: f32,
}

fn sizes(compact: bool) -> Sizes {
    if compact {
        Sizes {
            id: 10.0,
            badge: 9.0,
            title: 11.0,
            pad_x: 8.0,
        }
    } else {
        Sizes {
            id: 11.0,
            badge: 10.0,
            title: 12.5,
            pad_x: 10.0,
        }
    }
}

/// The gap between two card buttons.
const BUTTON_GAP: f32 = 6.0;

/// The natural width of a card (`w-fit`): its widest line (the id and badges, the title
/// (a full card's stops at 200 px), the fly-in line, the single-line tag row, the
/// buttons), inset 8 px, plus the card's padding and border. A pending card's note is
/// truncated to the card, so it never widens it. A compact card stays within 188–260 px.
pub fn card_width(c: &CardContent, compact: bool, m: &dyn Measure) -> f32 {
    const GAP: f32 = 8.0;
    let z = sizes(compact);
    let s = c.state;
    let mut head = m.width(&c.id_label, z.id, true);
    if s.reserved {
        head += GAP + 6.0;
    }
    if s.caret {
        head += GAP + CARET;
    }
    let mut badges: Vec<f32> = Vec::new();
    if let Some((chip, _)) = &c.chip {
        badges.push(pill_width(m, chip, z.badge, true));
    }
    if s.terminal {
        badges.push(m.width("✓", 13.0, false));
    }
    if let Some(b) = &c.blocked {
        badges.push(pill_width(m, b, z.badge, false));
    }
    if !badges.is_empty() {
        head += GAP + badges.iter().sum::<f32>() + GAP * (badges.len() - 1) as f32;
    }
    let title = m.width(&c.title, z.title, false);
    let title = if compact { title } else { title.min(200.0) };
    let fly = c.fly.as_ref().map_or(0.0, |l| m.width(l, 10.5, false));
    let chips = Chips::widths(c, z.badge, m);
    let tags = chips.iter().sum::<f32>() + CHIP_GAP * chips.len().saturating_sub(1) as f32;
    // The action row: each button's label and 22 px of padding and border, 6 px apart.
    let buttons = c.buttons();
    let button = buttons
        .iter()
        .map(|l| m.width(l, 11.0, false) + 22.0)
        .sum::<f32>()
        + BUTTON_GAP * buttons.len().saturating_sub(1) as f32;
    let content = [head, title, fly, tags, button]
        .into_iter()
        .fold(0.0f32, f32::max);
    // 8 px inset, the padding a side, 1 px border a side.
    let w = content + 8.0 + 2.0 * z.pad_x + 2.0;
    if compact {
        w.clamp(COMPACT_MIN, COMPACT_MAX)
    } else {
        w
    }
}

// ── Rendering ────────────────────────────────────────────────────────────────

/// `PRIORITY_BAR`: the priority's colour.
pub fn priority_color(p: Priority, b: &BoardColors) -> Hsla {
    b.priority[match p {
        Priority::Low => 0,
        Priority::Normal => 1,
        Priority::High => 2,
        Priority::Urgent => 3,
    }]
}

/// Something done to a card, by its id.
pub type CardHook = Rc<dyn Fn(i64, &mut App)>;
/// Something done to a card that needs the window (opening its menu).
pub type CardWindowHook = Rc<dyn Fn(i64, &mut Window, &mut App)>;
/// Pick a card up: GPUI's drag constructor, given the grab offset.
pub type DragHook = Rc<dyn Fn(i64, Point<Pixels>, &mut Window, &mut App) -> Entity<CardPreview>>;
/// Something done to a worktree row, by its key (a click makes it current).
pub type RowHook = Rc<dyn Fn(&str, &mut App)>;
/// The pointer entered (`true`) or left a card: the lane that draws it keeps track.
pub type HoverHook = Rc<dyn Fn(i64, bool, &mut App)>;

/// The open "Dispatch to…" menu and its card, shared by the board (which opens and
/// closes it) and the card that draws it. Not an entity, so a cached row reading it
/// isn't invalidated by every board update.
pub type MenuSlot = Rc<RefCell<Option<(i64, Entity<PopupMenu>)>>>;

/// What a card does when clicked, and what its buttons do.
pub struct CardHooks {
    pub select: CardHook,
    pub claim: CardHook,
    pub release: CardHook,
    /// One-click Dispatch: the backend picks a pool worktree.
    pub dispatch: CardHook,
    /// Retry a failed send: dispatch to the card's own row again.
    pub retry: CardHook,
    /// Bring a backlog card back to Open.
    pub reopen: CardHook,
    /// Mark done a merged Ready card, parking the worktree it came from.
    pub mark_done: CardHook,
    /// Open a card in review's PR.
    pub open_pr: CardHook,
    /// The caret: open (or close) the card's menu.
    pub menu: CardWindowHook,
    pub drag: DragHook,
    pub menu_slot: MenuSlot,
    /// A click on a worktree row outside its cards: make that worktree current.
    pub select_worktree: RowHook,
    /// The board's cards region: the selected card is its active descendant while it has
    /// the keyboard.
    pub cards_focus: FocusHandle,
}

/// What a dragged card carries (GPUI's typed drag payload).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardDrag {
    pub id: i64,
}

/// The caret's size.
const CARET: f32 = 13.0;
/// The lifted copy's scale (`scale-[1.02]`), applied to its sizes: GPUI has no element
/// transform, so neither the scale nor the 1.5° tilt can be drawn as such.
pub const PREVIEW_SCALE: f32 = 1.02;

/// How a card is drawn this frame, besides its content and flags.
#[derive(Clone, Copy, Debug)]
pub struct CardLook {
    pub compact: bool,
    /// Stretch to the parent's height (a worktree row's cards).
    pub fill: bool,
    /// The card's opacity from its animations (the fly-in fade).
    pub anim_opacity: f32,
    /// The pointer is over it: the caret and Release show.
    pub hovered: bool,
    /// A definite width (a compact card's natural width).
    pub width: Option<f32>,
    /// Its position in its lane (from 1) and the lane's size, for assistive technology.
    pub set: (usize, usize),
}

/// A card's visible primary action, what Enter does on it: Dispatch on an open card (one
/// click), Retry on a failed one, Reopen on a backlog one, else Claim where Claim shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    Dispatch,
    Retry,
    Reopen,
    Claim,
}

impl CardState {
    pub fn primary(&self) -> Option<Primary> {
        if self.dispatch {
            Some(Primary::Dispatch)
        } else if self.retry {
            Some(Primary::Retry)
        } else if self.reopen {
            Some(Primary::Reopen)
        } else if self.claim {
            Some(Primary::Claim)
        } else {
            None
        }
    }
}

/// What Enter does on a card for assistive technology (its state when Enter does nothing).
pub fn enter_hint(s: &CardState) -> Option<&'static str> {
    match s.primary() {
        Some(Primary::Dispatch) => Some("Enter dispatches"),
        Some(Primary::Retry) => Some("send failed, Enter retries"),
        Some(Primary::Reopen) => Some("in the backlog, Enter reopens"),
        Some(Primary::Claim) => Some("Enter claims"),
        None => match s.phase {
            Phase::Pending => Some("pending"),
            Phase::Sent => Some("sent"),
            Phase::Active => Some("active"),
            Phase::Review => Some("in review"),
            Phase::Ready => Some("ready"),
            _ => None,
        },
    }
}

/// A small rounded pill.
fn pill(text: SharedString, size: f32, fg: Hsla, bg: Hsla, border: Option<Hsla>) -> Div {
    let d = div()
        .flex_none()
        .whitespace_nowrap()
        .rounded_full()
        .px(px(8.))
        .font_family(UI_FONT)
        .text_size(px(size))
        .line_height(px(size * 1.4))
        .text_color(fg)
        .bg(bg)
        .child(text);
    match border {
        Some(b) => d.border_1().border_color(b),
        None => d,
    }
}

/// A card button: it acts on click and stops the press from reaching the card.
fn card_button(
    id: SharedString,
    label: &'static str,
    accent: bool,
    b: &BoardColors,
    on: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_none()
        .self_start()
        .rounded(px(RADIUS))
        .border_1()
        .px(px(10.))
        .py(px(4.))
        .text_size(px(11.))
        .line_height(px(14.))
        .cursor_pointer()
        .when(accent, |d| {
            d.border_color(b.accent)
                .bg(b.accent)
                .text_color(b.on_accent)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!accent, |d| {
            d.border_color(b.line).bg(b.bg3).text_color(b.tx1)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _: &mut Window, cx| {
            cx.stop_propagation();
            on(cx);
        })
        .child(label)
}

/// The space a hidden Release button keeps, so a card doesn't change height on hover.
const BUTTON_HEIGHT: f32 = 24.0;

/// One card.
pub fn task_card(
    card: &CardView,
    look: CardLook,
    hooks: &CardHooks,
    hover: &HoverHook,
    b: &'static BoardColors,
    window: &Window,
) -> impl IntoElement {
    let c = &*card.content;
    let s = c.state;
    let f = card.flags;
    let id = c.id;
    let compact = look.compact;
    let z = sizes(compact);
    let pc = priority_color(c.priority, b);
    // The border: a failed send, emphasized, reserved (dashed), selected (a ring), or
    // plain. A selected reserved card still shows it is selected (the ring sits outside).
    let border = if s.failed() {
        b.urgent.opacity(0.6)
    } else if s.emphasized {
        b.card_emph
    } else if s.reserved {
        b.card_reserved
    } else if f.selected {
        b.card_selected
    } else {
        b.line
    };
    let ring = f.selected;

    // Left rail: a dashed accent line for a reserved card, the priority bar otherwise.
    let rail = div().absolute().left_0().top(px(10.)).bottom(px(10.));
    let rail = if s.reserved {
        rail.w(px(0.))
            .border_l_2()
            .border_dashed()
            .border_color(if s.emphasized {
                b.rail_emph
            } else {
                b.rail_reserved
            })
    } else {
        rail.w(px(3.)).rounded(px(2.)).bg(pc)
    };

    // The head: the id (the head's own text), the reserved dot, the caret, then the
    // badges from the right.
    let show_caret = s.caret && (look.hovered || f.selected || f.menu_open);
    let mut head = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .pl(px(8.))
        .font_family(MONO_FONT)
        .text_size(px(z.id))
        .text_color(b.tx3)
        .child(c.id_label.clone())
        .when(s.reserved, |d| {
            d.child(div().flex_none().size(px(6.)).rounded_full().bg(pc))
        })
        .when(show_caret, |d| d.child(caret(c, f, hooks, b)));
    // The first badge takes the free space before it (`ml-auto` on their group).
    let mut first = true;
    let mut at_right = move || std::mem::take(&mut first);
    if let Some((text, title)) = &c.chip {
        let (fg, bg, border) = if s.failed() {
            (b.urgent, b.blocked_bg, b.urgent.opacity(0.4))
        } else if s.backlog() {
            (b.tx3, b.bg3, b.line)
        } else if let Some(tone) = c.chip_tone {
            b.tones[tone_index(tone)]
        } else {
            (b.accent_text, b.accent_dim, b.accent_pill_border)
        };
        head = head.child(test_text(
            pill(text.clone(), z.badge, fg, bg, Some(border))
                .when(at_right(), |d| d.ml_auto())
                .id(c.ids.badge.clone())
                .aria_description(title.clone())
                .test_support(),
            || text.clone(),
        ));
    }
    if s.terminal {
        head = head.child(test_text(
            div()
                .id(c.ids.badge.clone())
                .when(at_right(), |d| d.ml_auto())
                .flex_none()
                .font_family(UI_FONT)
                .text_size(px(13.))
                .text_color(b.idle)
                .child("✓")
                .test_support(),
            || "✓".into(),
        ));
    }
    if let Some(text) = &c.blocked {
        head = head.child(test_text(
            pill(text.clone(), z.badge, b.urgent, b.blocked_bg, None)
                .when(at_right(), |d| d.ml_auto())
                .id(c.ids.blocked.clone())
                .test_support(),
            || text.clone(),
        ));
    }

    let title = div()
        .pl(px(8.))
        .mt(px(if compact { 4. } else { 6. }))
        .text_size(px(z.title))
        .line_height(px(if compact { 15. } else { 17. }))
        .text_color(if s.reserved || s.backlog() {
            b.tx2
        } else {
            b.tx1
        })
        .when(compact, |d| d.line_clamp(2))
        .when(!compact, |d| d.max_w(px(200.)))
        .child(c.title.clone());

    // Why a pending card waits, or why its send failed: one truncated line.
    let note = c.note.as_ref().map(|line| {
        test_text(
            div()
                .id(c.ids.note.clone())
                .pl(px(8.))
                .mt(px(if compact { 4. } else { 6. }))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(10.))
                .line_height(px(13.))
                .text_color(if s.failed() { b.urgent } else { b.tx3 })
                .child(line.clone())
                .test_support(),
            || line.clone(),
        )
    });

    let fly = c.fly.as_ref().map(|line| {
        test_text(
            div()
                .id(c.ids.fly.clone())
                .pl(px(8.))
                .mt(px(if compact { 4. } else { 6. }))
                .text_size(px(10.5))
                .text_color(b.accent_text)
                .child(line.clone())
                .test_support(),
            || line.clone(),
        )
    });

    let tags = (!c.tags.is_empty()).then(|| {
        let chips = Chips {
            content: card.content.clone(),
            size: z.badge,
            fill: look.fill,
            top: if compact { 6. } else { 8. },
            colors: b,
        };
        let more = c.more.clone();
        test_text(chips, move || more.unwrap_or_default())
    });

    let action_mt = px(if compact { 6. } else { 10. });
    // The action row. A reserved card's Release shows on hover (always beside Retry on a
    // failed one); hidden, its space is kept.
    let shown_buttons: Vec<&'static str> = c
        .buttons()
        .into_iter()
        .filter(|l| *l != "Release" || look.hovered || s.retry)
        .collect();
    let actions = if !shown_buttons.is_empty() {
        let buttons = shown_buttons.into_iter().map(|label| {
            let (bid, accent, hook) = match label {
                "Dispatch" => (c.ids.dispatch.clone(), true, hooks.dispatch.clone()),
                MARK_DONE => (c.ids.mark_done.clone(), true, hooks.mark_done.clone()),
                "Retry" => (c.ids.retry.clone(), true, hooks.retry.clone()),
                "Reopen" => (c.ids.reopen.clone(), false, hooks.reopen.clone()),
                PR => (c.ids.pr.clone(), false, hooks.open_pr.clone()),
                "Claim" => (c.ids.claim.clone(), false, hooks.claim.clone()),
                _ => (c.ids.release.clone(), false, hooks.release.clone()),
            };
            test_text(
                card_button(bid, label, accent, b, move |cx| hook(id, cx)).test_support(),
                move || label.into(),
            )
        });
        Some(
            div()
                .flex()
                .flex_none()
                .gap(px(BUTTON_GAP))
                .pl(px(8.))
                .mt(action_mt)
                .children(buttons)
                .into_any_element(),
        )
    } else if s.release {
        Some(
            div()
                .flex_none()
                .h(px(BUTTON_HEIGHT))
                .mt(action_mt)
                .into_any_element(),
        )
    } else {
        None
    };

    let select = hooks.select.clone();
    let hover = hover.clone();
    let opacity = look.anim_opacity
        * if s.terminal || s.backlog() { 0.6 } else { 1.0 }
        * if f.dragging { 0.4 } else { 1.0 };
    // An option of its lane's list named by its title (a press selects it); React's card
    // is a clickable div, but GPUI has no plain-text fallback, so the card needs a node to
    // be read at all. The selected card is the cards region's active descendant while the
    // region has the keyboard (the board's root is an ancestor too, so the region's own
    // focus is checked).
    let active = f.selected && hooks.cards_focus.is_focused(window);
    div()
        .id(c.ids.card.clone())
        .role(Role::ListBoxOption)
        .aria_label(c.title.clone())
        .aria_selected(f.selected)
        .aria_position_in_set(look.set.0)
        .aria_size_of_set(look.set.1)
        .when_some(enter_hint(&s), |d, hint| d.aria_description(hint))
        .when(active, |d| d.aria_active_descendant())
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(border)
        .when(s.reserved, |d| d.border_dashed())
        .bg(b.bg2)
        .px(px(z.pad_x))
        .py(px(10.))
        .when_some(look.width, |d, w| d.w(px(w)))
        .when(look.fill, |d| d.h_full())
        .when(ring, |d| {
            d.shadow(vec![BoxShadow {
                color: b.card_ring,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(1.),
                inset: false,
            }])
        })
        .cursor(if s.terminal {
            gpui_kit::CursorStyle::Arrow
        } else {
            gpui_kit::CursorStyle::PointingHand
        })
        // The click selects the card, not the worktree row it sits in.
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            select(id, cx)
        })
        .on_hover(move |on, _, cx| hover(id, *on, cx))
        .when(s.drag, |d| {
            // Past GPUI's drag threshold the press becomes a drag, and the click (the
            // selection) never fires.
            let drag = hooks.drag.clone();
            d.on_drag(CardDrag { id }, move |c, offset, window, cx| {
                drag(c.id, offset, window, cx)
            })
        })
        .when(opacity < 1.0, |d| d.opacity(opacity))
        .child(rail)
        .child(head)
        .child(title)
        .children(note)
        .children(fly)
        .children(tags)
        .children(actions)
        .test_support()
}

/// A lane's chip while a card is dragged (`DecisionChip`): what a drop there does.
pub fn decision_chip(id: SharedString, d: Decision, b: &BoardColors) -> impl IntoElement {
    let clear = gpui_kit::transparent_black();
    let (fg, bg, border) = match d {
        Decision::Dispatch => (b.accent_text, b.chip_dispatch_bg, clear),
        Decision::Queue => (b.chip_queue_fg, clear, b.chip_queue_border),
        Decision::Release | Decision::Ready => (b.tx2, clear, b.line),
        Decision::Invalid => (b.tx3, clear, b.line),
    };
    let label = d.chip_label();
    test_text(
        div()
            .id(id)
            .flex_none()
            .whitespace_nowrap()
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(bg)
            .px(px(6.))
            .text_size(px(9.5))
            .line_height(px(13.))
            .text_color(fg)
            .child(label)
            .test_support(),
        || label.into(),
    )
}

/// How a lane body is drawn for its live decision (`decisionClasses`): its border
/// colour and whether it is dashed, its fill, and its opacity.
pub struct DecisionLook {
    pub border: Hsla,
    pub dashed: bool,
    pub fill: Hsla,
    pub opacity: f32,
}

pub fn decision_look(d: Decision, over: bool, b: &BoardColors) -> DecisionLook {
    let s = decision_style(Some(d), over);
    let clear = gpui_kit::transparent_black();
    DecisionLook {
        border: match s.border {
            // `color-mix(accent a%, transparent)` only fades the accent.
            DecisionBorder::Accent(a) => b.accent.opacity(a),
            DecisionBorder::None => clear,
            DecisionBorder::Line => b.line,
        },
        dashed: s.dashed,
        fill: match s.fill {
            DecisionFill::None => clear,
            DecisionFill::AccentStrong => b.drop_strong,
            DecisionFill::AccentDim => b.accent_dim,
            DecisionFill::Raised => b.bg2,
        },
        opacity: s.opacity,
    }
}

/// The caret that opens the card's "Dispatch to…" menu, and the menu while it is open,
/// anchored under it (right-aligned, 4 px below). A press on it neither selects the card
/// nor starts a drag.
fn caret(c: &CardContent, f: CardFlags, hooks: &CardHooks, b: &BoardColors) -> impl IntoElement {
    let id = c.id;
    let menu = hooks.menu.clone();
    let button = div()
        .id(c.ids.caret.clone())
        .role(Role::Button)
        .aria_label("Dispatch to…")
        .aria_expanded(f.menu_open)
        .flex()
        .flex_none()
        .items_center()
        .size(px(CARET))
        .rounded(px(3.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            menu(id, window, cx);
        })
        .child(
            svg()
                .path(icon("chevron-down"))
                .size(px(CARET))
                .text_color(if f.menu_open { b.tx1 } else { b.tx3 }),
        )
        .test_support();
    let popup = f
        .menu_open
        .then(|| {
            hooks
                .menu_slot
                .borrow()
                .as_ref()
                .filter(|(card, _)| *card == id)
                .map(|(_, menu)| menu.clone())
        })
        .flatten();
    match popup {
        None => button.into_any_element(),
        Some(menu) => div()
            .relative()
            .flex_none()
            .child(button)
            .child(
                div().absolute().top(px(CARET + 4.)).right_0().child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopRight)
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(1),
                ),
            )
            .into_any_element(),
    }
}

// ── Tag chips ────────────────────────────────────────────────────────────────

/// The gap between two chips.
const CHIP_GAP: f32 = 6.0;
/// A chip's padding a side, and its border.
const CHIP_PAD: f32 = 8.0;
const CHIP_BORDER: f32 = 1.0;
/// The row's inset from the card's edge.
const CHIP_INSET: f32 = 8.0;
/// The gap above the row when it sits at the bottom of a filled card.
const CHIP_FILL_GAP: f32 = 6.0;

/// A card's tags (and "+N more") as one element: a single layout node whose chips are
/// painted as rounded quads and shaped lines, rather than a row div with a div and a
/// text element per chip.
pub struct Chips {
    content: Rc<CardContent>,
    size: f32,
    /// At the bottom of a filled card (`mt-auto`), or below the title.
    fill: bool,
    top: f32,
    colors: &'static BoardColors,
}

impl Chips {
    /// Each chip's text, with whether it is the muted "+N more".
    fn items(c: &CardContent) -> impl Iterator<Item = (&SharedString, bool)> {
        c.tags
            .iter()
            .map(|t| (t, false))
            .chain(c.more.iter().map(|m| (m, true)))
    }

    /// Each chip's width: its text, its padding and its border.
    pub fn widths(c: &CardContent, size: f32, m: &dyn Measure) -> Vec<f32> {
        Chips::items(c)
            .map(|(t, _)| m.width(t, size, false) + 2.0 * (CHIP_PAD + CHIP_BORDER))
            .collect()
    }

    fn line_height(&self) -> f32 {
        self.size * 1.4
    }
}

impl Element for Chips {
    type RequestLayoutState = Vec<ShapedLine>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Vec<ShapedLine>) {
        let b = self.colors;
        let lines: Vec<ShapedLine> = Chips::items(&self.content)
            .map(|(text, muted)| {
                let run = text_run(text.len(), UI_FONT, if muted { b.tx3 } else { b.tx2 });
                window
                    .text_system()
                    .shape_line(text.clone(), px(self.size), &[run], None)
            })
            .collect();
        let width = lines
            .iter()
            .map(|l| f32::from(l.width) + 2.0 * (CHIP_PAD + CHIP_BORDER))
            .sum::<f32>()
            + CHIP_GAP * lines.len().saturating_sub(1) as f32;
        let height = self.line_height() + 2.0 * CHIP_BORDER;
        let refinement = StyleRefinement::default()
            .flex_none()
            .w(px(CHIP_INSET + width))
            .h(px(height + if self.fill { CHIP_FILL_GAP } else { 0.0 }));
        let refinement = if self.fill {
            refinement.mt_auto()
        } else {
            refinement.mt(px(self.top))
        };
        let mut style = Style::default();
        style.refine(&refinement);
        (window.request_layout(style, [], cx), lines)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui_kit::Bounds<Pixels>,
        _: &mut Vec<ShapedLine>,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: gpui_kit::Bounds<Pixels>,
        lines: &mut Vec<ShapedLine>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let b = self.colors;
        let line_h = self.line_height();
        let h = line_h + 2.0 * CHIP_BORDER;
        let mut x = f32::from(bounds.origin.x) + CHIP_INSET;
        let y = f32::from(bounds.origin.y) + if self.fill { CHIP_FILL_GAP } else { 0.0 };
        for line in lines.iter() {
            let w = f32::from(line.width) + 2.0 * (CHIP_PAD + CHIP_BORDER);
            let chip = gpui_kit::Bounds::new(point(px(x), px(y)), gpui_kit::size(px(w), px(h)));
            window.paint_quad(quad(
                chip,
                px(h / 2.0),
                b.bg3,
                px(CHIP_BORDER),
                b.line,
                BorderStyle::Solid,
            ));
            let origin = point(px(x + CHIP_PAD + CHIP_BORDER), px(y + CHIP_BORDER));
            let _ = line.paint(origin, px(line_h), TextAlign::Left, None, window, cx);
            x += w + CHIP_GAP;
        }
    }
}

// ── The lifted copy ──────────────────────────────────────────────────────────

/// The lifted copy of a dragged card (React's `DragOverlay`): its id and title on a
/// raised card, ringed in the accent. It draws at the pointer less the grab offset, so
/// its top-left starts on the card's. The original's size isn't known to GPUI's drag
/// constructor, so the copy takes its content's width within a compact card's range.
pub struct CardPreview {
    pub id_label: SharedString,
    pub title: SharedString,
}

impl CardPreview {
    pub fn new(id: i64, title: SharedString) -> Self {
        CardPreview {
            id_label: format!("#{id}").into(),
            title,
        }
    }
}

impl Render for CardPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let b = &crate::theme::RailTheme::of(cx).derived().board;
        let s = PREVIEW_SCALE;
        let label = (self.id_label.clone(), self.title.clone());
        test_text(
            div()
                .id(ids::CARD_DRAG_PREVIEW)
                .flex()
                .flex_col()
                .min_w(px(COMPACT_MIN * s))
                .max_w(px(COMPACT_MAX * s))
                .rounded(px(RADIUS * s))
                .border_1()
                .border_color(b.preview_ring)
                .bg(b.bg2)
                .px(px(10. * s))
                .py(px(10. * s))
                .font_family(UI_FONT)
                .shadow(vec![
                    BoxShadow {
                        color: b.preview_lift,
                        offset: point(px(0.), px(8.)),
                        blur_radius: px(24.),
                        spread_radius: px(0.),
                        inset: false,
                    },
                    BoxShadow {
                        color: b.preview_ring,
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(1.),
                        inset: false,
                    },
                ])
                .cursor_grabbing()
                .child(
                    div()
                        .pl(px(8. * s))
                        .font_family(MONO_FONT)
                        .text_size(px(11. * s))
                        .text_color(b.tx3)
                        .child(self.id_label.clone()),
                )
                .child(
                    div()
                        .pl(px(8. * s))
                        .mt(px(6. * s))
                        .max_w(px(200. * s))
                        .text_size(px(12.5 * s))
                        .line_height(px(17. * s))
                        .text_color(b.tx1)
                        .child(self.title.clone()),
                )
                .test_support(),
            move || format!("{} {}", label.0, label.1).into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::tasks::Task;

    fn task(id: i64, status: TaskStatus, assigned: Option<&str>) -> TaskWithDeps {
        let mut t = Task::new(id, "t", status);
        t.assigned_to = assigned.map(str::to_string);
        TaskWithDeps::new(t)
    }

    fn ctx(lane: &str, worktree: bool) -> CardContext<'_> {
        CardContext {
            lane_key: lane,
            worktree_lane: worktree,
            fly_in: None,
            actor: true,
            can_dispatch: true,
        }
    }

    fn content(t: &TaskWithDeps, c: &CardContext, shown: &Shown) -> CardContent {
        CardContent::new(t, card_state(t, c, shown), shown, fly_for(t, c))
    }

    fn pending(wt: &str, failure: Option<&str>) -> Shown {
        Shown::Pending {
            worktree: wt.into(),
            reason: format!("pending: @{wt} is busy"),
            failure: failure.map(String::from),
        }
    }

    fn sent(wt: &str) -> Shown {
        Shown::Sent {
            worktree: wt.into(),
        }
    }

    #[test]
    fn a_terminal_card_has_a_caret_but_no_drag() {
        let done = card_state(
            &task(3, TaskStatus::Done, None),
            &ctx("done", false),
            &Shown::Done,
        );
        // Its caret opens a menu that offers Reopen.
        assert!(done.caret && !done.drag && done.terminal);
        let open = card_state(
            &task(1, TaskStatus::Open, None),
            &ctx("open", false),
            &Shown::Open,
        );
        assert!(open.caret && open.drag);
    }

    #[test]
    fn a_reserved_card_is_pending_failed_or_sent() {
        let t = task(1, TaskStatus::Open, Some("alpha"));
        let p = card_state(&t, &ctx("alpha", true), &pending("alpha", None));
        assert!(p.reserved && !p.emphasized && !p.retry && p.phase == Phase::Pending);
        assert!(
            p.release && !p.claim && !p.dispatch,
            "reserved cards offer Release only"
        );
        let f = card_state(
            &t,
            &ctx("alpha", true),
            &pending("alpha", Some("herdr down")),
        );
        assert!(f.failed() && f.retry && f.release);
        let s = card_state(&t, &ctx("alpha", true), &sent("alpha"));
        assert!(s.emphasized && s.reserved && !s.retry);
    }

    #[test]
    fn only_its_own_worktree_lane_reserves_a_card() {
        let t = task(1, TaskStatus::Open, Some("alpha"));
        let shown = pending("alpha", None);
        assert!(!card_state(&t, &ctx("bravo", true), &shown).reserved);
        assert!(!card_state(&t, &ctx("open", false), &shown).reserved);
        let active = task(2, TaskStatus::Active, Some("alpha"));
        let m = card_state(
            &active,
            &ctx("alpha", true),
            &Shown::Active {
                worktree: Some("alpha".into()),
            },
        );
        assert!(!m.reserved && !m.release && !m.claim && !m.dispatch);
    }

    #[test]
    fn an_open_card_offers_dispatch_and_claim() {
        let t = task(1, TaskStatus::Open, None);
        let s = card_state(&t, &ctx("open", false), &Shown::Open);
        assert!(s.dispatch && s.claim);
        assert_eq!(s.primary(), Some(Primary::Dispatch));
        let c = content(&t, &ctx("open", false), &Shown::Open);
        assert_eq!(c.buttons(), ["Dispatch", "Claim"]);
        // No pool: no Dispatch, and Enter claims.
        let mut no_pool = ctx("open", false);
        no_pool.can_dispatch = false;
        let s = card_state(&t, &no_pool, &Shown::Open);
        assert!(!s.dispatch && s.claim);
        assert_eq!(s.primary(), Some(Primary::Claim));
    }

    #[test]
    fn claim_needs_an_open_unblocked_card_and_an_actor() {
        let t = task(1, TaskStatus::Open, None);
        let mut no_actor = ctx("open", false);
        no_actor.actor = false;
        assert!(!card_state(&t, &no_actor, &Shown::Open).claim);
        let mut blocked = t.clone();
        blocked.blocked_by = vec![18, 4];
        let shown = Shown::Blocked { by: vec![18, 4] };
        let c = content(&blocked, &ctx("open", false), &shown);
        assert!(!c.state.claim && !c.state.dispatch);
        assert_eq!(c.blocked.as_deref(), Some("blocked by #18, #4"));
        assert!(c.chip.is_none(), "the blocked pill is its state");
    }

    #[test]
    fn a_backlog_card_reopens_and_is_not_dragged() {
        let t = task(1, TaskStatus::Backlog, None);
        let s = card_state(&t, &ctx("open", false), &Shown::Backlog);
        assert!(s.reopen && s.caret && !s.drag && !s.claim && !s.dispatch);
        assert_eq!(s.primary(), Some(Primary::Reopen));
        let c = content(&t, &ctx("open", false), &Shown::Backlog);
        assert_eq!(c.buttons(), ["Reopen"]);
        assert_eq!(&*c.ids.badge, "card-backlog:1");
        assert_eq!(&*c.ids.reopen, "card-reopen:1");
    }

    /// A card in review stays on its lane: no dispatch or claim (it drags only to Ready);
    /// it offers its PR and shows its branch under its title. Mark done is the Inspector's.
    #[test]
    fn a_card_in_review_offers_its_pr_and_stays_put() {
        let mut t = task(4, TaskStatus::Review, Some("alpha"));
        t.task.branch = Some("feat/x".into());
        t.task.pr_url = Some("https://example.com/pr/4".into());
        let shown = Shown::Review {
            worktree: Some("alpha".into()),
        };
        let s = card_state(&t, &ctx("alpha", true), &shown);
        assert_eq!(s.phase, Phase::Review);
        assert!(s.caret && s.drag && !s.claim && !s.dispatch && !s.release);
        assert_eq!(s.primary(), None);
        assert_eq!(enter_hint(&s), Some("in review"));
        let c = content(&t, &ctx("alpha", true), &shown);
        assert_eq!(c.buttons(), [PR]);
        assert_eq!(c.note.as_deref(), Some("feat/x"));
        assert_eq!(&*c.ids.badge, "card-review:4");
        assert_eq!(&*c.ids.pr, "card-pr:4");
        assert_eq!(
            state_chip(&shown, None),
            Some((
                "review".into(),
                "@alpha finished; mark it done once reviewed".into(),
                None
            ))
        );
        assert!(c.matches(&t, s, &shown, None));
        // A new branch rebuilds it.
        let mut moved = t.clone();
        moved.task.branch = Some("feat/y".into());
        assert!(!c.matches(&moved, s, &shown, None));
        // No PR, no button at all; nor for one cleared to "".
        t.task.pr_url = None;
        let c = content(&t, &ctx("alpha", true), &shown);
        assert!(c.buttons().is_empty());
        t.task.pr_url = Some(String::new());
        let c = content(&t, &ctx("alpha", true), &shown);
        assert!(c.buttons().is_empty());
    }

    // stateChip
    #[test]
    fn labels_pending_failed_sent_active_and_backlog_cards() {
        let chip = |s: &Shown| state_chip(s, None).map(|(t, title, _)| (t.into_owned(), title));
        assert_eq!(
            chip(&pending("a", None)),
            Some(("pending".into(), "@a is busy".to_string()))
        );
        assert_eq!(
            chip(&pending("a", Some("herdr down"))),
            Some(("send failed".into(), "herdr down".to_string()))
        );
        assert_eq!(chip(&sent("a")).unwrap().0, "sent ✓");
        assert_eq!(
            chip(&Shown::Active {
                worktree: Some("a".into())
            }),
            Some(("active".into(), "claimed by @a".to_string()))
        );
        assert_eq!(chip(&Shown::Backlog).unwrap().0, "backlog");
        assert_eq!(chip(&Shown::Open), None);
        assert_eq!(chip(&Shown::Done), None);
    }

    /// A Ready card's chip names what it waits on in that step's color; waiting on Merge,
    /// its PR's live state takes the step's place.
    #[test]
    fn a_ready_card_chip_names_and_colors_what_it_waits_on() {
        let ready = |pending: Option<&str>| Shown::Ready {
            from: None,
            pending: pending.map(str::to_string),
        };
        assert_eq!(
            state_chip(&ready(Some("editor_playtest")), None),
            Some((
                "Editor Playtest".into(),
                "paused until its next step is done".into(),
                Some(StatusTone::Blue)
            ))
        );
        let queued = PrStatus {
            url: "u".into(),
            merge: "queued".into(),
            ci: "no_ci_push".into(),
        };
        let (text, _, tone) = state_chip(&ready(Some("merge")), Some(&queued)).unwrap();
        assert_eq!((&*text, tone), ("Queued", Some(StatusTone::Orange)));
        let (text, _, tone) = state_chip(&ready(None), None).unwrap();
        assert_eq!((&*text, tone), ("ready", None));
        assert_eq!(tone_index(StatusTone::Green), 0);
        assert_eq!(tone_index(StatusTone::Gray), 6);
    }

    #[test]
    fn a_pending_card_notes_why_it_waits_or_why_its_send_failed() {
        let t = task(4, TaskStatus::Open, Some("alpha"));
        let c = content(&t, &ctx("alpha", true), &pending("alpha", None));
        assert_eq!(c.note.as_deref(), Some("@alpha is busy"));
        assert_eq!(&*c.ids.note, "card-note:4");
        assert_eq!(&*c.ids.badge, "card-pending:4");
        let f = content(
            &t,
            &ctx("alpha", true),
            &pending("alpha", Some("herdr down")),
        );
        assert_eq!(f.note.as_deref(), Some("herdr down"));
        assert_eq!(&*f.ids.badge, "card-failed:4");
        assert_eq!(f.buttons(), ["Retry", "Release"]);
        assert_eq!(&*f.ids.retry, "card-retry:4");
        assert_eq!(f.state.primary(), Some(Primary::Retry));
        let s = content(&t, &ctx("alpha", true), &sent("alpha"));
        assert_eq!(s.note, None);
    }

    #[test]
    fn enter_hints_follow_the_state() {
        let t = task(1, TaskStatus::Open, Some("alpha"));
        let hint = |shown: &Shown| enter_hint(&card_state(&t, &ctx("alpha", true), shown));
        assert_eq!(hint(&pending("alpha", None)), Some("pending"));
        assert_eq!(
            hint(&pending("alpha", Some("x"))),
            Some("send failed, Enter retries")
        );
        assert_eq!(hint(&sent("alpha")), Some("sent"));
        let open = task(2, TaskStatus::Open, None);
        assert_eq!(
            enter_hint(&card_state(&open, &ctx("open", false), &Shown::Open)),
            Some("Enter dispatches")
        );
    }

    #[test]
    fn terminal_cards_and_the_tag_overflow() {
        let mut t = task(9, TaskStatus::Cancelled, None);
        t.task.tags = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        let c = content(&t, &ctx("done", false), &Shown::Done);
        assert!(c.state.terminal && !c.state.claim);
        assert_eq!(&*c.ids.badge, "card-done:9");
        assert_eq!(&*c.tags, ["a", "b", "c"].map(SharedString::from));
        assert_eq!(c.more.as_deref(), Some("+2 more"));
        t.task.tags.truncate(3);
        assert_eq!(content(&t, &ctx("done", false), &Shown::Done).more, None);
    }

    #[test]
    fn the_fly_in_line_shows_while_the_card_is_open() {
        let fly = FlyIn {
            id: 1,
            worktree: "alpha".into(),
        };
        let mut c = ctx("alpha", true);
        c.fly_in = Some(&fly);
        let t = task(1, TaskStatus::Open, Some("alpha"));
        let m = content(&t, &c, &sent("alpha"));
        assert_eq!(m.fly.as_deref(), Some("sent → @alpha"));
        assert_eq!(&*m.ids.fly, "card-fly:1");
        let other = task(2, TaskStatus::Open, Some("alpha"));
        assert_eq!(content(&other, &c, &pending("alpha", None)).fly_in, None);
        let active = task(1, TaskStatus::Active, Some("alpha"));
        let shown = Shown::Active {
            worktree: Some("alpha".into()),
        };
        assert_eq!(content(&active, &c, &shown).fly, None);
    }

    #[test]
    fn only_the_ids_a_card_uses_are_made() {
        let t = task(4, TaskStatus::Open, Some("alpha"));
        let c = content(&t, &ctx("alpha", true), &sent("alpha"));
        assert_eq!(&*c.ids.card, "card:4");
        assert_eq!(&*c.ids.release, "card-release:4");
        assert_eq!(&*c.ids.badge, "card-sent:4");
        assert!(c.ids.claim.is_empty() && c.ids.dispatch.is_empty() && c.ids.retry.is_empty());
        let open = task(5, TaskStatus::Open, None);
        let o = content(&open, &ctx("open", false), &Shown::Open);
        assert_eq!(&*o.ids.dispatch, "card-dispatch:5");
        assert!(o.ids.badge.is_empty());
    }

    #[test]
    fn content_matches_its_task_until_something_it_shows_changes() {
        let mut t = task(5, TaskStatus::Open, None);
        t.task.tags = vec!["ui".into()];
        let c = ctx("open", false);
        let shown = Shown::Open;
        let state = card_state(&t, &c, &shown);
        let made = CardContent::new(&t, state, &shown, None);
        assert!(made.matches(&t, state, &shown, None));
        // A field the card doesn't show changes nothing.
        let mut quiet = t.clone();
        quiet.task.description = "more words".into();
        assert!(made.matches(&quiet, state, &shown, None));
        let mut renamed = t.clone();
        renamed.task.title = "other".into();
        assert!(!made.matches(&renamed, state, &shown, None));
        let mut tagged = t.clone();
        tagged.task.tags.push("bug".into());
        assert!(!made.matches(&tagged, state, &shown, None));
        let mut blocked = t.clone();
        blocked.blocked_by = vec![1];
        assert!(!made.matches(&blocked, state, &shown, None));
        let mut urgent = t.clone();
        urgent.task.priority = Priority::Urgent;
        assert!(!made.matches(&urgent, state, &shown, None));
        assert!(!made.matches(&t, CardState::default(), &shown, None));
        assert!(!made.matches(&t, state, &shown, Some("alpha")));
        // A pending card's reason is part of what it shows.
        let p = pending("alpha", None);
        let made = CardContent::new(&t, state, &p, None);
        assert!(!made.matches(&t, state, &pending("bravo", None), None));
    }

    #[test]
    fn card_views_compare_by_content_and_flags() {
        let t = task(1, TaskStatus::Open, None);
        let c = Rc::new(content(&t, &ctx("open", false), &Shown::Open));
        let a = CardView {
            content: c.clone(),
            flags: CardFlags::default(),
        };
        let mut b = a.clone();
        assert_eq!(a, b);
        b.flags.selected = true;
        assert_ne!(a, b);
        let other = CardView {
            content: Rc::new(content(&t, &ctx("open", false), &Shown::Open)),
            flags: CardFlags::default(),
        };
        assert_ne!(a, other, "an equal content built again is another content");
        let (x, y): (Cards, Cards) = (vec![a.clone()].into(), vec![b.clone()].into());
        assert!(!same_cards(&x, &y));
        assert!(same_contents(&x, &y), "the flags don't count for the width");
        assert!(same_cards(&x, &x.clone()));
    }

    /// 6 px a character, whatever the font.
    struct Fixed;

    impl Measure for Fixed {
        fn width(&self, text: &str, _: f32, _: bool) -> f32 {
            text.chars().count() as f32 * 6.0
        }
    }

    /// Counts what it measures.
    struct Counting(Cell<usize>);

    impl Measure for Counting {
        fn width(&self, text: &str, _: f32, _: bool) -> f32 {
            self.0.set(self.0.get() + 1);
            text.len() as f32
        }
    }

    #[test]
    fn a_cards_width_is_its_widest_line() {
        let mut t = task(19, TaskStatus::Open, None);
        t.task.title = "x".repeat(5);
        let mut no_pool = ctx("open", false);
        no_pool.can_dispatch = false;
        let c = |t: &TaskWithDeps| content(t, &no_pool, &Shown::Open);
        // The Claim button (5 × 6 + 22 = 52) is the widest line.
        assert_eq!(card_width(&c(&t), false, &Fixed), 52.0 + 30.0);
        // With Dispatch beside it: 8 × 6 + 22 + 6 + 52.
        let both = content(&t, &ctx("open", false), &Shown::Open);
        assert_eq!(card_width(&both, false, &Fixed), 70.0 + 6.0 + 52.0 + 30.0);
        // A long title stops at its 200 px cap.
        t.task.title = "x".repeat(100);
        assert_eq!(card_width(&c(&t), false, &Fixed), 200.0 + 30.0);
        // Four tags: three chips and "+1 more", on one line.
        t.task.title = "x".into();
        t.task.tags = ["ui", "input", "polish", "a11y"].map(String::from).to_vec();
        let chips = [2, 5, 6, 7]
            .map(|n| n as f32 * 6.0 + 18.0)
            .iter()
            .sum::<f32>()
            + 18.0;
        assert_eq!(card_width(&c(&t), false, &Fixed), chips + 30.0);
    }

    #[test]
    fn a_compact_cards_width_stays_in_its_range_and_is_measured_once() {
        let mut t = task(19, TaskStatus::Open, Some("alpha"));
        t.task.title = "x".repeat(5);
        let shown = pending("alpha", None);
        let c = content(&t, &ctx("alpha", true), &shown);
        assert_eq!(card_width(&c, true, &Fixed), COMPACT_MIN);
        t.task.title = "x".repeat(100);
        let c = content(&t, &ctx("alpha", true), &shown);
        assert_eq!(card_width(&c, true, &Fixed), COMPACT_MAX, "the title wraps");
        let m = Counting(Cell::new(0));
        let w = c.natural_width(true, &m);
        let n = m.0.get();
        assert!(n > 0);
        assert_eq!(c.natural_width(true, &m), w);
        assert_eq!(m.0.get(), n, "cached");
        c.natural_width(false, &m);
        assert!(m.0.get() > n, "the full width is its own");
    }

    #[test]
    fn priorities_follow_the_css_tokens() {
        use crate::theme::RailTheme;
        let dark = RailTheme::dark().derived().board;
        let light = RailTheme::light().derived().board;
        assert_eq!(priority_color(Priority::Urgent, &dark), dark.urgent);
        assert_eq!(priority_color(Priority::High, &dark), dark.priority[2]);
        assert_eq!(
            priority_color(Priority::Low, &light),
            priority_color(Priority::Low, &dark)
        );
        assert_ne!(
            priority_color(Priority::Normal, &light),
            priority_color(Priority::Normal, &dark)
        );
    }
}
