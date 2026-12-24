//! The Mac rules: plain Unix paths compared byte for byte, the user's shell.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use keitora_core::run::login_env::{is_plain_abs, is_shell_path};

use super::PlatformRules;
use crate::sessions::rules::agent::{
    is_unix_run_line, unix_agent_shell, unix_run_line, AgentShell, Flavor,
};
use crate::sessions::rules::path::lookup;

/// See the module doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacRules;

/// Whether `p` is a file this user may run (off Unix: a file).
pub fn is_executable(p: &Path) -> bool {
    keitora_core::run::tools::is_executable_file(p)
}

/// The shell `vars` name, once `runs` says it can be run.
fn shell_from(
    vars: &[(OsString, OsString)],
    runs: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let shell = lookup(vars, "SHELL").ok_or("SHELL is not set: no shell for the panes")?;
    let path = PathBuf::from(shell);
    if !is_shell_path(shell) || !runs(&path) {
        return Err(format!("{} can't be the panes' shell", path.display()));
    }
    Ok(path)
}

/// `s` with no trailing `/`, keeping the root.
fn trimmed(s: &str) -> &str {
    match s.trim_end_matches('/') {
        "" if !s.is_empty() => "/",
        t => t,
    }
}

impl PlatformRules for MacRules {
    fn flavor(&self) -> Flavor {
        Flavor::Unix
    }

    fn is_lane(&self, p: &Path) -> bool {
        p.to_str().is_some_and(is_plain_abs)
    }

    fn same_path(&self, a: &str, b: &str) -> bool {
        !a.is_empty() && trimmed(a) == trimmed(b)
    }

    fn same_image(&self, a: &str, b: &str) -> bool {
        !a.is_empty() && a == b
    }

    fn profile_vars(&self) -> &'static [&'static str] {
        &["HOME"]
    }

    fn shell(&self, vars: &[(OsString, OsString)]) -> Result<PathBuf, String> {
        shell_from(vars, is_executable)
    }

    /// bash reads typed bytes past ASCII as keys unless its locale is UTF-8, so a path that
    /// holds one is refused there.
    fn agent_shell(&self, shell: &Path, path: Option<&str>, utf8: bool) -> Result<(), String> {
        let kind = unix_agent_shell(shell)?;
        match path {
            Some(p) if kind == AgentShell::Bash && !utf8 && !p.is_ascii() => Err(format!(
                "{p} can't be typed into bash: set LANG to a UTF-8 locale, or use zsh or fish"
            )),
            _ => Ok(()),
        }
    }

    fn run_line(&self, path: &str, tail: &[&str]) -> Result<String, String> {
        unix_run_line(path, tail)
    }

    fn is_run_line(&self, typed: &str) -> bool {
        is_unix_run_line(typed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_are_plain_absolute_paths_compared_exactly() {
        let r = MacRules;
        for ok in [
            "/Users/x/proj",
            "/Users/x/My Project",
            "/Users/x/it's",
            r"/a\b",
            "/é",
        ] {
            assert!(r.is_lane(Path::new(ok)), "{ok}");
        }
        for bad in [
            "", "relative", "~/proj", "/a/../b", "/a/./b", "/a\nb", "/a/..", r"D:\t",
        ] {
            assert!(!r.is_lane(Path::new(bad)), "{bad:?}");
        }
        assert!(r.same_path("/a/b", "/a/b/"));
        assert!(r.same_path("/", "//"));
        for (a, b) in [
            ("/a/b", "/a/B"),
            ("/a/b", "/a/c"),
            ("", ""),
            ("/", ""),
            ("/a", r"\a"),
        ] {
            assert!(!r.same_path(a, b), "{a:?} {b:?}");
        }
    }

    #[test]
    fn programs_compare_byte_for_byte_and_an_unreadable_one_matches_nothing() {
        let r = MacRules;
        assert!(r.same_image("/a/keitora-herdr", "/a/keitora-herdr"));
        for (a, b) in [
            ("/a/keitora-herdr", "/a/Keitora-herdr"),
            ("/a/keitora-herdr", "/a/keitora-herdr/"),
            ("", ""),
            ("", "/a"),
            ("/a", ""),
        ] {
            assert!(!r.same_image(a, b), "{a:?} {b:?}");
        }
    }

    #[test]
    fn the_shell_is_a_usable_shell_variable() {
        assert_eq!(MacRules.profile_vars(), ["HOME"]);
        let vars = |s: &str| vec![(OsString::from("SHELL"), OsString::from(s))];
        assert_eq!(
            shell_from(&vars("/bin/zsh"), |_| true).unwrap(),
            Path::new("/bin/zsh")
        );
        assert!(shell_from(&[], |_| true).unwrap_err().contains("SHELL"));
        assert!(shell_from(&vars("/bin/zsh"), |_| false).is_err());
        for bad in [
            "zsh",
            "/bin/../zsh",
            "/bin/it's",
            "/bin/z\nsh",
            "/usr/bin/false",
            "/sbin/nologin",
            "/bin/",
        ] {
            assert!(shell_from(&vars(bad), |_| true).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_file_with_a_run_bit_is_executable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("sh");
        assert!(!is_executable(&f), "missing");
        std::fs::write(&f, "").unwrap();
        std::fs::set_permissions(&f, PermissionsExt::from_mode(0o644)).unwrap();
        assert!(!is_executable(&f));
        std::fs::set_permissions(&f, PermissionsExt::from_mode(0o755)).unwrap();
        assert!(is_executable(&f));
        assert!(!is_executable(tmp.path()), "a folder");
        let vars = [("SHELL".into(), f.clone().into_os_string())];
        assert_eq!(MacRules.shell(&vars).unwrap(), f);
    }

    #[test]
    fn an_agent_starts_only_in_a_shell_that_takes_its_path_as_typed() {
        let r = MacRules;
        let takes =
            |shell: &str, path: Option<&str>, utf8| r.agent_shell(Path::new(shell), path, utf8);
        for shell in ["/bin/zsh", "/bin/bash", "/opt/homebrew/bin/fish"] {
            assert!(takes(shell, None, false).is_ok());
            assert!(takes(shell, Some("/a b/$x/claude"), false).is_ok());
            assert!(takes(shell, Some("/é/claude"), true).is_ok());
        }
        assert!(takes("/bin/zsh", Some("/é/claude"), false).is_ok());
        assert!(takes("/opt/homebrew/bin/fish", Some("/é/claude"), false).is_ok());
        let m = takes("/bin/bash", Some("/é/claude"), false).unwrap_err();
        assert!(m.starts_with("/é/claude can't be typed into bash"), "{m}");
        assert!(takes("/bin/sh", None, true).is_err());
    }

    #[test]
    fn a_run_line_is_read_back_as_itself() {
        let line = MacRules.run_line("/a b/codex", &["resume", "--last"]);
        assert_eq!(line.as_deref(), Ok("exec '/a b/codex' resume --last"));
        assert!(
            !MacRules.is_run_line(&line.unwrap()),
            "not a live line of Codex's"
        );
        let line = MacRules.run_line("/a b/claude", &["--continue"]).unwrap();
        assert!(MacRules.is_run_line(&line));
        assert!(MacRules.run_line("/it's/claude", &[]).is_err());
    }
}
