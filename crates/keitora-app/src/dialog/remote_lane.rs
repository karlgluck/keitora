//! The new-lane-on-a-host dialog: the folder on the host (typed, in the host's own form),
//! the agent to start there, and Cancel and Open. Enter submits. While the terminal is
//! opened the fields are disabled and Escape does nothing; a refusal shows inline and keeps
//! what was typed. Success closes it with the lane.
//!
//! The folder is sent to the host as it is typed. It is never resolved, opened or checked
//! on this machine.

use std::future::Future;
use std::sync::Arc;

use gpui_kit::base::TestTextExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, App, Context, Entity, Focusable, Render, SharedString, Subscription, TestSupportExt,
    Window,
};
use keitora_surfaces::providers::cli_title;
use keitora_surfaces::{CliKind, Hosts, RemoteLane, CLI_KINDS};

use super::frame::{error_line, footer, frame, on, section_label, Button, Frame, Tone};
use super::{Ctl, Host, Keys, Reply};
use crate::assets::UI_FONT;
use crate::ids;
use crate::theme::{hsla, RailTheme};

pub const WIDTH: f32 = 440.;
pub const BUSY_NOTE: &str = "Opening a terminal on the host…";
/// What a lane on another machine cannot do, said before it is opened.
pub const LIMITS_NOTE: &str =
    "A lane on another machine is a terminal only: git, the diff, the task board, hooks, \
     resuming and pasting files need the host's disk and are not available.";

/// The dialog's title for the host rex lists as `label`.
/// What the folder has to be: the host is asked, and a folder that is not there opens
/// nothing.
pub const FOLDER_HINT: &str =
    "The full path of a folder already on the host, as the host writes it: /home/me/proj or \
     C:/repos/proj. A folder the host does not have is refused and nothing is started.";
/// How the agent is started there.
pub const AGENT_HINT: &str =
    "The agent is started by typing its name in the host's shell, so it has to be installed \
     there and on the shell's PATH. If it is not, the shell says so in the lane.";

pub fn title(label: &str) -> String {
    format!("New lane on {label}")
}

/// Ask for a folder and an agent and open the lane on the host `host_id`: the lane, or
/// `None` when the user cancelled.
pub fn ask(
    host: &Host,
    hosts: Arc<dyn Hosts>,
    host_id: String,
    label: String,
    cx: &mut App,
) -> impl Future<Output = Option<RemoteLane>> {
    let (reply, rx) = Reply::new();
    host.open(
        Box::new(move |ctl, window, cx| {
            reply.release_with(&ctl);
            let keys = Keys::new();
            let k = keys.clone();
            let form = cx.new(|cx| Form::new(hosts, host_id, reply, ctl.clone(), k, window, cx));
            #[cfg(feature = "perf")]
            scripted::opened(form.downgrade());
            let focus = form.read(cx).input.read(cx).focus_handle(cx);
            let title = title(&label);
            keys.open_dialog(window, cx, move |dialog, _, cx| {
                let busy = form.read(cx).busy;
                let f = Frame::new(title.clone(), WIDTH)
                    .description(LIMITS_NOTE)
                    .busy(busy);
                let submit = form.downgrade();
                frame(
                    dialog,
                    &f,
                    &ctl,
                    Some(form.clone().into_any_element()),
                    None,
                    cx,
                )
                // It closes itself once the lane is open.
                .on_ok(move |_, _, cx| {
                    let _ = submit.update(cx, |f, cx| f.submit(cx));
                    false
                })
            });
            focus.focus(window, cx);
        }),
        cx,
    );
    async move { rx.await.ok() }
}

struct Form {
    input: Entity<InputState>,
    cli: CliKind,
    busy: bool,
    error: Option<SharedString>,
    hosts: Arc<dyn Hosts>,
    host_id: String,
    reply: Reply<RemoteLane>,
    ctl: Ctl,
    keys: Keys,
    _input: Subscription,
}

impl Form {
    fn new(
        hosts: Arc<dyn Hosts>,
        host_id: String,
        reply: Reply<RemoteLane>,
        ctl: Ctl,
        keys: Keys,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("/home/me/proj"));
        // The Open button follows the text.
        let sub = cx.subscribe(&input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Form {
            input,
            cli: CliKind::Claude,
            busy: false,
            error: None,
            hosts,
            host_id,
            reply,
            ctl,
            keys,
            _input: sub,
        }
    }

    fn folder(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    /// Busy or not: Escape and the backdrop read it when the dialog is built.
    fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
        self.ctl.refresh(cx);
    }

    fn pick(&mut self, cli: CliKind, cx: &mut Context<Self>) {
        if !self.busy && self.cli != cli {
            self.cli = cli;
            cx.notify();
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let folder = self.folder(cx);
        if self.busy || folder.is_empty() {
            return;
        }
        self.error = None;
        self.set_busy(true, cx);
        let create = (self.hosts).remote_lane_create(&self.host_id, &folder, self.cli);
        cx.spawn(async move |this, cx| {
            let result = create.await;
            let _ = this.update(cx, |f, cx| {
                // Gone meanwhile (the quit dialog preempted it): the result is ignored.
                if !f.ctl.is_current() {
                    return;
                }
                match result {
                    Ok(lane) => {
                        f.reply.send(lane);
                        f.ctl.close(cx);
                    }
                    Err(e) => {
                        f.error = Some(e.message().to_string().into());
                        f.set_busy(false, cx);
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
        let busy = self.busy;
        let empty = self.folder(cx).is_empty();
        let this = cx.weak_entity();
        let ctl = self.ctl.clone();
        let agents: Vec<_> = CLI_KINDS
            .into_iter()
            .map(|cli| {
                let tone = if cli == self.cli {
                    Tone::Accent
                } else {
                    Tone::Ghost
                };
                Button::new(ids::remote_lane_agent(cli.as_str()), cli_title(cli), tone)
                    .disabled(busy)
                    .stop(&self.keys, cx)
                    .on_click(on(&this, move |f, cx| f.pick(cli, cx)))
            })
            .collect();
        let hint = |text: &'static str| {
            div()
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(hsla(t.tx3))
                .child(text)
                .test_text(text)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(8.))
            .font_family(UI_FONT)
            .child(section_label("Folder on the host", None, 0., cx))
            .child(
                div()
                    .id(ids::REMOTE_LANE_FOLDER)
                    .aria_label("Folder on the host")
                    .child(Input::new(&self.input).disabled(busy))
                    .test_support(),
            )
            .child(hint(FOLDER_HINT))
            .child(section_label("Agent", None, 0., cx))
            .child(div().flex().flex_wrap().gap(px(8.)).children(agents))
            .child(hint(AGENT_HINT))
            .when(busy, |d| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(hsla(t.tx3))
                        .child(BUSY_NOTE)
                        .test_text(BUSY_NOTE),
                )
            })
            .children(
                self.error
                    .clone()
                    .map(|e| error_line(ids::REMOTE_LANE_ERROR, e, cx)),
            )
            .child(
                div().mt(px(14.)).child(footer([
                    Button::new(ids::REMOTE_LANE_CANCEL, "Cancel", Tone::Ghost)
                        .disabled(busy)
                        .stop(&self.keys, cx)
                        .on_click(move |_, cx| ctl.close(cx)),
                    Button::new(
                        ids::REMOTE_LANE_OK,
                        if busy { "Opening…" } else { "Open" },
                        Tone::Primary,
                    )
                    .disabled(busy || empty)
                    .stop(&self.keys, cx)
                    .on_click(on(&this, |f, cx| f.submit(cx))),
                ])),
            )
    }
}

/// A scripted run's hold on the open dialog: it fills the folder field and runs the Open
/// button's own submit. Only a `perf` build has it.
#[cfg(feature = "perf")]
pub mod scripted {
    use std::cell::RefCell;

    use gpui_kit::{App, WeakEntity, Window};
    use keitora_surfaces::CliKind;

    use super::Form;

    thread_local! {
        static OPEN: RefCell<Option<WeakEntity<Form>>> = const { RefCell::new(None) };
    }

    pub(super) fn opened(form: WeakEntity<Form>) {
        OPEN.with(|o| *o.borrow_mut() = Some(form));
    }

    fn form() -> Option<gpui_kit::Entity<Form>> {
        OPEN.with(|o| o.borrow().as_ref().and_then(WeakEntity::upgrade))
    }

    /// Whether the dialog is open and still the window's current one.
    pub fn is_open(cx: &App) -> bool {
        form().is_some_and(|f| f.read(cx).ctl.is_current())
    }

    /// Type `folder`, pick `cli` and press Open. `false` when no dialog is open.
    pub fn open_lane(folder: &str, cli: CliKind, window: &mut Window, cx: &mut App) -> bool {
        let Some(form) = form().filter(|f| f.read(cx).ctl.is_current()) else {
            return false;
        };
        let input = form.read(cx).input.clone();
        input.update(cx, |i, cx| i.set_value(folder.to_owned(), window, cx));
        form.update(cx, |f, cx| {
            f.pick(cli, cx);
            f.submit(cx);
        });
        true
    }

    /// The refusal the dialog shows, if its last Open was refused.
    pub fn error(cx: &App) -> Option<String> {
        form().and_then(|f| f.read(cx).error.as_ref().map(ToString::to_string))
    }
}
