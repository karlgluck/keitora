//! The task form (`TaskFormDialog.tsx`): New task from the board, Edit task from the
//! inspector. Title (with the focus), Priority (a select), Tags (a comma-separated field
//! with the project's tags offered under it, `TagInput.tsx`), URL (by default the task's
//! pull request), Blocked by (edit only: the ids of the tasks this one depends on) and
//! Description (several lines).
//!
//! A new task with a URL is created, then given its URL. An edit saves the fields, the tags
//! and the URL only when they changed, then the dependency edges
//! as a diff: removals first, so swapping one blocker for another never trips the cycle
//! check on an edge that is about to go. A refusal part-way leaves what applied (the board
//! follows the change events) and shows the error.
//!
//! As React's has no `<form>`, Enter never submits: it is a newline in the description,
//! picks a highlighted tag, opens the priority list, and does nothing in the title. Only
//! the submit button is disabled while saving; Escape, the backdrop and Cancel still close
//! the dialog (the write still lands, and the board follows its change event).
//!
//! The tag list takes the field's own Up, Down, Enter and Escape with `capture_action`
//! while it shows (it is above the dialog in the key dispatch, so a shown list gets Escape
//! before the dialog does), and lets them through when it is hidden.

pub mod rules;

use std::future::Future;
use std::sync::Arc;

use crate::dialog::task_form::rules::{
    apply_tag, current_token, dep_changes, format_task_ids, parse_tags, parse_task_ids, same_tags,
    tag_suggestions, url_patch, validate_title, FormMode,
};
use gpui_kit::base::TestTextExt;
use gpui_kit::component::input::{
    Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp, Textarea, TextareaState,
};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::IndexPath;
use gpui_kit::prelude::*;
use gpui_kit::{
    anchored, deferred, div, px, App, Context, Entity, Focusable, Render, SharedString,
    Subscription, TestSupportExt, Window,
};
use keitora_surfaces::tasks::{Priority, TaskUpdatePatch};
use keitora_surfaces::{BackendError, Tasks};

use super::frame::{
    error_line, footer, frame, on, section_label, Button, Frame, Tone, CARD_RADIUS, CHIP_RADIUS,
};
use super::{Ctl, Host, Keys, Reply};
use crate::assets::{MONO_FONT, UI_FONT};
use crate::ids;
use crate::theme::{hsla, RailTheme};

/// React's width.
pub const WIDTH: f32 = 460.;
/// The tag list's width: the field's (the dialog's less its padding).
const LIST_WIDTH: f32 = WIDTH - 40.;

/// The priorities, as the select lists them (wire spellings, React's order).
const PRIORITIES: [Priority; 4] = [
    Priority::Low,
    Priority::Normal,
    Priority::High,
    Priority::Urgent,
];

/// What the form opens on.
#[derive(Clone, Debug)]
pub enum Seed {
    /// A new task; the project's tags are offered in the Tags field.
    New { tag_options: Vec<String> },
    /// An existing task's fields, tags, URL and direct dependencies; the project's tags
    /// are offered in the Tags field.
    Edit {
        id: i64,
        title: String,
        priority: Priority,
        description: String,
        tags: Vec<String>,
        url: Option<String>,
        blocked_by: Vec<i64>,
        tag_options: Vec<String>,
    },
}

impl Seed {
    pub fn mode(&self) -> FormMode {
        match self {
            Seed::New { .. } => FormMode::New,
            Seed::Edit { .. } => FormMode::Edit,
        }
    }
}

/// Open the form; true once the task was saved.
pub fn ask(
    host: &Host,
    tasks: Arc<dyn Tasks>,
    seed: Seed,
    cx: &mut App,
) -> impl Future<Output = bool> {
    let (reply, rx) = Reply::new();
    host.open(
        Box::new(move |ctl, window, cx| {
            reply.release_with(&ctl);
            let mode = seed.mode();
            let keys = Keys::new();
            let k = keys.clone();
            let form = cx.new(|cx| Form::new(tasks, seed, reply, ctl.clone(), k, window, cx));
            let focus = form.read(cx).title.read(cx).focus_handle(cx);
            keys.open_dialog(window, cx, move |dialog, _, cx| {
                let f = Frame::new(mode.title(), WIDTH).description(mode.description());
                frame(
                    dialog,
                    &f,
                    &ctl,
                    Some(form.clone().into_any_element()),
                    None,
                    cx,
                )
            });
            focus.focus(window, cx);
        }),
        cx,
    );
    async move { rx.await.unwrap_or(false) }
}

type PriorityState = SelectState<SearchableVec<&'static str>>;

/// What an edit started from: the save diffs against it.
struct Editing {
    id: i64,
    tags: Vec<String>,
    url: Option<String>,
    blocked_by: Vec<i64>,
    /// The "Blocked by" field.
    field: Entity<InputState>,
}

pub struct Form {
    /// The task an edit saves to (none for a new task).
    edit: Option<Editing>,
    title: Entity<InputState>,
    priority: Entity<PriorityState>,
    tags: Entity<InputState>,
    /// The task's URL (by default its pull request).
    url: Entity<InputState>,
    description: Entity<TextareaState>,
    tag_options: Vec<String>,
    /// The project's tags to offer for the field as it is now.
    suggestions: Vec<String>,
    /// The tag list is open (it shows when it also has suggestions).
    list_open: bool,
    highlight: Option<usize>,
    busy: bool,
    err: Option<SharedString>,
    tasks: Arc<dyn Tasks>,
    reply: Reply<bool>,
    ctl: Ctl,
    keys: Keys,
    _subs: Vec<Subscription>,
}

impl Form {
    fn new(
        tasks: Arc<dyn Tasks>,
        seed: Seed,
        reply: Reply<bool>,
        ctl: Ctl,
        keys: Keys,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (edit, title, priority, description, tags, url, tag_options) = match seed {
            Seed::New { tag_options } => (
                None,
                String::new(),
                Priority::Normal,
                String::new(),
                Vec::new(),
                String::new(),
                tag_options,
            ),
            Seed::Edit {
                id,
                title,
                priority,
                description,
                tags,
                url,
                blocked_by,
                tag_options,
            } => {
                let shown = format_task_ids(&blocked_by);
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("#12, #15")
                        .default_value(shown)
                });
                let shown_url = url.clone().unwrap_or_default();
                let editing = Editing {
                    id,
                    tags: tags.clone(),
                    url,
                    blocked_by,
                    field,
                };
                (
                    Some(editing),
                    title,
                    priority,
                    description,
                    tags,
                    shown_url,
                    tag_options,
                )
            }
        };
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("What needs doing?")
                .default_value(title)
        });
        let index = PRIORITIES.iter().position(|p| *p == priority).unwrap_or(1);
        let items = SearchableVec::new(PRIORITIES.iter().map(|p| p.as_str()).collect::<Vec<_>>());
        let priority =
            cx.new(|cx| PriorityState::new(items, Some(IndexPath::new(index)), window, cx));
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Details, exit criteria…")
                .default_value(description)
        });
        let shown_tags = tags.join(", ");
        let tags = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ui, backend")
                .default_value(shown_tags)
        });
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://github.com/owner/repo/pull/1")
                .default_value(url)
        });
        let subs = vec![cx.subscribe(&tags, |f, _, ev: &InputEvent, cx| f.tags_event(ev, cx))];
        let suggestions = tag_suggestions(&tag_options, &tags.read(cx).value());
        Form {
            edit,
            title,
            priority,
            tags,
            url,
            description,
            tag_options,
            suggestions,
            list_open: false,
            highlight: None,
            busy: false,
            err: None,
            tasks,
            reply,
            ctl,
            keys,
            _subs: subs,
        }
    }

    fn mode(&self) -> FormMode {
        if self.edit.is_some() {
            FormMode::Edit
        } else {
            FormMode::New
        }
    }

    fn tags_value(&self, cx: &App) -> String {
        self.tags.read(cx).value().to_string()
    }

    /// Work the suggestions out again from the field (after an edit or a pick).
    fn refresh_suggestions(&mut self, cx: &App) {
        self.suggestions = tag_suggestions(&self.tag_options, &self.tags_value(cx));
    }

    /// The list shows while open and with something to offer.
    fn list_shown(&self) -> bool {
        self.list_open && !self.suggestions.is_empty()
    }

    /// Focus or an edit opens the list; an edit highlights the first match when a tag is
    /// being typed (none otherwise); losing the focus closes it.
    fn tags_event(&mut self, ev: &InputEvent, cx: &mut Context<Self>) {
        match ev {
            InputEvent::Focus => self.list_open = true,
            InputEvent::Blur => self.list_open = false,
            InputEvent::Change => {
                self.list_open = true;
                self.refresh_suggestions(cx);
                let typing = !current_token(&self.tags_value(cx)).is_empty();
                self.highlight = typing.then_some(0);
            }
            InputEvent::PressEnter { .. } => return,
        }
        cx.notify();
    }

    /// Up or Down: open the list and move the highlight, wrapping; from none, Down goes
    /// to the first and Up to the last.
    fn move_highlight(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let n = self.suggestions.len();
        if n == 0 {
            return false;
        }
        self.list_open = true;
        self.highlight = Some(match (self.highlight, down) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        });
        cx.notify();
        true
    }

    /// Put `tag` in place of the one being typed; the list stays open for the next.
    fn pick(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.tags.clone();
        let next = apply_tag(&self.tags_value(cx), tag);
        field.update(cx, |s, cx| s.replace_all(next, window, cx));
        self.list_open = true;
        self.highlight = None;
        self.refresh_suggestions(cx);
        cx.notify();
    }

    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.list_shown() {
            return false;
        }
        let Some(tag) = self
            .highlight
            .and_then(|i| self.suggestions.get(i).cloned())
        else {
            return false;
        };
        self.pick(&tag, window, cx);
        true
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let title = match validate_title(&self.title.read(cx).value()) {
            Ok(t) => t,
            Err(e) => {
                self.err = Some(e.into());
                cx.notify();
                return;
            }
        };
        let priority = self
            .priority
            .read(cx)
            .selected_value()
            .and_then(|v| PRIORITIES.iter().find(|p| p.as_str() == *v).copied())
            .unwrap_or_default();
        let description = self.description.read(cx).value().trim().to_string();
        let tags = parse_tags(&self.tags_value(cx));
        let url = self.url.read(cx).value().to_string();
        let save = match &self.edit {
            None => {
                let fut = self.tasks.task_new(&title, &description, priority, tags);
                let url = url_patch(None, &url);
                let tasks = Arc::clone(&self.tasks);
                cx.background_executor().spawn(async move {
                    let task = fut.await?;
                    if let Some(url) = url {
                        let patch = TaskUpdatePatch {
                            pr_url: Some(url),
                            ..Default::default()
                        };
                        tasks.task_update(task.id, patch).await?;
                    }
                    Ok::<(), BackendError>(())
                })
            }
            Some(e) => {
                let (next, invalid) = parse_task_ids(&e.field.read(cx).value());
                if !invalid.is_empty() {
                    self.err = Some(format!("Not a task id: {}", invalid.join(", ")).into());
                    cx.notify();
                    return;
                }
                let id = e.id;
                let (add, remove) = dep_changes(&e.blocked_by, &next);
                let patch = TaskUpdatePatch {
                    title: Some(title),
                    description: Some(description),
                    priority: Some(priority),
                    tags: (!same_tags(&e.tags, &tags)).then_some(tags),
                    pr_url: url_patch(e.url.as_deref(), &url),
                    ..Default::default()
                };
                let tasks = Arc::clone(&self.tasks);
                cx.background_executor().spawn(async move {
                    tasks.task_update(id, patch).await?;
                    for dep in remove {
                        tasks.task_remove_dep(id, dep).await?;
                    }
                    for dep in add {
                        tasks.task_add_dep(id, dep).await?;
                    }
                    Ok(())
                })
            }
        };
        self.busy = true;
        self.err = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = save.await;
            let _ = this.update(cx, |f, cx| {
                f.busy = false;
                // Closed meanwhile: the write landed; the board follows its event.
                if !f.ctl.is_current() {
                    return;
                }
                match result {
                    Ok(()) => {
                        f.reply.send(true);
                        f.ctl.close(cx);
                    }
                    Err(e) => {
                        f.err = Some(e.message().to_string().into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let this = cx.weak_entity();
        let ctl = self.ctl.clone();
        let field = |id: &'static str| div().id(id).flex().flex_col().gap(px(6.)).test_support();
        let blocked_by = self.edit.as_ref().map(|e| {
            field(ids::TASK_FORM_BLOCKED_BY)
                .child(section_label("Blocked by", Some("(task ids)"), 0., cx))
                .child(
                    div()
                        .id(ids::TASK_FORM_BLOCKED_BY_INPUT)
                        .font_family(MONO_FONT)
                        .child(Input::new(&e.field))
                        .test_support(),
                )
        });
        let tags =
            {
                let input = self.tags.clone();
                let shown = self.list_shown();
                let list = shown.then(|| {
                    let highlight = self.highlight;
                    div()
                        .id(ids::TASK_FORM_TAG_LIST)
                        .test_support()
                        .aria_label("Project tags")
                        .w(px(LIST_WIDTH))
                        .mt(px(4.))
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .rounded(px(CARD_RADIUS))
                        .border_1()
                        .border_color(hsla(t.line))
                        .bg(hsla(t.bg2))
                        .p(px(4.))
                        .children(self.suggestions.clone().into_iter().enumerate().map(
                            |(i, tag)| {
                                let on = highlight == Some(i);
                                let pick = tag.clone();
                                div()
                                    .id(ids::task_form_tag(&tag))
                                    .rounded(px(CHIP_RADIUS))
                                    .px(px(8.))
                                    .py(px(6.))
                                    .text_size(px(11.5))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(hsla(if on { t.tx1 } else { t.tx2 }))
                                    .when(on, |d| d.bg(hsla(t.bg3)))
                                    .cursor_pointer()
                                    .on_hover(cx.listener(move |f, hovered: &bool, _, cx| {
                                        if *hovered {
                                            f.highlight = Some(i);
                                            cx.notify();
                                        }
                                    }))
                                    // Keep the focus in the field: the list stays for the next tag.
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(cx.listener(move |f, _, window, cx| {
                                        f.pick(&pick, window, cx)
                                    }))
                                    .child(tag.clone())
                                    .test_text(tag)
                                    .test_support()
                            },
                        ))
                });
                field(ids::TASK_FORM_TAGS)
                    .child(section_label("Tags", Some("(comma-separated)"), 0., cx))
                    .child(
                        div()
                            .id(ids::TASK_FORM_TAGS_INPUT)
                            .relative()
                            .capture_action(cx.listener(|f, _: &MoveDown, _, cx| {
                                if f.move_highlight(true, cx) {
                                    cx.stop_propagation();
                                }
                            }))
                            .capture_action(cx.listener(|f, _: &MoveUp, _, cx| {
                                if f.move_highlight(false, cx) {
                                    cx.stop_propagation();
                                }
                            }))
                            .capture_action(cx.listener(|f, _: &Enter, window, cx| {
                                if f.pick_highlighted(window, cx) {
                                    cx.stop_propagation();
                                }
                            }))
                            .capture_action(cx.listener(|f, _: &Escape, _, cx| {
                                if f.list_shown() {
                                    f.list_open = false;
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                            }))
                            // A click in the field opens the list; the field takes its own
                            // mouse-down, so this listens first.
                            .capture_any_mouse_down(cx.listener(|f, _, _, cx| {
                                f.list_open = true;
                                cx.notify();
                            }))
                            .child(Input::new(&input))
                            // Drawn over the rest of the dialog, so its scroll area can't
                            // clip it.
                            .children(list.map(|list| {
                                div().absolute().top_full().left_0().child(deferred(
                                    anchored().snap_to_window().child(list.occlude()),
                                ))
                            }))
                            .test_support(),
                    )
            };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .mt(px(8.))
            .font_family(UI_FONT)
            .child(
                field(ids::TASK_FORM_TITLE)
                    .child(section_label("Title", None, 0., cx))
                    .child(Input::new(&self.title)),
            )
            .child(
                field(ids::TASK_FORM_PRIORITY)
                    .child(section_label("Priority", None, 0., cx))
                    .child(Select::new(&self.priority)),
            )
            .child(tags)
            .child(
                field(ids::TASK_FORM_URL)
                    .child(section_label(
                        "URL",
                        Some("(the pull request, by default)"),
                        0.,
                        cx,
                    ))
                    .child(
                        div()
                            .id(ids::TASK_FORM_URL_INPUT)
                            .font_family(MONO_FONT)
                            .child(Input::new(&self.url))
                            .test_support(),
                    ),
            )
            .children(blocked_by)
            .child(
                field(ids::TASK_FORM_DESCRIPTION)
                    .child(section_label("Description", None, 0., cx))
                    .child(Textarea::new(&self.description)),
            )
            .children(
                self.err
                    .clone()
                    .map(|e| error_line(ids::TASK_FORM_ERROR, e, cx)),
            )
            .child(
                div().mt(px(8.)).child(footer([
                    Button::new(ids::TASK_FORM_CANCEL, "Cancel", Tone::Ghost)
                        .stop(&self.keys, cx)
                        .on_click(move |_, cx| ctl.close(cx)),
                    Button::new(
                        ids::TASK_FORM_SUBMIT,
                        self.mode().submit_label(),
                        Tone::Primary,
                    )
                    .disabled(self.busy)
                    .stop(&self.keys, cx)
                    .on_click(on(&this, |f, cx| f.submit(cx))),
                ])),
            )
    }
}
