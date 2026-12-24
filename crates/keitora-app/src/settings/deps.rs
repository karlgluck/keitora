//! The drawer's Dependencies section: what Keitora found for the rex server, git and each
//! agent CLI (a missing one with the command that gets or starts it), Re-check and Copy
//! details. Keitora installs none of them, so no row has an action.
//!
//! Everything is the shell's [`DepsController`]'s: this only draws it and asks it.

use crate::settings::deps_copy::{RowTone, SettingsRow, NOT_FOUND, NOT_RUNNING};
use crate::theme::color::Rgba;
use gpui_kit::base::TestTextExt;
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, Context, Entity, FontWeight, Render, SharedString, Subscription, TestSupportExt,
    Window,
};
use keitora_surfaces::providers::{cli_title, parse_cli_kind};

use super::{level_color, note, section, section_title, Level, Stops};
use crate::assets::MONO_FONT;
use crate::deps_ctl::DepsController;
use crate::dialog::frame::{on, Button, Tone};
use crate::ids;
use crate::theme::{hsla, RailTheme};

pub const TITLE: &str = "Dependencies";
/// Before the doctor's rows land.
pub const CHECKING: &str = "Checking…";
pub const RECHECK: &str = "Re-check";
pub const COPY_DETAILS: &str = "Copy details";

pub struct DepsSection {
    deps: Entity<DepsController>,
    stops: Stops,
    _sub: Subscription,
    /// Going away stops the controller's rows following the snapshot.
    _release: Subscription,
}

impl DepsSection {
    pub fn new(deps: &Entity<DepsController>, cx: &mut Context<Self>) -> Self {
        deps.update(cx, |d, cx| d.want_rows(cx));
        let sub = cx.observe(deps, |_, _, cx| cx.notify());
        let release = cx.on_release(|s: &mut Self, cx| {
            s.deps.update(cx, |d, _| d.release_rows());
        });
        DepsSection {
            deps: deps.clone(),
            stops: Stops::default(),
            _sub: sub,
            _release: release,
        }
    }
}

/// A doctor row's name: the provider's title for an agent CLI, else the tool.
pub fn tool_title(tool: &str) -> String {
    parse_cli_kind(Some(tool)).map_or_else(|| tool.to_string(), |c| cli_title(c).to_string())
}

/// A row's detail colour (`TONE`).
fn tone_color(tone: RowTone, t: &RailTheme) -> Rgba {
    level_color(
        match tone {
            RowTone::Ok | RowTone::Muted => Level::Muted,
            RowTone::Warn => Level::Warn,
            RowTone::Error => Level::Error,
        },
        t,
    )
}

fn mono_line(text: impl Into<SharedString>, t: &RailTheme) -> gpui_kit::Div {
    let text = text.into();
    div()
        .font_family(MONO_FONT)
        .text_size(px(10.5))
        .text_color(hsla(t.tx3))
        .child(div().child(text.clone()).test_text(text))
}

fn row(r: &SettingsRow, t: &RailTheme) -> impl IntoElement {
    let title = tool_title(&r.tool);
    let head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(hsla(t.tx1))
                .child(title.clone())
                .test_text(title),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(hsla(tone_color(r.tone, t)))
                .child(r.detail.clone())
                .test_text(r.detail.clone()),
        );
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(head)
        .children(r.path.clone().map(|p| mono_line(p, t).truncate()))
        .children(
            r.hint
                .clone()
                .filter(|_| r.detail == NOT_FOUND || r.detail == NOT_RUNNING)
                .map(|h| mono_line(h, t).whitespace_normal()),
        )
}

impl Render for DepsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let deps = self.deps.downgrade();
        let d = self.deps.read(cx);
        let model = d.settings_model();
        let checking = d.checking();
        let stops = &mut self.stops;
        let rows: Vec<_> = model
            .rows
            .iter()
            .map(|r| row(r, &t).into_any_element())
            .collect();
        let empty = rows.is_empty().then(|| note(CHECKING, &t));
        let recheck = Button::new(
            ids::SETTINGS_DEPS_RECHECK,
            if checking { CHECKING } else { RECHECK },
            Tone::Ghost,
        )
        .busy(checking)
        .focus(stops.of(ids::SETTINGS_DEPS_RECHECK, cx))
        .on_click(on(&deps, |d, cx| d.recheck(cx)));
        let copy = Button::new(ids::SETTINGS_DEPS_COPY, COPY_DETAILS, Tone::Ghost)
            .focus(stops.of(ids::SETTINGS_DEPS_COPY, cx))
            .on_click(on(&deps, |d, cx| d.copy_details(cx)));
        section(ids::SETTINGS_DEPS)
            .child(section_title(ids::SETTINGS_DEPS, TITLE, &t))
            .children(empty)
            .children(rows)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(recheck)
                    .child(copy),
            )
            .test_support()
    }
}
