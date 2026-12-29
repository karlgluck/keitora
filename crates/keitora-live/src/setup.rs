//! Project onboarding, legacy import and worktree setup on the real backend (the rail's Add
//! project, the worktree picker, New worktree and Import).
//!
//! Every write goes to the registry [`State::registry_for_write`] gives: the home's, once
//! this build is known to save it without dropping anything. An added project becomes the
//! active one. A legacy config in a registered project's repo is
//! offered for import. A worktree that leaves the registry closes its session, only once the
//! registry write succeeded. A worktree's sticky note lives beside the project's task DB.

use std::collections::HashSet;
use std::path::PathBuf;

use keitora_core::projects::registry;
use keitora_surfaces::{BackendError, Event};
use keitora_surfaces::{ProjectSummary, StickyNote, WorktreeCandidate, WorktreeEntry};
use keitora_tasks::sticky_notes;
use keitora_tasks::ProjectConfig;

use crate::real::{failed, map_one, State};

/// Project `key`'s config, as this home resolves it, or `NotFound`.
fn project(s: &State, key: &str) -> Result<ProjectConfig, BackendError> {
    s.view
        .project_config(key)
        .ok_or_else(|| BackendError::NotFound(format!("project {key}")))
}

/// Register the git repository at `path` and make it the active project (a legacy config in
/// it is imported on the way), then tell the rail.
pub(crate) fn onboard(s: &State, path: &str) -> Result<ProjectSummary, BackendError> {
    let registry = s.registry_for_write()?;
    #[allow(clippy::disallowed_methods)] // through registry_for_write
    let onboarded =
        registry::onboard_at(registry, path, s.view.roots()).map_err(BackendError::Invalid)?;
    registry::emit_project_reseed(s);
    registry::emit_projects_reordered(s);
    let mut summary = onboarded.summary;
    // The rail passes it on as the registry key (to the worktree picker), and shows it as
    // the project it now looks at.
    summary.name = onboarded.name;
    summary.active = true;
    map_one(&summary).ok_or_else(|| failed("the project's summary didn't map".into()))
}

/// The first legacy `task-config.json` in a registered project's repo that has no
/// committed `keitora.toml` yet (one imported already has one).
pub(crate) fn detect_legacy(s: &State) -> Result<Option<String>, BackendError> {
    Ok(legacy(s)?.map(|p| p.to_string_lossy().into_owned()))
}

fn legacy(s: &State) -> Result<Option<PathBuf>, BackendError> {
    let user = s.load()?;
    Ok(user
        .ordered_project_names()
        .iter()
        .filter_map(|key| user.projects.get(key))
        .filter(|p| !p.path.join("keitora.toml").exists())
        .find_map(|p| registry::find_in_tree_legacy(&p.path)))
}

/// Import the legacy config [`detect_legacy`] finds: the project it describes, registered and
/// active. `None` when there is none.
pub(crate) fn migrate_legacy(s: &State) -> Result<Option<ProjectSummary>, BackendError> {
    let registry = s.registry_for_write()?;
    let Some(legacy) = legacy(s)? else {
        return Ok(None);
    };
    #[allow(clippy::disallowed_methods)] // through registry_for_write
    let (config, _) = keitora_tasks::migrate_legacy(registry, &legacy, s.view.roots())
        .map_err(|e| failed(e.to_string()))?;
    // The migration registered it; onboarding the root again (a no-op on the registry, the
    // same key) activates it and names it as the rail expects.
    onboard(s, &config.root.to_string_lossy()).map(Some)
}

/// The git worktrees under `root`, flagged when its project tracks them (the project
/// registered there, else its own committed `keitora.toml`). Read only.
pub(crate) fn discover(s: &State, root: &str) -> Result<Vec<WorktreeCandidate>, BackendError> {
    let root = PathBuf::from(root);
    let user = s.load()?;
    let registered = user
        .projects
        .iter()
        .find(|(_, p)| keitora_tasks::path_key::same_path(&p.path, &root))
        .and_then(|(key, _)| s.view.project_config(key));
    let tracked = registered
        .or_else(|| ProjectConfig::load(&root, s.view.roots()).ok())
        .map(|pc| pc.worktrees())
        .unwrap_or_default();
    let found =
        keitora_tasks::discover_worktrees(&root, &tracked).map_err(|e| failed(e.to_string()))?;
    Ok(found
        .iter()
        .map(|c| WorktreeCandidate {
            name: c.name.clone(),
            branch: c.branch.clone(),
            path: c.path.to_string_lossy().into_owned(),
            already_tracked: c.already_tracked,
        })
        .collect())
}

/// Replace project `key`'s tracked worktrees with `entries`. The sessions of the worktrees
/// that leave close once the registry no longer tracks them.
pub(crate) fn set_worktrees(
    s: &State,
    key: &str,
    entries: Vec<WorktreeEntry>,
) -> Result<(), BackendError> {
    let pc = project(s, key)?;
    let kept: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    let removed: Vec<String> = pc
        .worktrees()
        .into_iter()
        .filter(|w| !kept.contains(w.as_str()))
        .collect();
    let registry = s.registry_for_write()?;
    let mut written = Vec::with_capacity(entries.len());
    for e in &entries {
        written.push(if e.path.is_empty() {
            keitora_tasks::WorktreeEntry::name_only(&e.name)
        } else {
            keitora_tasks::WorktreeEntry::new(&e.name, PathBuf::from(&e.path))
        });
    }
    #[allow(clippy::disallowed_methods)] // through registry_for_write, the registry alone
    keitora_tasks::set_registered_worktrees_at(registry, &pc.root, &written)
        .map_err(|e| failed(e.to_string()))?;
    // What the user's list leaves out of git's is remembered, so following git does not
    // put it back. Without git's answer, what was remembered stands.
    if let Ok(found) = keitora_tasks::discover_worktrees(&pc.root, &[]) {
        let kept: Vec<String> = written.iter().map(|e| e.name.clone()).collect();
        #[allow(clippy::disallowed_methods)] // through registry_for_write, the registry alone
        if let Err(e) = keitora_tasks::note_left_out_worktrees_at(registry, &pc.root, &found, &kept)
        {
            eprintln!("keitora-app: the worktrees left out of {key} were not recorded: {e}");
        }
    }
    // Only once they have left: a failed write keeps every session.
    if let Some(sessions) = s.sessions() {
        for wt in &removed {
            sessions.release(s, key, wt)?;
        }
    }
    registry::emit_worktrees_changed(s);
    s.send(Event::SessionsChanged);
    Ok(())
}

/// Bring every registered project's worktree list in line with git: a worktree git no
/// longer reports leaves (and its session closes), and one that appeared joins, outside
/// the dispatch pool. A project git cannot answer for, or a registry this build may not
/// write, is left as it is. Tells the rail when anything changed.
pub(crate) fn follow_git(s: &State) {
    let (Ok(user), Ok(registry)) = (s.load(), s.registry_for_write()) else {
        return;
    };
    let mut changed = false;
    for (key, pc) in s.configs_by_key(&user) {
        let Ok(found) = keitora_tasks::discover_worktrees(&pc.root, &[]) else {
            continue;
        };
        #[allow(clippy::disallowed_methods)] // through registry_for_write, the registry alone
        let followed =
            keitora_tasks::follow_registered_worktrees_at(registry, &pc.root, &found, &|e| {
                !pc.worktree_path(&e.name).exists()
            });
        match followed {
            Ok(None) => {}
            Ok(Some(followed)) => {
                changed = true;
                if let Some(sessions) = s.sessions() {
                    for wt in &followed.dropped {
                        if let Err(e) = sessions.release(s, &key, wt) {
                            eprintln!(
                                "keitora-app: {key}/{wt} left git but kept its session: {e:?}"
                            );
                        }
                    }
                }
            }
            Err(e) => eprintln!("keitora-app: {key}'s worktrees could not follow git: {e}"),
        }
    }
    if changed {
        registry::emit_worktrees_changed(s);
        s.send(Event::SessionsChanged);
    }
}

/// Put `worktree` of project `key` in or out of the dispatch pool (`dispatch = true | false`
/// on its registry entry), then tell the rail and the board.
pub(crate) fn set_worktree_dispatch(
    s: &State,
    key: &str,
    worktree: &str,
    dispatch: bool,
) -> Result<(), BackendError> {
    let pc = project(s, key)?;
    if !pc.worktrees().iter().any(|w| w == worktree) {
        return Err(BackendError::NotFound(format!("worktree {worktree}")));
    }
    let entries = pc.worktree_entries();
    let registry = s.registry_for_write()?;
    #[allow(clippy::disallowed_methods)] // through registry_for_write, the registry alone
    let saved = keitora_tasks::UserConfig::update_at(registry, |user| {
        user.set_worktree_dispatch_by_root(&pc.root, worktree, dispatch, &entries)
            .then_some(())
    })
    .map_err(|e| failed(e.to_string()))?;
    if saved.is_none() {
        return Err(BackendError::NotFound(format!(
            "no registry entry for {}",
            pc.root.display()
        )));
    }
    registry::emit_worktrees_changed(s);
    s.send(Event::TasksChanged);
    Ok(())
}

/// Where project `key`'s sticky notes live: beside its task DB.
fn sticky_notes_path(s: &State, key: &str) -> Result<PathBuf, BackendError> {
    Ok(sticky_notes::notes_path(&project(s, key)?.tasks.db_path))
}

/// The sticky note of `worktree` in project `key`, or `None` when it has none.
pub(crate) fn sticky_note(
    s: &State,
    key: &str,
    worktree: &str,
) -> Result<Option<StickyNote>, BackendError> {
    let path = sticky_notes_path(s, key)?;
    let note = sticky_notes::get(&path, worktree).map_err(|e| failed(e.to_string()))?;
    Ok(note.map(|n| StickyNote {
        text: n.text,
        visible: n.visible,
        x: n.x,
        y: n.y,
    }))
}

/// Store the sticky note of `worktree` in project `key` (a hidden note with no text is
/// removed).
pub(crate) fn save_sticky_note(
    s: &State,
    key: &str,
    worktree: &str,
    note: StickyNote,
) -> Result<(), BackendError> {
    let path = sticky_notes_path(s, key)?;
    let note = sticky_notes::StickyNote {
        text: note.text,
        visible: note.visible,
        x: note.x,
        y: note.y,
    };
    sticky_notes::put(&path, worktree, note).map_err(|e| failed(e.to_string()))
}

/// Create (or adopt) worktree `name` in project `key` and track it; gives its name.
pub(crate) fn create_worktree(s: &State, key: &str, name: &str) -> Result<String, BackendError> {
    let pc = project(s, key)?;
    let registry = s.registry_for_write()?;
    #[allow(clippy::disallowed_methods)] // through registry_for_write, the registry alone
    let made = keitora_tasks::create_registered_worktree(registry, &pc, name)
        .map_err(|e| BackendError::Invalid(e.to_string()))?;
    registry::emit_worktrees_changed(s);
    Ok(made.name)
}

#[cfg(test)]
#[path = "setup_tests.rs"]
pub(crate) mod tests;
