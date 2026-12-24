//! What the settings' dependency section shows when the sessions run on rex.
//!
//! Keitora connects to the user's rex server and never installs, updates, starts or stops
//! it. So there is one row for it (whether it answers, the API revision it speaks, where it
//! listens) with no action, and the dependency status never asks for an install, an upgrade
//! or a restart.

use std::time::Duration;

use keitora_rex::{Endpoint, RexClient};
use keitora_surfaces::{DepsStatus, DoctorRow, DoctorStatus, FloorState};

/// The row's tool name, and the one the herdr row has.
pub const REX_TOOL: &str = "rex";
pub const HERDR_TOOL: &str = "herdr";
/// What to do about a server that does not answer: shown under its row.
pub const START_HINT: &str = "start it with `rex server start`";
/// How long one look at the server may take.
const PROBE_WAIT: Duration = Duration::from_secs(2);

/// What one look at the rex server found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RexProbe {
    /// Where it listens, as rex prints it; `None` when no address was found.
    pub endpoint: Option<String>,
    /// The newest API revision it speaks (0: it names none); `None` when it didn't answer.
    pub revision: Option<u32>,
}

/// `endpoint` as `rex server status` prints it.
fn endpoint_text(endpoint: &Endpoint) -> String {
    match endpoint {
        Endpoint::Pipe(name) => {
            let name = name.strip_prefix(r"\\.\pipe\").unwrap_or(name);
            format!("npipe:////./pipe/{name}")
        }
        Endpoint::Unix(path) => format!("unix://{}", path.display()),
    }
}

/// Look at the rex server at `given` (the run's own address), else, when the home may ask
/// (`lookup`), the one `rex server status` names. Starts nothing; blocks for at most a couple
/// of seconds.
pub fn probe(given: Option<&str>, lookup: bool) -> RexProbe {
    let endpoint = match given {
        Some(address) => Endpoint::parse(address),
        None if lookup => Endpoint::local().ok(),
        None => None,
    };
    let Some(endpoint) = endpoint else {
        return RexProbe {
            endpoint: given.map(str::to_owned),
            revision: None,
        };
    };
    let text = endpoint_text(&endpoint);
    RexProbe {
        endpoint: Some(text),
        revision: RexClient::new(endpoint).connect(PROBE_WAIT).ok(),
    }
}

/// The settings row for the rex server `probe` saw: found with its API revision, or not
/// found with the command that starts it. It never carries an action.
pub fn doctor_row(probe: &RexProbe) -> DoctorRow {
    let found = probe.revision.is_some();
    DoctorRow {
        tool: REX_TOOL.into(),
        path: probe.endpoint.clone(),
        version: probe.revision.map(|r| match r {
            0 => "running".to_owned(),
            n => format!("API revision {n}"),
        }),
        floor: None,
        status: if found {
            DoctorStatus::Ok
        } else {
            DoctorStatus::Missing
        },
        action: None,
        hint: (!found).then(|| START_HINT.to_owned()),
    }
}

/// `rows` as the settings show them on rex: no herdr row, and the rex row first.
pub fn doctor_rows(rows: Vec<DoctorRow>, probe: &RexProbe) -> Vec<DoctorRow> {
    std::iter::once(doctor_row(probe))
        .chain(rows.into_iter().filter(|r| r.tool != HERDR_TOOL))
        .collect()
}

/// The dependency status on rex: nothing to install, upgrade, pin or restart, whatever the
/// herdr on this machine looks like.
pub fn deps_status() -> DepsStatus {
    DepsStatus {
        herdr_installed: true,
        floor: FloorState::Ok,
        // A platform is named so the manual install route never shows.
        platform: Some(std::env::consts::OS.to_owned()),
        ..DepsStatus::default()
    }
}

/// Why a herdr dependency action is refused on rex.
pub const NOT_MANAGED: &str = "Keitora doesn't install, update or restart rex";

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::{DepsRunState, DoctorAction};

    fn row(tool: &str) -> DoctorRow {
        DoctorRow {
            tool: tool.into(),
            path: None,
            version: Some("1.2.3".into()),
            floor: None,
            status: DoctorStatus::Ok,
            action: Some(DoctorAction::Upgrade),
            hint: None,
        }
    }

    #[test]
    fn a_server_that_answers_is_found_with_its_revision_and_no_action() {
        let r = doctor_row(&RexProbe {
            endpoint: Some("npipe:////./pipe/rex-x".into()),
            revision: Some(31),
        });
        assert_eq!(r.tool, "rex");
        assert_eq!(r.status, DoctorStatus::Ok);
        assert_eq!(r.version.as_deref(), Some("API revision 31"));
        assert_eq!(r.path.as_deref(), Some("npipe:////./pipe/rex-x"));
        assert_eq!((r.action, r.hint), (None, None));
        // A server that names no revision still reads as running.
        let r = doctor_row(&RexProbe {
            endpoint: None,
            revision: Some(0),
        });
        assert_eq!(r.version.as_deref(), Some("running"));
    }

    #[test]
    fn a_server_that_does_not_answer_is_missing_with_the_start_command() {
        let r = doctor_row(&RexProbe {
            endpoint: None,
            revision: None,
        });
        assert_eq!(r.status, DoctorStatus::Missing);
        assert_eq!(r.hint.as_deref(), Some("start it with `rex server start`"));
        assert_eq!((r.action, r.version), (None, None));
    }

    #[test]
    fn the_rex_row_replaces_the_herdr_row_and_comes_first() {
        let probe = RexProbe {
            endpoint: None,
            revision: Some(31),
        };
        let rows = doctor_rows(vec![row("herdr"), row("git"), row("claude")], &probe);
        let tools: Vec<&str> = rows.iter().map(|r| r.tool.as_str()).collect();
        assert_eq!(tools, ["rex", "git", "claude"]);
    }

    #[test]
    fn the_status_asks_for_nothing() {
        let s = deps_status();
        assert!(s.herdr_installed);
        assert_eq!(s.floor, FloorState::Ok);
        assert_eq!(s.run, DepsRunState::Idle);
        assert!(s.prompt.is_none() && s.route.is_none() && s.pinned_bin.is_none());
        assert!(s.platform.is_some() && s.manual.reason.is_none());
    }

    #[test]
    fn an_endpoint_reads_as_rex_prints_it() {
        assert_eq!(
            endpoint_text(&Endpoint::Pipe(r"\\.\pipe\rex-x".into())),
            "npipe:////./pipe/rex-x"
        );
        assert_eq!(
            endpoint_text(&Endpoint::Unix("/run/rex.sock".into())),
            "unix:///run/rex.sock"
        );
        // An address that is no local one is shown as given, and nothing answers there.
        let p = probe(Some("tcp://example.com:1"), true);
        assert_eq!(p.endpoint.as_deref(), Some("tcp://example.com:1"));
        assert_eq!(p.revision, None);
        // A home that may not ask the machine's rex and names no server looks at none.
        let none = RexProbe {
            endpoint: None,
            revision: None,
        };
        assert_eq!(probe(None, false), none);
    }
}
