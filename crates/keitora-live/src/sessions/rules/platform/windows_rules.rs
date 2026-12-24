//! The Windows rules: drive paths compared without case, `cmd.exe`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::PlatformRules;
use crate::sessions::rules::agent::{
    is_drive_path, is_plain_drive_dir, live_stem_in, live_tail_ok, Flavor, AGENT_EXIT_SUFFIX,
    AGENT_METACHARS,
};
use crate::sessions::rules::path::{lookup, normalize_path};

/// See the module doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsRules;

impl PlatformRules for WindowsRules {
    fn flavor(&self) -> Flavor {
        Flavor::Windows
    }

    fn is_lane(&self, p: &Path) -> bool {
        is_plain_drive_dir(p)
    }

    fn same_path(&self, a: &str, b: &str) -> bool {
        normalize_path(a) == normalize_path(b)
    }

    fn same_image(&self, a: &str, b: &str) -> bool {
        !a.is_empty() && !b.is_empty() && normalize_path(a) == normalize_path(b)
    }

    fn profile_vars(&self) -> &'static [&'static str] {
        &["USERPROFILE"]
    }

    fn shell(&self, vars: &[(OsString, OsString)]) -> Result<PathBuf, String> {
        let system_root =
            lookup(vars, "SystemRoot").ok_or("SystemRoot is not set: no cmd.exe for the panes")?;
        let cmd_exe = PathBuf::from(system_root).join("System32").join("cmd.exe");
        let cmd_s = cmd_exe.to_string_lossy();
        if !is_drive_path(&normalize_path(&cmd_s)) || cmd_s.contains('\'') {
            return Err(format!("cmd.exe at {cmd_s} can't be the shell"));
        }
        Ok(cmd_exe)
    }

    fn agent_shell(&self, _: &Path, _: Option<&str>, _: bool) -> Result<(), String> {
        Ok(())
    }

    /// The quoted path, the words, then [`AGENT_EXIT_SUFFIX`].
    fn run_line(&self, path: &str, tail: &[&str]) -> Result<String, String> {
        let mut typed = format!("\"{path}\"");
        for word in tail {
            typed.push(' ');
            typed.push_str(word);
        }
        typed.push_str(AGENT_EXIT_SUFFIX);
        Ok(typed)
    }

    /// `"…"` around text with no cmd metacharacter or control character, then the words of a
    /// tail its agent's live grammar takes ([`live_tail_ok`]), each after one space, then
    /// exactly [`AGENT_EXIT_SUFFIX`].
    fn is_run_line(&self, typed: &str) -> bool {
        let Some((inner, rest)) = typed
            .strip_suffix(AGENT_EXIT_SUFFIX)
            .and_then(|s| s.strip_prefix('"'))
            .and_then(|s| s.split_once('"'))
        else {
            return false;
        };
        let words: Vec<&str> = match rest.strip_prefix(' ') {
            None if rest.is_empty() => Vec::new(),
            None => return false,
            Some(tail) => tail.split(' ').collect(),
        };
        let tail =
            live_stem_in(Flavor::Windows, inner).is_some_and(|stem| live_tail_ok(&stem, &words));
        tail && !inner.is_empty()
            && !inner
                .chars()
                .any(|c| AGENT_METACHARS.contains(&c) || c.is_control())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn lanes_are_drive_paths() {
        let r = WindowsRules;
        for ok in [r"D:\t", "d:/t", r"\\?\D:\t"] {
            assert!(r.is_lane(Path::new(ok)), "{ok}");
        }
        for bad in ["/Users/x", r"t\u", r"\\srv\share", ""] {
            assert!(!r.is_lane(Path::new(bad)), "{bad}");
        }
        assert!(!r.is_lane(Path::new(r"D:\t\..\u")));
        assert!(r.same_path(r"D:\T\", "d:/t"));
        assert!(!r.same_path(r"D:\t", r"D:\u"));
    }

    #[test]
    fn programs_compare_without_case_and_an_unreadable_one_matches_nothing() {
        let r = WindowsRules;
        assert!(r.same_image(r"C:\A\h.exe", r"\\?\c:\a\H.EXE"));
        assert!(!r.same_image(r"C:\a\h.exe", r"C:\b\h.exe"));
        assert!(!r.same_image("", ""));
    }

    #[test]
    fn the_shell_is_the_systems_cmd_exe() {
        let r = WindowsRules;
        assert_eq!(r.profile_vars(), ["USERPROFILE"]);
        assert_eq!(
            r.shell(&os(&[("SYSTEMROOT", r"C:\Windows")])).unwrap(),
            Path::new(r"C:\Windows").join("System32").join("cmd.exe")
        );
        assert!(r.shell(&os(&[])).unwrap_err().contains("SystemRoot"));
        for bad in [r"C:\it's", "relative"] {
            assert!(r.shell(&os(&[("SystemRoot", bad)])).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_line_is_the_quoted_path_its_words_and_exit() {
        let r = WindowsRules;
        assert_eq!(
            r.run_line(r"C:\x y\claude.exe", &["--continue"]).unwrap(),
            r#""C:\x y\claude.exe" --continue & exit"#
        );
        assert!(r.is_run_line(r#""C:\x y\claude.exe" --continue & exit"#));
        assert!(r.is_run_line(r#""C:\x\agy.cmd" & exit"#));
        // A worktree's own launch words follow Keitora's.
        assert!(r.is_run_line(r#""C:\x\claude.cmd" --continue --channels plugin:a@b & exit"#));
        for bad in [
            r#""C:\x\claude.exe""#,
            r#""C:\x\claude.exe" --resume & exit"#,
            r#""C:\x\claude.exe" --x=%y% & exit"#,
            r#""C:\x%y\claude.exe" & exit"#,
            r#""C:\x\claude" & exit"#,
            "exec '/b/claude'",
        ] {
            assert!(!r.is_run_line(bad), "{bad}");
        }
        assert!(r
            .agent_shell(Path::new("cmd.exe"), Some("x"), false)
            .is_ok());
    }
}
