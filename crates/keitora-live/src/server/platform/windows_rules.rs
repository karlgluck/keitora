//! The Windows rules of a home's server: named pipes, its config, its stop.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{app_dir, OwnershipProof, ServerRules, WindowsRules};
use crate::server::agent::is_drive_path;
use crate::server::herdr::normalize_path;
use crate::server::isolation::{pipe_name, same_pipe};

/// The longest pipe name a home accepts.
pub const PIPE_MAX: usize = 240;

/// The server's config, rewritten on every start: no onboarding or update checks, no agent
/// resume on restore, and `cmd_exe` as every pane's shell (no profile scripts).
pub fn server_config(cmd_exe: &Path) -> String {
    format!(
        "onboarding = false\n\n[update]\nversion_check = false\nmanifest_check = false\n\n\
         [terminal]\ndefault_shell = '{}'\n\n[session]\nresume_agents_on_restore = false\n",
        cmd_exe.display()
    )
}

impl ServerRules for WindowsRules {
    fn proof(&self) -> OwnershipProof {
        OwnershipProof::Markers
    }

    fn endpoint(&self, socket: &Path) -> Result<String, String> {
        Ok(pipe_name(socket))
    }

    fn same_endpoint(&self, a: &str, b: &str) -> bool {
        same_pipe(a, b)
    }

    fn check_endpoints(&self, api: &Path, client: &Path) -> Result<(), String> {
        for name in [pipe_name(api), pipe_name(client)] {
            if name.len() > PIPE_MAX {
                return Err(format!("the pipe name {name} is too long"));
            }
        }
        Ok(())
    }

    fn default_api_socket(&self, home: &Path) -> PathBuf {
        app_dir(home).join("herdr.sock")
    }

    fn is_home(&self, p: &Path) -> bool {
        is_drive_path(&normalize_path(&p.to_string_lossy()))
    }

    fn overlap_folds_case(&self) -> bool {
        false
    }

    fn server_config(&self, shell: &Path) -> String {
        server_config(shell)
    }

    fn stop_deadline(&self) -> Duration {
        Duration::from_secs(3)
    }

    fn stop_wait(&self) -> Duration {
        Duration::from_secs(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_text_is_fixed() {
        assert_eq!(
            WindowsRules.server_config(Path::new(r"C:\Windows\System32\cmd.exe")),
            "onboarding = false\n\n[update]\nversion_check = false\nmanifest_check = false\n\n\
             [terminal]\ndefault_shell = 'C:\\Windows\\System32\\cmd.exe'\n\n\
             [session]\nresume_agents_on_restore = false\n"
        );
    }

    #[test]
    fn a_socket_is_served_on_its_pipe_compared_without_case() {
        let r = WindowsRules;
        assert_eq!(r.proof(), OwnershipProof::Markers);
        assert_eq!(
            r.endpoint(Path::new(r"D:\t\herdr.sock")).unwrap(),
            r"\\.\pipe\D:\t\herdr.sock"
        );
        assert!(r.same_endpoint(r"\\.\pipe\D:\A", r"\\.\PIPE\d:\a"));
        assert!(!r.same_endpoint(r"\\.\pipe\D:\A", r"\\.\pipe\D:\B"));
        let home = Path::new(r"D:\t\herdr");
        assert_eq!(
            r.default_api_socket(home),
            home.join("config").join("keitora-herdr").join("herdr.sock")
        );
    }

    #[test]
    fn a_pipe_name_past_the_limit_is_refused_for_either_socket() {
        let of = |n: usize| PathBuf::from("x".repeat(n - r"\\.\pipe\".len()));
        let ok = of(PIPE_MAX);
        assert!(WindowsRules.check_endpoints(&ok, &ok).is_ok());
        let long = of(PIPE_MAX + 1);
        assert!(WindowsRules
            .check_endpoints(&long, &ok)
            .unwrap_err()
            .contains("too long"));
        assert!(WindowsRules.check_endpoints(&ok, &long).is_err());
    }

    #[test]
    fn an_overlap_check_does_not_fold_case() {
        assert!(!WindowsRules.overlap_folds_case());
    }

    #[test]
    fn a_stop_gets_three_seconds_twice() {
        assert_eq!(WindowsRules.stop_deadline(), Duration::from_secs(3));
        assert_eq!(WindowsRules.stop_wait(), Duration::from_secs(3));
    }

    #[test]
    fn a_home_is_a_drive_path() {
        let r = WindowsRules;
        for ok in [r"D:\t", "d:/t", r"\\?\D:\t"] {
            assert!(r.is_home(Path::new(ok)), "{ok}");
        }
        for bad in ["/Users/x", r"t\u", r"\\srv\share", ""] {
            assert!(!r.is_home(Path::new(bad)), "{bad}");
        }
    }
}
