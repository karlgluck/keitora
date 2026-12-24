//! The app's dependency rows and actions, owned by the focus shell so it outlives the
//! settings drawer.
//!
//! **What it does.** The doctor rows (read when the settings section opens and again on
//! Re-check) and Copy details. Keitora installs, upgrades and restarts none of its
//! dependencies: the rows say what was found.

use std::rc::Rc;
use std::sync::Arc;

use crate::settings::deps_copy::{settings_model, SettingsModel};
use gpui_kit::{ClipboardItem, Context};
use keitora_surfaces::DoctorRow;
use keitora_surfaces::Settings;

use crate::deps_intents::{run, settle, DepsFolded, DepsIntent};

pub struct DepsController {
    /// Runs the deps intents; `deps_intents::settle` folds their answers.
    settings: Arc<dyn Settings>,
    rows: Vec<DoctorRow>,
    /// Settings sections showing (a reopen may build the next before the last goes): a
    /// Re-check keeps the rows it read only while any is.
    rows_wanted: u32,
    /// Re-check is running (its button reads `Checking…`).
    checking: bool,
    /// What the section draws, built once per change (not per render).
    view: Rc<SettingsModel>,
}

impl DepsController {
    pub fn new(settings: Arc<dyn Settings>) -> Self {
        DepsController {
            settings,
            rows: Vec::new(),
            rows_wanted: 0,
            checking: false,
            view: Rc::new(settings_model(&[])),
        }
    }

    // ── Reads ────────────────────────────────────────────────────────────────

    /// The Dependencies section.
    pub fn settings_model(&self) -> Rc<SettingsModel> {
        self.view.clone()
    }

    /// Build what the section draws again; observers hear when it changed.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let settings = settings_model(&self.rows);
        if *self.view != settings {
            self.view = Rc::new(settings);
            cx.notify();
        }
    }

    pub fn checking(&self) -> bool {
        self.checking
    }

    // ── The rows ─────────────────────────────────────────────────────────────

    /// The settings section is showing: read the rows now.
    pub fn want_rows(&mut self, cx: &mut Context<Self>) {
        self.rows_wanted += 1;
        self.run(DepsIntent::Doctor, cx);
    }

    /// The settings section went (the drawer closed).
    pub fn release_rows(&mut self) {
        self.rows_wanted = self.rows_wanted.saturating_sub(1);
    }

    /// Run a deps intent and apply its fold (while the controller lives).
    fn run(&mut self, intent: DepsIntent, cx: &mut Context<Self>) {
        let call = run(self.settings.as_ref(), &intent);
        cx.spawn(async move |this, cx| {
            let done = call.await;
            let _ = this.update(cx, |c, cx| c.apply(settle(&intent, done), cx));
        })
        .detach();
    }

    /// What a settled intent asks: the rows shown, the clipboard filled, then the toasts.
    fn apply(&mut self, f: DepsFolded, cx: &mut Context<Self>) {
        if let Some(rows) = f.rows {
            self.rows = rows;
            self.rebuild(cx);
        }
        if let Some(text) = f.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        for n in f.notices {
            n.show(cx);
        }
    }

    // ── Actions ──────────────────────────────────────────────────────────────

    /// `Re-check`: read the rows again.
    pub fn recheck(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.checking = true;
        cx.notify();
        let intent = DepsIntent::Recheck;
        let checked = run(self.settings.as_ref(), &intent);
        cx.spawn(async move |this, cx| {
            let done = checked.await;
            let _ = this.update(cx, |c, cx| {
                let mut folded = settle(&intent, done);
                // Rows nobody shows any more are not kept.
                if c.rows_wanted == 0 {
                    folded.rows = None;
                }
                c.apply(folded, cx);
                c.checking = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// `Copy details`: the backend's report onto the clipboard.
    pub fn copy_details(&mut self, cx: &mut Context<Self>) {
        self.run(DepsIntent::Details, cx);
    }
}
