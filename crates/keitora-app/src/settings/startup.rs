//! The drawer's Startup section: whether signing in to the computer opens Keitora.
//!
//! The switch shows what the operating system's own entry says, read each time the drawer
//! opens, and flipping it writes that entry ([`crate::shell::login_item`]). The section is
//! drawn only in a run that has such an entry: the installed build on the user's own home.

use gpui_kit::prelude::*;
use gpui_kit::{Context, Render, TestSupportExt, Window};

use super::{flip_switch, labeled_row, note, section, section_title, switch, Stops};
use crate::dialog::frame::on;
use crate::ids;
use crate::shell::login_item::LoginItem;
use crate::theme::RailTheme;

pub const TITLE: &str = "Startup";
pub const OPEN_AT_SIGN_IN: &str = "Open Keitora when I sign in";
pub const OPEN_AT_SIGN_IN_NOTE: &str = "Opens Keitora each time you sign in to this computer. \
     Sessions that were running come back once your rex server is running too.";

pub struct StartupSection {
    item: LoginItem,
    /// The entry, as last read or written.
    on: bool,
    stops: Stops,
}

impl StartupSection {
    pub fn new(item: LoginItem) -> Self {
        StartupSection {
            on: item.is_on(),
            item,
            stops: Stops::default(),
        }
    }

    /// The switch: write the flipped value; a failed write keeps the old one and toasts.
    fn toggle(&mut self, cx: &mut Context<Self>) {
        let item = &self.item;
        flip_switch(&mut self.on, |on| item.set(on), cx);
    }
}

impl Render for StartupSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let me = cx.weak_entity();
        let toggle = switch(
            ids::SETTINGS_STARTUP_SIGN_IN,
            OPEN_AT_SIGN_IN,
            self.on,
            &mut self.stops,
            cx,
        )
        .on_click(on(&me, |s, cx| s.toggle(cx)));
        section(ids::SETTINGS_STARTUP)
            .child(section_title(ids::SETTINGS_STARTUP, TITLE, &t))
            .child(labeled_row(OPEN_AT_SIGN_IN, toggle, &t))
            .child(note(OPEN_AT_SIGN_IN_NOTE, &t))
            .test_support()
    }
}
