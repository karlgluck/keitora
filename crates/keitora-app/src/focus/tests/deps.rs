//! Dependencies in the shell: the deps controller (one snapshot, the rail's store) and the
//! drawer's Dependencies section, which says what was found and offers Re-check and Copy
//! details. Keitora installs, upgrades and restarts none of its dependencies.

use keitora_surfaces::DepsStatus;
use keitora_surfaces::SettingsSection;

use super::*;
use crate::deps_ctl::DepsController;
use crate::deps_intents::DETAILS_COPIED;
use crate::settings::deps::{COPY_DETAILS, RECHECK};
use crate::settings::deps_copy::{NOT_RUNNING, TERMINAL_SERVER};
use crate::store::Update;

/// Where the mock's rex server listens, and how its row says to start it.
const ENDPOINT: &str = "npipe:////./pipe/rex-x";
const START_HINT: &str = "start it with `rex server start`";

impl Rig {
    fn deps(&self, cx: &mut TestAppContext) -> Entity<DepsController> {
        cx.read(|cx| self.shell.read(cx).deps().clone())
    }

    /// The same snapshot in the mock (what its calls act on) and in the store (what every
    /// surface reads), as a `deps://status` event would bring it.
    fn set_deps(&self, cx: &mut TestAppContext, s: DepsStatus) {
        self.mock.set_deps(s.clone());
        self.model
            .update(cx, |r, cx| r.apply(vec![Update::Deps(s)], cx));
        cx.run_until_parked();
        self.settle(cx);
    }

    fn has(&self, cx: &mut TestAppContext, want: &str) -> bool {
        self.texts(cx).iter().any(|t| t == want)
    }

    fn deps_actions(&self) -> Vec<Action> {
        self.actions()
            .into_iter()
            .filter(|a| matches!(a, Action::DepsRecheck))
            .collect()
    }
}

/// A snapshot on `platform`: two of them differ, so the rows go stale between them.
fn on_platform(platform: &str) -> DepsStatus {
    DepsStatus {
        platform: Some(platform.into()),
        ..Default::default()
    }
}

/// The drawer open at Dependencies in a tall window.
fn open_section(cx: &mut TestAppContext) -> Rig {
    let r = super::settings::open_tall(cx, StateFile::memory());
    cx.update(|cx| cx.set_reduce_motion(true));
    r.activate(cx);
    r.mock.clear_log();
    r.open_settings(cx, SettingsSection::Deps);
    r.settle(cx);
    r
}

/// The rows from the doctor (titles, details, path, the hint for a missing CLI), Re-check
/// and Copy details, and nothing that installs or picks a terminal server; the section
/// sits after the providers and before Health.
#[gpui::test]
fn the_section_draws_the_doctor_rows(cx: &mut TestAppContext) {
    let r = super::settings::open_tall(cx, StateFile::memory());
    r.open_settings(cx, SettingsSection::General);
    r.settle(cx);
    for want in [
        "Dependencies",
        TERMINAL_SERVER,
        "API revision 31",
        ENDPOINT,
        "git",
        "2.43.0",
        "C:/Program Files/Git/cmd/git.exe",
        "Claude",
        "Antigravity",
        "not found",
        "irm https://example.com/agy/install.ps1 | iex",
        RECHECK,
        COPY_DETAILS,
    ] {
        assert!(r.has(cx, want), "{want} in {:?}", r.texts(cx));
    }
    for gone in ["Browse…", "Install", "Upgrade", "Restart to finish"] {
        assert!(!r.has(cx, gone), "{gone} in {:?}", r.texts(cx));
    }
    assert!(!r.has(cx, START_HINT), "rex answers: no hint");
    let top = |r: &Rig, cx: &mut TestAppContext, id: &'static str| r.bounds_of(cx, id).origin.y;
    let providers = r
        .bounds_of(cx, ids::settings_provider("antigravity"))
        .origin
        .y;
    let deps = top(&r, cx, ids::SETTINGS_DEPS);
    let health = top(&r, cx, ids::SETTINGS_HEALTH);
    assert!(
        providers < deps && deps < health,
        "{providers} {deps} {health}"
    );
}

/// Re-check re-reads the dependencies and then the rows; Copy details puts the backend's
/// report on the clipboard and says so.
#[gpui::test]
fn recheck_rereads_and_copy_details_fills_the_clipboard(cx: &mut TestAppContext) {
    let r = open_section(cx);
    let reads = r.mock.doctor_reads();
    r.click(cx, ids::SETTINGS_DEPS_RECHECK);
    assert_eq!(r.deps_actions(), [Action::DepsRecheck]);
    assert!(r.mock.doctor_reads() > reads, "the rows are read again");
    assert!(r.has(cx, RECHECK), "done checking");
    let d = r.deps(cx);
    assert!(!cx.read(|cx| d.read(cx).checking()));

    r.click(cx, ids::SETTINGS_DEPS_COPY);
    assert_eq!(
        r.notice(cx).map(|t| t.body).as_deref(),
        Some(DETAILS_COPIED)
    );
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert!(copied.starts_with("Keitora dependencies\n"), "{copied}");
    assert!(copied.contains("rex: Ok API revision 31"), "{copied}");
}

/// A rex server that went away reads `not running` with how to start it, once the rows
/// are read again; Keitora offers no button that starts it.
#[gpui::test]
fn a_rex_that_went_away_says_how_to_start_it(cx: &mut TestAppContext) {
    let r = open_section(cx);
    assert!(!r.has(cx, NOT_RUNNING));
    r.mock.crash_server(false);
    r.click(cx, ids::SETTINGS_DEPS_RECHECK);
    r.settle(cx);
    for want in [NOT_RUNNING, START_HINT, ENDPOINT] {
        assert!(r.has(cx, want), "{want} in {:?}", r.texts(cx));
    }
    assert!(!r.has(cx, "API revision 31"));
    assert!(!r.has(cx, "Start rex"));
}

/// The rows follow the snapshot only while the section shows: once the drawer closes, a
/// changed snapshot reads no doctor rows.
#[gpui::test]
fn the_rows_stop_following_once_the_drawer_closes(cx: &mut TestAppContext) {
    let r = open_section(cx);
    let before = r.mock.doctor_reads();
    r.set_deps(cx, on_platform("windows-x86_64"));
    assert_eq!(r.mock.doctor_reads(), before + 1, "open: the rows follow");
    r.press(cx, "escape");
    assert!(!r.drawer_open(cx));
    cx.run_until_parked();
    let closed = r.mock.doctor_reads();
    r.set_deps(cx, on_platform("linux-x86_64"));
    assert_eq!(r.mock.doctor_reads(), closed, "closed: no doctor reads");
}

/// The section's two buttons are named stops.
#[gpui::test]
fn the_section_s_buttons_are_named_stops(cx: &mut TestAppContext) {
    use gpui_kit::Role;
    let r = open_section(cx);
    let (recheck, copy) = r.win(cx, |w, cx| {
        w.render_frame(cx);
        (
            w.find(ids::SETTINGS_DEPS_RECHECK),
            w.find(ids::SETTINGS_DEPS_COPY),
        )
    });
    assert_eq!(
        (recheck.role(), recheck.label(), recheck.focused()),
        (Some(Role::Button), Some(RECHECK), Some(false))
    );
    assert_eq!(
        (copy.role(), copy.label(), copy.focused()),
        (Some(Role::Button), Some(COPY_DETAILS), Some(false))
    );
}
