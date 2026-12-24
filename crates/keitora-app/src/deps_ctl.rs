//! The app's dependency state and actions, owned by the focus shell so it outlives the
//! settings drawer.
//!
//! **One source.** The snapshot is the App model's store's (it folds `deps://status`); the
//! controller reads it from there and writes what its own calls return back through
//! [`Update::Deps`], never subscribing to the backend's events itself. It follows the
//! model's deps slice.
//!
//! **What it does.** The doctor rows (read once the settings section asks, again whenever
//! the snapshot changes, until the section goes), Re-check and Copy details. Keitora
//! installs, upgrades and restarts none of its dependencies: the rows say what was found.

use std::rc::Rc;
use std::sync::Arc;

use crate::settings::deps_copy::{settings_model, SettingsModel};
use gpui_kit::{App, ClipboardItem, Context, Entity, Subscription};
use keitora_surfaces::Settings;
use keitora_surfaces::{DepsStatus, DoctorRow};

use crate::deps_intents::{run, settle, DepsFolded, DepsIntent};
use crate::model::{AppModel, ModelEvent};
use crate::store::Update;

pub struct DepsController {
    model: Entity<AppModel>,
    /// Runs the deps intents; `deps_intents::settle` folds their answers.
    settings: Arc<dyn Settings>,
    rows: Vec<DoctorRow>,
    /// Settings sections showing (a reopen may build the next before the last goes): while
    /// any is, the rows follow the snapshot.
    rows_wanted: u32,
    /// The snapshot the rows were last read for: they go stale when it changes.
    rows_for: Option<DepsStatus>,
    /// Re-check is running (its button reads `Checking…`).
    checking: bool,
    /// What the section draws, built once per change (not per render).
    view: Rc<SettingsModel>,
    _sub: Subscription,
}

impl DepsController {
    pub fn new(
        model: Entity<AppModel>,
        settings: Arc<dyn Settings>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.subscribe(&model, |c, _, ev: &ModelEvent, cx| {
            if matches!(ev, ModelEvent::Changed { slices, .. } if slices.deps) {
                c.sync(cx);
            }
        });
        DepsController {
            model,
            settings,
            rows: Vec::new(),
            rows_wanted: 0,
            rows_for: None,
            checking: false,
            view: Rc::new(settings_model(&[])),
            _sub: sub,
        }
    }

    // ── Reads ────────────────────────────────────────────────────────────────

    /// The store's snapshot.
    pub fn snapshot<'a>(&self, cx: &'a App) -> Option<&'a DepsStatus> {
        self.model.read(cx).store().deps()
    }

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

    // ── Following the store ──────────────────────────────────────────────────

    /// The snapshot changed: reload the rows while a section shows them.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.rows_wanted > 0 && self.snapshot(cx) != self.rows_for.as_ref() {
            self.load_rows(cx);
        }
    }

    /// The settings section is showing: read the rows now and whenever they go stale.
    pub fn want_rows(&mut self, cx: &mut Context<Self>) {
        self.rows_wanted += 1;
        self.load_rows(cx);
    }

    /// The settings section went (the drawer closed): the rows stop following.
    pub fn release_rows(&mut self) {
        self.rows_wanted = self.rows_wanted.saturating_sub(1);
    }

    fn load_rows(&mut self, cx: &mut Context<Self>) {
        self.rows_for = self.snapshot(cx).cloned();
        self.run(DepsIntent::Doctor, cx);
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

    /// What a settled intent asks: the snapshot written back, the rows shown, the
    /// clipboard filled, then the toasts.
    fn apply(&mut self, f: DepsFolded, cx: &mut Context<Self>) {
        if let Some(s) = f.write_back {
            self.write_back(s, cx);
        }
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

    /// A snapshot one of the controller's calls returned: into the store, which tells
    /// every reader (and this controller, through the deps slice).
    fn write_back(&self, s: DepsStatus, cx: &mut App) {
        self.model
            .update(cx, |m, cx| m.apply(vec![Update::Deps(s)], cx));
    }

    // ── Actions ──────────────────────────────────────────────────────────────

    /// `Re-check`: read the dependencies again, then the rows.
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
                c.apply(settle(&intent, done), cx);
                c.checking = false;
                if c.rows_wanted > 0 {
                    c.load_rows(cx);
                }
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
