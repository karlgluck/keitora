//! The selected worktree's sticky note (`StickyNote.tsx`, `useStickyNote.ts`): a note
//! floating over the stage in Focus view for leaving yourself reminders about what is
//! going on in a worktree. Drag it by its header, type into it, hide it with × or Escape.
//!
//! [`StickyNotes`] follows the shell's project and worktree (nothing while the feature is
//! off): it reads the worktree's note through the Projects surface, saves typing and
//! moves after [`rules::SAVE_DEBOUNCE`], saves showing or hiding at once, and flushes a
//! pending edit to the worktree it belongs to before moving to another. The note is
//! clamped inside the stage as it is drawn and where a drag ends; a never-saved note
//! parks at the top right.
//!
//! The shell draws this view over the stage only while the note shows. Its container is
//! full-size but takes no events, so the terminal under it keeps its clicks, wheel and
//! hover; the note occludes only its own box, and the container takes the pointer only
//! while the note is dragged.

pub mod rules;

use std::sync::Arc;

use gpui_kit::base::TestTextExt;
use gpui_kit::component::input::{Escape, InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, relative, BoxShadow, Context, CursorStyle, Entity, EventEmitter, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, Role, SharedString,
    Subscription, Task, TestSupportExt, Window,
};
use keitora_surfaces::{BackendError, Projects, StickyNote};

use crate::banners::Button;
use crate::ids;
use crate::theme::{hsla, mix, RailTheme};
use rules::{
    clamp_note_position, NoteKey, NotePatch, NoteStore, Save, NOTE_HEIGHT, NOTE_WIDTH,
    SAVE_DEBOUNCE,
};

/// The textarea's placeholder.
pub const PLACEHOLDER: &str = "Notes for later…";
/// The × button's accessible name.
pub const HIDE_LABEL: &str = "Hide note";

/// What the shell hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StickyNoteEvent {
    /// The note loaded, showed or hid: the TopBar's toggle and the stage redraw.
    Changed,
}

impl EventEmitter<StickyNoteEvent> for StickyNotes {}

/// A drag of the note by its header, in window px.
#[derive(Clone, Copy, Debug)]
struct Drag {
    from: Point<Pixels>,
    start: (f64, f64),
    now: (f64, f64),
}

pub struct StickyNotes {
    projects: Arc<dyn Projects>,
    store: NoteStore,
    text: Entity<TextareaState>,
    /// The stage's size as last laid out, for clamping.
    stage: Option<(f64, f64)>,
    drag: Option<Drag>,
    /// The note read in flight (a newer one replaces it).
    load: Option<Task<()>>,
    /// The debounced save, waiting.
    debounce: Option<Task<()>>,
    _text_sub: Subscription,
}

impl StickyNotes {
    pub fn new(projects: Arc<dyn Projects>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| TextareaState::new(window, cx).placeholder(PLACEHOLDER));
        let sub = cx.subscribe(&text, |this, text, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let value = text.read(cx).value().to_string();
                this.edit(
                    NotePatch {
                        text: Some(value),
                        ..NotePatch::default()
                    },
                    false,
                    cx,
                );
            }
        });
        StickyNotes {
            projects,
            store: NoteStore::default(),
            text,
            stage: None,
            drag: None,
            load: None,
            debounce: None,
            _text_sub: sub,
        }
    }

    /// Follow the shell's worktree (`None` with no worktree or the feature off): flush what
    /// was typed for the old one and read the new one's note.
    pub fn set_target(
        &mut self,
        key: Option<NoteKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = self.store.retarget(key);
        if r == rules::Retarget::default() {
            return;
        }
        self.debounce = None;
        self.drag = None;
        if let Some(save) = r.flush {
            self.run_save(save, cx);
        }
        self.load = r.load.map(|(gen, key)| {
            let read = self.projects.sticky_note(&key.project, &key.worktree);
            cx.spawn_in(window, async move |this, cx| {
                let got = read.await;
                let _ = this.update_in(cx, |this, window, cx| this.loaded(gen, got, window, cx));
            })
        });
        cx.emit(StickyNoteEvent::Changed);
        cx.notify();
    }

    /// A read came back: show its text (a failure toasts and leaves no note).
    fn loaded(
        &mut self,
        gen: u64,
        got: Result<Option<StickyNote>, BackendError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let note = match got {
            Ok(note) => note,
            Err(e) => {
                crate::toast::failure(cx, Some("Could not load sticky note"), &e);
                return;
            }
        };
        if !self.store.loaded(gen, note) {
            return;
        }
        let text = self
            .store
            .note()
            .map(|n| n.text.clone())
            .unwrap_or_default();
        self.text.update(cx, |t, cx| t.set_value(text, window, cx));
        cx.emit(StickyNoteEvent::Changed);
        cx.notify();
    }

    /// Edit the loaded note; `immediate` saves now, otherwise after the debounce.
    fn edit(&mut self, patch: NotePatch, immediate: bool, cx: &mut Context<Self>) {
        if !self.store.update(patch) {
            return;
        }
        if immediate {
            self.debounce = None;
            self.flush(cx);
        } else {
            self.debounce = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| this.flush(cx));
            }));
        }
        cx.notify();
    }

    /// Run the pending save, if any.
    fn flush(&mut self, cx: &mut Context<Self>) {
        if let Some(save) = self.store.take_pending() {
            self.run_save(save, cx);
        }
    }

    fn run_save(&self, (key, note): Save, cx: &mut Context<Self>) {
        let save = self
            .projects
            .save_sticky_note(&key.project, &key.worktree, note);
        cx.spawn(async move |_, cx| {
            if let Err(e) = save.await {
                cx.update(|cx| {
                    crate::toast::failure(cx, Some("Could not save sticky note"), &e);
                });
            }
        })
        .detach();
    }

    /// Whether the note shows; `None` while there is no note (loading, no worktree, the
    /// feature off).
    pub fn visible(&self) -> Option<bool> {
        self.store.visible()
    }

    /// Show or hide the note (saved at once); nothing while there is no note.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = self.store.visible() {
            self.set_visible(!v, cx);
        }
    }

    fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.drag = None;
        self.edit(
            NotePatch {
                visible: Some(visible),
                ..NotePatch::default()
            },
            true,
            cx,
        );
        cx.emit(StickyNoteEvent::Changed);
    }

    /// Where the note is drawn: the drag's spot, else the stored one, clamped inside the
    /// stage once it is laid out.
    pub fn shown_pos(&self) -> Option<(f64, f64)> {
        let note = self.store.note()?;
        let want = self.drag.map_or((note.x, note.y), |d| d.now);
        Some(match self.stage {
            Some(stage) => clamp_note_position(want, (NOTE_WIDTH, NOTE_HEIGHT), stage),
            None => want,
        })
    }

    /// The stage was laid out at `size`: drawn again when it changed.
    fn record_stage(&mut self, size: (f64, f64), cx: &mut Context<Self>) {
        if self.stage != Some(size) {
            self.stage = Some(size);
            let me = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = me.update(cx, |_, cx| cx.notify());
            });
        }
    }

    fn begin_drag(&mut self, e: &MouseDownEvent, cx: &mut Context<Self>) {
        if let Some(pos) = self.shown_pos() {
            self.drag = Some(Drag {
                from: e.position,
                start: pos,
                now: pos,
            });
            cx.notify();
        }
    }

    fn drag_to(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(d) = self.drag.as_mut() {
            d.now = (
                d.start.0 + f64::from(f32::from(at.x - d.from.x)),
                d.start.1 + f64::from(f32::from(at.y - d.from.y)),
            );
            cx.notify();
        }
    }

    /// The drag ended: keep the clamped spot, so the note reopens where it was seen.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        let pos = self.shown_pos();
        self.drag = None;
        self.edit(
            NotePatch {
                pos,
                ..NotePatch::default()
            },
            true,
            cx,
        );
        cx.notify();
    }

    /// The note as loaded (tests).
    #[cfg(test)]
    pub fn note(&self) -> Option<&StickyNote> {
        self.store.note()
    }

    /// The worktree it follows (tests).
    #[cfg(test)]
    pub fn key(&self) -> Option<&NoteKey> {
        self.store.key()
    }

    /// The textarea (tests type into it).
    #[cfg(test)]
    pub fn text_state(&self) -> &Entity<TextareaState> {
        &self.text
    }
}

impl Render for StickyNotes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let me = cx.weak_entity();
        let dragging = self.drag.is_some();
        let note = self
            .store
            .note()
            .filter(|n| n.visible)
            .zip(self.store.key())
            .zip(self.shown_pos())
            .map(|((_, key), (x, y))| {
                let title = SharedString::from(key.worktree.clone());
                let close = Button::new(ids::STICKY_NOTE_CLOSE, "×", hsla(t.line))
                    .padding_x(6.)
                    .aria_label(HIDE_LABEL)
                    .tooltip(HIDE_LABEL)
                    .render(
                        &t,
                        cx.listener(|this, _, _, cx| this.set_visible(false, cx)),
                    );
                let head = div()
                    .id(ids::STICKY_NOTE_HEAD)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(hsla(t.accent).opacity(0.25))
                    .cursor(if dragging {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OpenHand
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.begin_drag(e, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .text_color(hsla(t.tx2))
                            .child(title.clone()),
                    )
                    // A press on × is a click, never the start of a drag.
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(close),
                    )
                    .test_support();
                div()
                    .id(ids::STICKY_NOTE)
                    .role(Role::Dialog)
                    .aria_label(format!("Sticky note for {title}"))
                    .absolute()
                    .left(px(x as f32))
                    .top(px(y as f32))
                    .w(px(NOTE_WIDTH as f32))
                    .h(px(NOTE_HEIGHT as f32))
                    .flex()
                    .flex_col()
                    .occlude()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(hsla(t.accent).opacity(0.45))
                    .bg(hsla(mix(t.accent, 16.0, t.bg2)))
                    .text_color(hsla(t.tx1))
                    .shadow(vec![BoxShadow {
                        color: gpui_kit::hsla(0., 0., 0., if dragging { 0.5 } else { 0.4 }),
                        offset: gpui_kit::point(px(0.), px(if dragging { 18. } else { 12. })),
                        blur_radius: px(if dragging { 44. } else { 32. }),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .when(dragging, |d| d.opacity(0.9))
                    .on_mouse_move(
                        cx.listener(|this, e: &MouseMoveEvent, _, cx| this.drag_to(e.position, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
                    )
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        cx.stop_propagation();
                        this.set_visible(false, cx);
                    }))
                    .child(head)
                    .child(
                        div()
                            .id(ids::STICKY_NOTE_TEXT)
                            .flex_1()
                            .min_h_0()
                            .p(px(6.))
                            .text_size(px(12.))
                            // A textarea sizes to its text unless given a height; fill
                            // the note's body so a click anywhere in it types.
                            .child(Textarea::new(&self.text).h(relative(1.))),
                    )
                    .test_support()
                    .test_text(title)
            });
        div()
            // The stage's size, for clamping: this layer's first child fills it.
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(b) = bounds.first() {
                    let size = (
                        f64::from(f32::from(b.size.width)),
                        f64::from(f32::from(b.size.height)),
                    );
                    let _ = me.update(cx, |this, cx| this.record_stage(size, cx));
                }
            })
            .id(ids::STICKY_NOTE_LAYER)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(div().absolute().top_0().left_0().size_full())
            // While the note is dragged the layer takes the pointer, so the drag follows it
            // across the stage and ends wherever the button comes up.
            .when(dragging, |d| {
                d.occlude()
                    .on_mouse_move(
                        cx.listener(|this, e: &MouseMoveEvent, _, cx| this.drag_to(e.position, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
                    )
            })
            .children(note)
    }
}
