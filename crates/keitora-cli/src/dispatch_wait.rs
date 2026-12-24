//! Why a `task dispatch --wait` timed out, read from the app's `status.db`. The CLI
//! never asks the app or herdr.

use std::path::Path;
use std::time::Duration;

use keitora_tasks::{age_text, clock_text, freshness, AppProject, Freshness, StatusReader};
use serde_json::{json, Value};

/// How often `task dispatch --wait` re-reads its request row.
pub const REQUEST_POLL: Duration = Duration::from_millis(200);

/// What `status.db` says about the app, as a timed-out wait reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // one short-lived reading per timed-out wait
pub enum PresenceReading {
    /// No `status.db` to read (none configured, missing, unreadable or another
    /// schema): nothing can be said about an app.
    Unavailable,
    /// No app heartbeat: no writer at all (`None`), or its last one `age_s` ago.
    Stale { age_s: Option<u64> },
    /// An app heartbeats (whatever herdr does), with its row for this project.
    Fresh { project: Option<AppProject> },
}

/// The app's presence for `project` from the `status.db` at `status_db`, at `now_ms`.
pub fn presence_at(status_db: Option<&Path>, project: &str, now_ms: i64) -> PresenceReading {
    let Some(path) = status_db else {
        return PresenceReading::Unavailable;
    };
    let Ok(Some(reader)) = StatusReader::open(path) else {
        return PresenceReading::Unavailable;
    };
    let Ok(writer) = reader.writer() else {
        return PresenceReading::Unavailable;
    };
    match freshness(writer, now_ms) {
        Freshness::Stale { heartbeat_at } => PresenceReading::Stale {
            age_s: heartbeat_at.map(|h| u64::try_from((now_ms - h).max(0) / 1000).unwrap_or(0)),
        },
        Freshness::Fresh(_) | Freshness::NotReady(_) => PresenceReading::Fresh {
            project: reader.app_project(project).ok().flatten(),
        },
    }
}

/// Why a wait timed out: a stable `code` and the human `cause`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeoutDiag {
    pub code: &'static str,
    pub cause: String,
}

impl TimeoutDiag {
    fn new(code: &'static str, cause: impl Into<String>) -> TimeoutDiag {
        TimeoutDiag {
            code,
            cause: cause.into(),
        }
    }

    /// The legacy "no app" case, kept word for word.
    pub fn is_no_status(&self) -> bool {
        self.code == "no_status"
    }

    /// The `reason` a CLI cancel stores on the row.
    pub fn cancel_reason(&self, timeout_s: u64) -> String {
        if self.is_no_status() {
            format!("no running Keitora app picked it up within {timeout_s}s")
        } else {
            format!("timed out after {timeout_s}s: {}", self.cause)
        }
    }

    /// The JSON `diagnosis` object.
    pub fn json(&self) -> Value {
        json!({ "code": self.code, "cause": self.cause })
    }
}

/// Pure: what the app's presence alone says about a request nobody picked up. `Ok(row)`: the app runs and the project
/// is known and open (its presence `row`), so the request itself must say more.
fn diagnose_presence<'a>(
    p: &'a PresenceReading,
    project: &str,
    what: &str,
) -> Result<&'a AppProject, TimeoutDiag> {
    match p {
        PresenceReading::Unavailable => Err(TimeoutDiag::new(
            "no_status",
            format!("no running Keitora app picked up the {what}"),
        )),
        PresenceReading::Stale { age_s: Some(a) } => Err(TimeoutDiag::new(
            "app_stale",
            format!(
                "no Keitora app is updating status (last update {} ago); start Keitora, then retry",
                age_text(i64::try_from(*a).unwrap_or(i64::MAX))
            ),
        )),
        PresenceReading::Stale { age_s: None } => Err(TimeoutDiag::new(
            "app_stale",
            "no Keitora app has reported status on this machine; start Keitora, then retry",
        )),
        PresenceReading::Fresh { project: None } => Err(TimeoutDiag::new(
            "project_unknown",
            format!(
                "Keitora is running but hasn't reported project {project} yet (it may predate this check or have just been registered)"
            ),
        )),
        PresenceReading::Fresh { project: Some(row) } if row.open_reported_at.is_none() => {
            Err(TimeoutDiag::new(
                "window_unreported",
                "Keitora is running but its window hasn't reported open projects",
            ))
        }
        PresenceReading::Fresh { project: Some(row) } if !row.open => Err(TimeoutDiag::new(
            "project_not_open",
            format!(
                "Keitora is running but project {project} is not open in its window; open it in Keitora, then retry"
            ),
        )),
        PresenceReading::Fresh { project: Some(row) } => Ok(row),
    }
}

/// The app runs and the project is open, yet no pass examined the request (its
/// last pass at `last_pass`, unix ms).
fn not_examined(last_pass: Option<i64>) -> TimeoutDiag {
    TimeoutDiag::new(
        "not_examined",
        format!(
            "Keitora is running but has not examined the request (last pass {})",
            last_pass.map_or_else(|| "never".to_string(), clock_text)
        ),
    )
}

/// Pure: why a dispatch request (which records nothing per row) was never picked
/// up: the presence rules, else that the app never served it.
pub fn diagnose_dispatch_timeout(p: &PresenceReading, project: &str, what: &str) -> TimeoutDiag {
    diagnose_presence(p, project, what).map_or_else(|d| d, |row| not_examined(row.last_pass_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "proj";

    fn app_row() -> AppProject {
        AppProject {
            project: PROJECT.into(),
            registry_key: PROJECT.into(),
            db_path: "D:/repos/proj/tasks.db".into(),
            open: true,
            open_reported_at: Some(1),
            watcher_state: "running".into(),
            watcher_started_at: Some(1),
            watcher_last_event_at: None,
            last_pass_at: None,
            last_pass_trigger: None,
            pending_count: 1,
            oldest_pending_at: None,
            restarts: 0,
            last_error: String::new(),
            last_error_at: None,
        }
    }

    #[test]
    fn ages_and_dispatch_diagnoses_follow_the_same_rules() {
        assert_eq!(
            [0, 119, 120, 7199, 7200].map(age_text),
            ["0s", "119s", "2m", "119m", "2h"]
        );
        let what = "dispatch of task 4 to @bravo (request 9)";
        let d = |p: &PresenceReading| diagnose_dispatch_timeout(p, PROJECT, what);
        assert_eq!(d(&PresenceReading::Unavailable).code, "no_status");
        assert!(d(&PresenceReading::Unavailable).is_no_status());
        assert_eq!(
            d(&PresenceReading::Unavailable).cancel_reason(30),
            "no running Keitora app picked it up within 30s"
        );
        assert_eq!(
            d(&PresenceReading::Stale { age_s: Some(30) }).code,
            "app_stale"
        );
        assert_eq!(d(&PresenceReading::Stale { age_s: None }).code, "app_stale");
        assert_eq!(
            d(&PresenceReading::Fresh { project: None }).code,
            "project_unknown"
        );
        let unreported = AppProject {
            open_reported_at: None,
            ..app_row()
        };
        assert_eq!(
            d(&PresenceReading::Fresh {
                project: Some(unreported)
            })
            .code,
            "window_unreported"
        );
        let closed = AppProject {
            open: false,
            ..app_row()
        };
        let not_open = d(&PresenceReading::Fresh {
            project: Some(closed),
        });
        assert_eq!(not_open.code, "project_not_open");
        assert_eq!(
            not_open.cancel_reason(30),
            "timed out after 30s: Keitora is running but project proj is not open in its window; open it in Keitora, then retry"
        );
        let examined = d(&PresenceReading::Fresh {
            project: Some(app_row()),
        });
        assert_eq!(examined.code, "not_examined");
        assert_eq!(
            examined.json(),
            json!({ "code": "not_examined", "cause": "Keitora is running but has not examined the request (last pass never)" })
        );
    }

    #[test]
    fn presence_without_a_readable_status_db_is_unavailable() {
        assert_eq!(presence_at(None, PROJECT, 0), PresenceReading::Unavailable);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            presence_at(Some(&dir.path().join("status.db")), PROJECT, 0),
            PresenceReading::Unavailable
        );
    }

    #[test]
    fn presence_reads_the_apps_row_for_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.db");
        let now = keitora_tasks::now_ms();
        let writer = keitora_tasks::WriterRow {
            instance_id: "app-1".into(),
            pid: 4242,
            version: "test".into(),
            started_at: now - 60_000,
            heartbeat_at: now,
            last_snapshot_at: Some(now),
            herdr_link: "up".into(),
            herdr_link_since: now - 60_000,
        };
        keitora_tasks::status_store::write_status_for_test(&path, writer, &[]).unwrap();
        assert_eq!(
            presence_at(Some(&path), PROJECT, now),
            PresenceReading::Fresh { project: None }
        );
        keitora_tasks::status_store::write_app_project_for_test(&path, &app_row()).unwrap();
        assert_eq!(
            presence_at(Some(&path), PROJECT, now),
            PresenceReading::Fresh {
                project: Some(app_row())
            }
        );
        // A heartbeat long past reads as no app, with its age.
        assert!(matches!(
            presence_at(Some(&path), PROJECT, now + 3_600_000),
            PresenceReading::Stale { age_s: Some(a) } if a >= 3_599
        ));
    }
}
