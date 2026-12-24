//! The Settings contract: the drawer's forms and the dependency setup.

use super::*;

/// The settings snapshot names the active project and lists the registry in display
/// order, the active entry flagged; or `Unavailable` on a backend that doesn't serve it.
pub fn settings_follow_the_world(make: Make) {
    let s = make(&World::standard());
    let b = &s.keitora;
    let snap = match block_on(b.settings.get_settings()) {
        Ok(snap) => snap,
        Err(e) => return ok_or_unavailable::<()>("get_settings", Err(e)),
    };
    let cur = current_key(b).expect("the standard world has an active project");
    assert_eq!(snap.project.name, cur);
    assert_eq!(snap.user.active.as_deref(), Some(cur.as_str()));
    let listed: Vec<(String, bool)> = snap
        .user
        .projects
        .iter()
        .map(|p| (p.name.clone(), p.active))
        .collect();
    let want: Vec<(String, bool)> = keys(b)
        .into_iter()
        .map(|k| {
            let active = k == cur;
            (k, active)
        })
        .collect();
    assert_eq!(listed, want);
    let worktrees: Vec<String> = block_on(b.projects.worktrees())
        .unwrap()
        .worktrees
        .into_iter()
        .map(|w| w.name)
        .collect();
    assert_eq!(snap.project.worktrees, worktrees);
    assert!(snap.project.archive_days >= 1 && snap.project.log_retention_days >= 1);
}

/// Every settings write resolves on a fresh world, `Ok` or `Unavailable` (a backend that
/// doesn't serve them yet); a project save that resolves `Ok` is read back.
pub fn every_settings_write_resolves(make: Make) {
    use crate::providers::ByCli;
    use crate::settings::{ProjectProviderSave, ProjectSettingsSave, UserSettingsSave};
    let s = make(&World::standard());
    let b = &s.keitora;
    let project = ProjectSettingsSave {
        archive_days: 12,
        log_retention_days: 34,
        worktrees_dir: None,
        providers: ByCli::from_fn(|_| ProjectProviderSave::default()),
        diff_base: None,
    };
    let saved = block_on(b.settings.save_project_settings(project));
    ok_or_unavailable("save_project_settings", saved.clone());
    if saved.is_ok() {
        let snap = block_on(b.settings.get_settings()).unwrap();
        assert_eq!(
            (snap.project.archive_days, snap.project.log_retention_days),
            (12, 34)
        );
    }
    let user = UserSettingsSave {
        providers: ByCli::default(),
        default_cli: CliKind::Claude,
    };
    ok_or_unavailable(
        "save_user_settings",
        block_on(b.settings.save_user_settings(user)),
    );
    ok_or_unavailable(
        "set_skip_permissions",
        block_on(b.settings.set_skip_permissions(CliKind::Codex, true)),
    );
    ok_or_unavailable(
        "commit_settings_to_project",
        block_on(b.settings.commit_settings_to_project()),
    );
    ok_or_unavailable(
        "reveal_daemon_log",
        block_on(b.sessions.reveal_daemon_log()),
    );
}

/// The project form saves and reads back, and the rail is told; a day count under one is
/// refused.
pub fn the_project_form_saves_and_reads_back(make: Make) {
    let s = make(&World::standard());
    let b = &s.keitora;
    let mut rx = b.subscribe();
    let mut f = project_form(b);
    f.archive_days += 1;
    f.providers.codex.dispatch_steps = vec!["/review".into()];
    let want = f.archive_days;
    block_on(b.settings.save_project_settings(f)).unwrap();
    let p = block_on(b.settings.get_settings()).unwrap().project;
    assert_eq!(p.archive_days, want);
    assert_eq!(
        p.providers.codex.dispatch_steps,
        vec!["/review".to_string()]
    );
    assert!(drain(&mut rx)
        .iter()
        .any(|e| matches!(e, Event::ProjectChanged(_))));
    let mut f = project_form(b);
    f.archive_days = 0;
    invalid(
        "a zero archive",
        block_on(b.settings.save_project_settings(f)),
    );
}

/// The user form's default CLI and the skip-permissions switch read back.
pub fn the_user_form_and_skip_permissions_read_back(make: Make) {
    let s = make(&World::standard());
    let b = &s.keitora;
    let save = UserSettingsSave {
        providers: ByCli::default(),
        default_cli: CliKind::Codex,
    };
    block_on(b.settings.save_user_settings(save)).unwrap();
    block_on(b.settings.set_skip_permissions(CliKind::Codex, true)).unwrap();
    let u = block_on(b.settings.get_settings()).unwrap().user;
    assert_eq!(u.default_cli, CliKind::Codex);
    assert!(u.providers.codex.autonomy);
    assert!(!u.providers.antigravity.autonomy, "only that provider");
}

/// The fork's dispatch workflow switch reads back and reaches the rail and the board: off,
/// there is no pool and one-click Dispatch is refused; on again, both return.
pub fn the_dispatch_workflow_switch_reaches_the_board(make: Make) {
    let s = make(&World::standard().with_tasks());
    let b = &s.keitora;
    assert!(
        block_on(b.settings.get_settings())
            .unwrap()
            .user
            .dispatch_workflow
    );
    assert!(
        !block_on(b.tasks.board_snapshot())
            .unwrap()
            .dispatch_workflow_off
    );
    block_on(b.settings.set_dispatch_workflow(false)).unwrap();
    assert!(
        !block_on(b.settings.get_settings())
            .unwrap()
            .user
            .dispatch_workflow
    );
    let board = block_on(b.tasks.board_snapshot()).unwrap();
    assert!(
        board.dispatch_workflow_off && board.pool.is_none(),
        "{board:?}"
    );
    assert!(
        block_on(b.projects.worktrees())
            .unwrap()
            .dispatch_workflow_off
    );
    let id = board.tasks.first().expect("the world has tasks").id;
    assert_eq!(
        block_on(b.tasks.dispatch_apply("", id)).unwrap_err(),
        BackendError::Invalid(crate::rules::WORKFLOW_OFF_AUTO.into())
    );
    block_on(b.settings.set_dispatch_workflow(true)).unwrap();
    let board = block_on(b.tasks.board_snapshot()).unwrap();
    assert!(!board.dispatch_workflow_off && board.pool.is_some());
    assert!(
        !block_on(b.projects.worktrees())
            .unwrap()
            .dispatch_workflow_off
    );
}

/// The deps section's reads answer: the snapshot, a doctor row for the terminal server
/// (rex, or a home's own herdr where one still runs), git and each provider in that order,
/// and a details report naming the terminal server.
pub fn the_deps_reads_answer(make: Make) {
    let s = make(&World::standard());
    let b = &s.keitora;
    block_on(b.settings.deps_status()).unwrap();
    let tools: Vec<String> = block_on(b.settings.deps_doctor())
        .unwrap()
        .into_iter()
        .map(|r| r.tool)
        .collect();
    let server = tools.first().cloned().unwrap_or_default();
    assert!(["rex", "herdr"].contains(&server.as_str()), "{tools:?}");
    let mut want = vec![server.clone(), "git".to_string()];
    want.extend(CLI_KINDS.iter().map(|c| c.as_str().to_string()));
    assert_eq!(tools, want);
    let details = block_on(b.settings.deps_details()).unwrap();
    assert!(details.contains(&server), "{details}");
}

/// Claude is always available: its launch falls back to the bare `claude`.
pub fn claude_is_always_available(make: Make) {
    let s = make(&World::standard());
    assert!(*block_on(s.keitora.settings.available_providers())
        .unwrap()
        .get(CliKind::Claude));
}

/// One `#[test]` per settings contract, over the subjects `$make` (`fn(&World) -> Subject`)
/// builds.
///
/// `fakes:` marks the cases that drive the world's fakes (an import, the update pane,
/// an installer): `#[cfg(any())]` leaves them out for a world built
/// without them.
#[macro_export]
macro_rules! settings_contract {
    ($make:expr $(, fakes: #[$fakes:meta])?) => {
        mod settings_contract {
            #[allow(unused_imports)]
            use super::*;
            use $crate::contract as c;

            fn make(world: &c::World) -> c::Subject {
                ($make)(world)
            }

            #[test]
            fn settings_follow_the_world() {
                c::settings::settings_follow_the_world(&make);
            }
            #[test]
            fn every_settings_write_resolves() {
                c::settings::every_settings_write_resolves(&make);
            }
            #[test]
            $(#[$fakes])?
            fn the_project_form_saves_and_reads_back() {
                c::settings::the_project_form_saves_and_reads_back(&make);
            }
            #[test]
            $(#[$fakes])?
            fn the_user_form_and_skip_permissions_read_back() {
                c::settings::the_user_form_and_skip_permissions_read_back(&make);
            }
            #[test]
            $(#[$fakes])?
            fn the_dispatch_workflow_switch_reaches_the_board() {
                c::settings::the_dispatch_workflow_switch_reaches_the_board(&make);
            }
            #[test]
            $(#[$fakes])?
            fn the_deps_reads_answer() {
                c::settings::the_deps_reads_answer(&make);
            }
            #[test]
            $(#[$fakes])?
            fn claude_is_always_available() {
                c::settings::claude_is_always_available(&make);
            }
        }
    };
}
