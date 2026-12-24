//! What differs between systems for a pane and its agent, as pure rules: which folders a
//! pane may open in, how paths and programs compare, the panes' shell and the line typed to
//! run an agent. Every rule set builds on every system, so each one's tests run everywhere;
//! [`current`] picks the one this build runs with.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use super::agent::Flavor;

pub mod mac_rules;
pub mod windows_rules;

pub use mac_rules::MacRules;
pub use windows_rules::WindowsRules;

/// One system's rules.
pub trait PlatformRules: Send + Sync + fmt::Debug {
    /// Whose rules an agent's path, name and pane `PATH` are judged by.
    fn flavor(&self) -> Flavor;
    /// Whether a pane may open in `p`.
    fn is_lane(&self, p: &Path) -> bool;
    /// Whether two paths name one folder, where a match grants something.
    fn same_path(&self, a: &str, b: &str) -> bool;
    /// Whether two program paths are one program. An unreadable (empty) one never is.
    fn same_image(&self, a: &str, b: &str) -> bool;
    /// The variables that name the user's home.
    fn profile_vars(&self) -> &'static [&'static str];
    /// The shell every pane runs, from the environment `vars`.
    fn shell(&self, vars: &[(OsString, OsString)]) -> Result<PathBuf, String>;
    /// Whether the pane shell `shell` can start the agent at `path` (`None`: any agent), or
    /// why not. `utf8`: the panes' environment says UTF-8.
    fn agent_shell(&self, shell: &Path, path: Option<&str>, utf8: bool) -> Result<(), String>;
    /// The line typed into a pane to run the agent at `path` (vetted) with `tail`'s words (in
    /// its grammar): the pane ends when the agent does.
    fn run_line(&self, path: &str, tail: &[&str]) -> Result<String, String>;
    /// Whether `typed` is a line [`PlatformRules::run_line`] makes.
    fn is_run_line(&self, typed: &str) -> bool;
}

/// The rules this build runs with: Windows rules on Windows, Unix rules on every other
/// system. Only the process entry points call it; everything else is handed its rules.
pub fn current() -> &'static dyn PlatformRules {
    if cfg!(windows) {
        &WindowsRules
    } else {
        &MacRules
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_is_the_build_s_family() {
        assert_eq!(current().flavor() == Flavor::Windows, cfg!(windows));
    }
}
