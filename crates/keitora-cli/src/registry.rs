//! The app's project registry, as the CLI reads it: a project is named by its registry
//! name, as `keitora config projects` lists it.

use std::path::Path;

use keitora_tasks::{effective_config, Config, PathRoots, UserConfig};

/// The registry name of the project rooted at `root`.
pub fn key_of(user: &UserConfig, root: &Path) -> Option<String> {
    let found = user.project_ref_by_root(root)?;
    user.projects
        .iter()
        .find(|(_, p)| std::ptr::eq(*p, found))
        .map(|(k, _)| k.clone())
}

/// The registered project `key`'s config, its paths resolved under `roots`.
pub fn project_in(roots: &PathRoots, user: &UserConfig, key: &str) -> Option<Config> {
    let pc = effective_config(user.projects.get(key)?, roots).ok()?;
    Some(Config::from_project(pc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_tasks::TempRoots;

    /// A registry with `proj` and `other-proj`, each a file-less project in its own
    /// temp dir. A file-less project's DB lives under Keitora's home, so it resolves
    /// under temp roots.
    fn registry() -> (TempRoots, tempfile::TempDir, tempfile::TempDir, UserConfig) {
        let env = TempRoots::new();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let mut user = UserConfig::default();
        user.register("proj", a.path().to_path_buf());
        user.register("other-proj", b.path().to_path_buf());
        (env, a, b, user)
    }

    #[test]
    fn key_of_finds_the_registry_name_by_root() {
        let (_roots, a, b, user) = registry();
        assert_eq!(key_of(&user, a.path()).as_deref(), Some("proj"));
        assert_eq!(key_of(&user, b.path()).as_deref(), Some("other-proj"));
        let c = tempfile::tempdir().unwrap();
        assert_eq!(key_of(&user, c.path()), None);
    }

    #[test]
    fn project_in_resolves_registered_names_only() {
        let (roots, _a, _b, user) = registry();
        let config = project_in(&roots, &user, "other-proj").unwrap();
        assert_eq!(
            key_of(&user, &config.project_config().root).as_deref(),
            Some("other-proj")
        );
        assert_ne!(
            config.db_path,
            project_in(&roots, &user, "proj").unwrap().db_path
        );
        assert!(project_in(&roots, &user, "no-such-proj").is_none());
    }
}
