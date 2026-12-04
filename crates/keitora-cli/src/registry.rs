//! The app's project registry, as driving across projects reads it. A worktree in
//! another project is named `project/worktree` by the project's registry name (as
//! `keitora config projects` lists it), and a drive whose driver is in another project
//! than the driven worktree stores that qualified name as its `driver`.

use std::path::Path;

use keitora_tasks::{effective_config, Config, Drive, LocalStore, UserConfig};

/// The registry name of the project rooted at `root`.
pub fn key_of(user: &UserConfig, root: &Path) -> Option<String> {
    let found = user.project_ref_by_root(root)?;
    user.projects
        .iter()
        .find(|(_, p)| std::ptr::eq(*p, found))
        .map(|(k, _)| k.clone())
}

/// The registered project `key`'s config, read from the user's registry.
pub fn project(key: &str) -> Option<Config> {
    project_in(&UserConfig::load().ok()?, key)
}

/// The registered project `key`'s config.
pub fn project_in(user: &UserConfig, key: &str) -> Option<Config> {
    let pc = effective_config(user.projects.get(key)?).ok()?;
    Some(Config::from_project(pc))
}

/// Every drive binding in the registered projects other than `own`, with its project's
/// registry name. A project whose DB can't be read (missing, locked, no drive tables)
/// is skipped.
pub fn drives_elsewhere(user: &UserConfig, own: &str) -> Vec<(String, Drive)> {
    let mut out = Vec::new();
    for key in user.projects.keys().filter(|k| k.as_str() != own) {
        let Some(config) = project_in(user, key) else {
            continue;
        };
        let Ok(drives) = LocalStore::open_read_only(&config.db_path).and_then(|s| s.drives_list())
        else {
            continue;
        };
        out.extend(drives.into_iter().map(|d| (key.clone(), d)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_tasks::test_env::EnvOverride;

    /// A registry with `proj` and `other-proj`, each a file-less project in its own
    /// temp dir, and `other-proj`'s DB holding `proj/alpha -> bravo`. A file-less
    /// project's DB lives under Keitora's home, so the env is isolated while it's held.
    fn registry() -> (
        EnvOverride,
        tempfile::TempDir,
        tempfile::TempDir,
        UserConfig,
    ) {
        let env = EnvOverride::isolated();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let mut user = UserConfig::default();
        user.register("proj", a.path().to_path_buf());
        user.register("other-proj", b.path().to_path_buf());
        let db = project_in(&user, "other-proj").unwrap().db_path;
        if let Some(dir) = Path::new(&db).parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        let store = LocalStore::open(&db).unwrap();
        store
            .drive_bind("proj/alpha", "bravo", None, false)
            .unwrap();
        (env, a, b, user)
    }

    #[test]
    fn key_of_finds_the_registry_name_by_root() {
        let (_env, a, b, user) = registry();
        assert_eq!(key_of(&user, a.path()).as_deref(), Some("proj"));
        assert_eq!(key_of(&user, b.path()).as_deref(), Some("other-proj"));
        let c = tempfile::tempdir().unwrap();
        assert_eq!(key_of(&user, c.path()), None);
    }

    #[test]
    fn project_in_resolves_registered_names_only() {
        let (_env, _a, _b, user) = registry();
        let config = project_in(&user, "other-proj").unwrap();
        assert_eq!(
            key_of(&user, &config.project_config().root).as_deref(),
            Some("other-proj")
        );
        assert_ne!(config.db_path, project_in(&user, "proj").unwrap().db_path);
        assert!(project_in(&user, "no-such-proj").is_none());
    }

    #[test]
    fn drives_elsewhere_skips_the_own_project_and_unreadable_dbs() {
        let (_env, _a, _b, user) = registry();
        // proj has no DB yet: skipped, not an error.
        let found = drives_elsewhere(&user, "proj");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "other-proj");
        assert_eq!(found[0].1.driver, "proj/alpha");
        assert_eq!(found[0].1.driven, "bravo");
        assert!(drives_elsewhere(&user, "other-proj").is_empty());
    }
}
