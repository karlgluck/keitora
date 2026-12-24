//! The drawer's Daemon section (`SettingsDrawer.tsx`'s `DaemonSection`): the terminal
//! server's one action. The live read-out (state, uptime, sessions) lives in the rail's
//! dock.
//!
//! `Reveal log in Finder` (when the server has a log) asks the backend
//! (`reveal_daemon_log`); a failure toasts `Could not reveal log: …`. Keitora restarts and
//! stops no terminal server: the sessions run on the user's rex server.
//!
//! It reads the App model's store and follows the model's daemon slice.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, App, Context, Entity, Render, Subscription, TestSupportExt, WeakEntity, Window,
};
use keitora_surfaces::DaemonInfo;
use keitora_surfaces::Sessions;

use super::{line, note, section, section_title, Stops};
use crate::dialog::frame::{on, Button, Tone};
use crate::ids;
use crate::model::{AppModel, ModelEvent};
use crate::theme::RailTheme;
use crate::toast;

pub const TITLE: &str = "Daemon";
pub const NOTE: &str = "Live status, CPU, memory, and uptime are shown in the side rail.";
pub const REVEAL: &str = "Reveal log in Finder";

pub struct DaemonSection {
    model: WeakEntity<AppModel>,
    sessions: Arc<dyn Sessions>,
    stops: Stops,
    _sub: Subscription,
}

impl DaemonSection {
    pub fn new(
        model: &Entity<AppModel>,
        sessions: Arc<dyn Sessions>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.subscribe(model, |_, _, ev: &ModelEvent, cx| {
            if matches!(ev, ModelEvent::Changed { slices, .. } if slices.daemon) {
                cx.notify();
            }
        });
        DaemonSection {
            model: model.downgrade(),
            sessions,
            stops: Stops::default(),
            _sub: sub,
        }
    }

    /// The terminal server's status.
    fn read(&self, cx: &App) -> Option<DaemonInfo> {
        self.model
            .upgrade()
            .and_then(|m| m.read(cx).store().daemon().cloned())
    }

    fn reveal_log(&mut self, cx: &mut Context<Self>) {
        let revealed = self.sessions.reveal_daemon_log();
        cx.spawn(async move |_, cx| {
            if let Err(e) = revealed.await {
                cx.update(|cx| toast::failure(cx, Some("Could not reveal log"), &e));
            }
        })
        .detach();
    }
}

impl Render for DaemonSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let me = cx.weak_entity();
        let info = self.read(cx);
        let reason = (info.as_ref())
            .and_then(|i| i.reason.clone())
            .map(|r| line(r, 11., t.busy));
        let reveal = info.as_ref().and_then(|i| i.log_path.as_ref()).map(|_| {
            Button::new(ids::SETTINGS_DAEMON_REVEAL, REVEAL, Tone::Ghost)
                .title(REVEAL)
                .focus(self.stops.of(ids::SETTINGS_DAEMON_REVEAL, cx))
                .on_click(on(&me, |s, cx| s.reveal_log(cx)))
        });
        section(ids::SETTINGS_DAEMON)
            .child(section_title(ids::SETTINGS_DAEMON, TITLE, &t))
            .child(note(NOTE, &t))
            .children(reason)
            .child(div().flex().flex_wrap().gap(px(8.)).children(reveal))
            .test_support()
    }
}
