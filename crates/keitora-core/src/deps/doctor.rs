//! The doctor: one row per external tool Keitora shells out to (git, and the agent CLIs
//! claude, codex and antigravity), with where it is and its version. Installs nothing. The
//! terminal server's own row is the host's: it knows how to ask its server.

use std::time::Duration;

use keitora_tasks::CliKind;
use serde::{Deserialize, Serialize};

use super::{Proc, ProcError, ProcSpec};
use crate::agent_updates::Prober;

/// Bound on `git --version`.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Ok,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorRow {
    /// `"git"`, `"claude"`, `"codex"` or `"antigravity"`; a host adds its terminal server's.
    pub tool: String,
    pub path: Option<String>,
    pub version: Option<String>,
    pub status: DoctorStatus,
    /// What to do about a missing tool Keitora does not install: the install command of an
    /// agent CLI (Antigravity only), or a host's own hint.
    pub hint: Option<String>,
}

/// The version in `git --version` output (`git version 2.43.0.windows.1` -> `2.43.0`).
pub fn parse_git_version(out: &str) -> Option<String> {
    let rest = out.trim().strip_prefix("git version")?.trim();
    let token = rest.split_whitespace().next()?;
    let numeric: Vec<&str> = token
        .split('.')
        .take_while(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .take(3)
        .collect();
    (!numeric.is_empty()).then(|| numeric.join("."))
}

/// What the doctor looks through: a process runner for git, and the agent CLI prober.
pub struct Doctor {
    pub proc_: Box<dyn Proc>,
    pub prober: Box<dyn Prober>,
}

impl Doctor {
    fn git_row(&self) -> DoctorRow {
        let result = self.proc_.run(
            &ProcSpec::new("git", &["--version"]),
            GIT_TIMEOUT,
            &mut |_| {},
        );
        let (status, version) = match result {
            Err(ProcError::NotFound) => (DoctorStatus::Missing, None),
            Err(_) => (DoctorStatus::Unknown, None),
            Ok(out) if !out.success() => (DoctorStatus::Unknown, None),
            Ok(out) => match parse_git_version(&out.stdout) {
                Some(v) => (DoctorStatus::Ok, Some(v)),
                None => (DoctorStatus::Unknown, None),
            },
        };
        DoctorRow {
            tool: "git".into(),
            path: None,
            version,
            status,
            hint: None,
        }
    }

    fn cli_row(&self, cli: CliKind, cfg: &keitora_tasks::UserConfig) -> DoctorRow {
        let tool = match cli {
            CliKind::Claude => "claude",
            CliKind::Codex => "codex",
            CliKind::Antigravity => "antigravity",
        };
        let Some(exe) = self.prober.exe(cli, cfg) else {
            return DoctorRow {
                tool: tool.into(),
                path: None,
                version: None,
                status: DoctorStatus::Missing,
                hint: crate::agent_updates::model::install_hint(cli).map(String::from),
            };
        };
        let version = self.prober.installed(cli, &exe);
        DoctorRow {
            tool: tool.into(),
            status: if version.is_some() {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Unknown
            },
            path: Some(exe),
            version,
            hint: None,
        }
    }

    /// The rows, in display order. The probes are independent, so they run at once.
    pub fn rows(&self) -> Vec<DoctorRow> {
        let cfg = self.prober.config();
        let cfg = &cfg;
        std::thread::scope(|s| {
            let mut probes = vec![s.spawn(|| self.git_row())];
            for cli in CliKind::ALL {
                probes.push(s.spawn(move || self.cli_row(cli, cfg)));
            }
            probes
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        })
    }
}

/// The plain-text "Copy details" report: the app's version, the platform, and one line per
/// row of `rows`. Only what is passed in appears in it.
pub fn details_report(app_version: &str, rows: &[DoctorRow]) -> String {
    let mut s = String::from("Keitora dependency details\n");
    s.push_str(&format!("keitora: {app_version}\n"));
    s.push_str(&format!(
        "platform: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    for r in rows {
        let state = match r.status {
            DoctorStatus::Ok => "ok",
            DoctorStatus::Missing => "missing",
            DoctorStatus::Unknown => "unknown",
        };
        s.push_str(&format!("{}: {state}", r.tool));
        if let Some(v) = &r.version {
            s.push_str(&format!(", {v}"));
        }
        if let Some(p) = &r.path {
            s.push_str(&format!(", {p}"));
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_updates::fakes::FakeProber;
    use crate::deps::fakes::{ok, FakeProc};

    fn doctor(proc_: FakeProc, prober: FakeProber) -> Doctor {
        Doctor {
            proc_: Box::new(proc_),
            prober: Box::new(prober),
        }
    }

    #[test]
    fn a_git_version_is_its_first_three_numbers() {
        assert_eq!(
            parse_git_version("git version 2.43.0.windows.1\n").as_deref(),
            Some("2.43.0")
        );
        assert_eq!(
            parse_git_version("git version 2.39").as_deref(),
            Some("2.39")
        );
        assert_eq!(parse_git_version("git 2.39"), None);
        assert_eq!(parse_git_version("git version x"), None);
    }

    #[test]
    fn git_is_found_missing_or_unknown() {
        let row = |p: FakeProc| doctor(p, FakeProber::default()).rows().remove(0);
        let found = row(FakeProc::new(|_| Ok(ok("git version 2.43.0\n"))));
        assert_eq!(
            (found.tool.as_str(), found.status, found.version.as_deref()),
            ("git", DoctorStatus::Ok, Some("2.43.0"))
        );
        let missing = row(FakeProc::new(|_| Err(ProcError::NotFound)));
        assert_eq!(
            (missing.status, missing.version),
            (DoctorStatus::Missing, None)
        );
        let odd = row(FakeProc::new(|_| Ok(ok("something else"))));
        assert_eq!(odd.status, DoctorStatus::Unknown);
        let failed = row(FakeProc::new(|_| Err(ProcError::Timeout)));
        assert_eq!(failed.status, DoctorStatus::Unknown);
    }

    #[test]
    fn the_rows_are_git_then_every_agent_cli_and_no_terminal_server() {
        let rows = doctor(
            FakeProc::version("git version 2.43.0"),
            FakeProber::default(),
        )
        .rows();
        let tools: Vec<&str> = rows.iter().map(|r| r.tool.as_str()).collect();
        assert_eq!(tools, ["git", "claude", "codex", "antigravity"]);
    }

    /// An agent CLI's row: found with its version, found with none, or missing with how to
    /// get it when Keitora knows.
    #[test]
    fn an_agent_cli_is_found_unknown_or_missing_with_its_hint() {
        let prober = FakeProber {
            exes: [
                (CliKind::Claude, "/bin/claude".to_string()),
                (CliKind::Codex, "/bin/codex".to_string()),
            ]
            .into(),
            installed: std::sync::Mutex::new([(CliKind::Claude, "2.1.0".to_string())].into()),
            ..FakeProber::default()
        };
        let rows = doctor(FakeProc::version("git version 2.43.0"), prober).rows();
        let row = |tool: &str| rows.iter().find(|r| r.tool == tool).unwrap().clone();
        let claude = row("claude");
        assert_eq!(
            (
                claude.status,
                claude.path.as_deref(),
                claude.version.as_deref()
            ),
            (DoctorStatus::Ok, Some("/bin/claude"), Some("2.1.0"))
        );
        let codex = row("codex");
        assert_eq!((codex.status, codex.version), (DoctorStatus::Unknown, None));
        assert_eq!(codex.path.as_deref(), Some("/bin/codex"));
        let agy = row("antigravity");
        assert_eq!((agy.status, agy.path), (DoctorStatus::Missing, None));
        assert_eq!(
            agy.hint.as_deref(),
            crate::agent_updates::model::install_hint(CliKind::Antigravity)
        );
    }

    #[test]
    fn the_details_name_each_row() {
        let rows = [
            DoctorRow {
                tool: "git".into(),
                path: None,
                version: Some("2.43.0".into()),
                status: DoctorStatus::Ok,
                hint: None,
            },
            DoctorRow {
                tool: "codex".into(),
                path: None,
                version: None,
                status: DoctorStatus::Missing,
                hint: None,
            },
        ];
        let text = details_report("1.2.3", &rows);
        assert!(text.starts_with("Keitora dependency details\nkeitora: 1.2.3\nplatform: "));
        assert!(
            text.ends_with("git: ok, 2.43.0\ncodex: missing\n"),
            "{text}"
        );
    }
}
