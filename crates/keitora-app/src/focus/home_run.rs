//! A run on a home: the real backend's sessions run on the user's rex server
//! ([`keitora_live::RexHost`]), which the app only connects to, and the panes attach to
//! them.
//!
//! The focus shell gets the backend's [`PaneSource`] (over the host's pane port and the
//! backend's sessions), plus a [`RexRun`] that hears the connection lost. The panes are kept
//! through a loss: recovery connects again and resumes the lanes into them. When the
//! app goes, the home's sessions stay for the next start, or are ended when the launch says
//! the terminals end with the app. The rex server itself is never stopped.
//!
//! A demo run, a screenshot and a home with no lane yet get no server.

use std::sync::Arc;
use std::time::Duration;

use keitora_core::run::ServerLife;
use keitora_live::{RexHost, SessionHost as _};
use keitora_surfaces::PaneSource;
use serde_json::json;

use super::served::{Exited, ServerHandle, ServerReport, ServerRun};
use super::Terminals;

/// How long the app's end waits for a home's rex sessions to end. Nothing else ends them
/// once the app is gone; each is one local call.
pub const REX_TEARDOWN_WAIT: Duration = Duration::from_secs(5);

/// The panes `source` attaches over the rex server `host` connects to, and the run that
/// ends the home's sessions with the app when `life` says so.
pub fn rex_terminals(host: Arc<RexHost>, life: ServerLife, source: Arc<PaneSource>) -> Terminals {
    Terminals::Served {
        source,
        run: ServerHandle::new(Box::new(RexRun { host, life })),
    }
}

/// The user's rex server as the focus shell holds it: a lost connection is waited out (the
/// server is the user's and may be started again), and the app's end leaves the server
/// running.
pub struct RexRun {
    pub host: Arc<RexHost>,
    pub life: ServerLife,
}

impl ServerRun for RexRun {
    fn label(&self) -> &'static str {
        "rex terminal server"
    }

    fn torn_down(&self) -> &'static str {
        "the home's rex run"
    }

    #[cfg(any(test, feature = "perf"))]
    fn start_json(&self) -> serde_json::Value {
        json!({ "server": "rex", "sessions": self.host.label_prefix() })
    }

    fn check(&self) -> Result<(), String> {
        match self.host.gone() {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    /// One message once the host says the server went away. The host tells whoever asked
    /// before it happened, so the wait is a thread of its own.
    fn exited(&self) -> Exited {
        let (tx, rx) = async_channel::bounded(1);
        let Some(gone) = self.host.exited() else {
            return rx;
        };
        let spawned = std::thread::Builder::new()
            .name("rex-server-watch".into())
            .spawn(move || {
                if gone.recv().is_ok() {
                    let _ = tx.send_blocking(None);
                }
            });
        if let Err(e) = spawned {
            eprintln!("keitora-app: no watch on the rex server: {e}");
        }
        rx
    }

    fn comes_back(&self) -> bool {
        true
    }

    /// The sessions stay for the next start unless the terminals end with the app; then
    /// they are ended on a thread the app's end waits for at most [`REX_TEARDOWN_WAIT`].
    fn teardown(self: Box<Self>) -> ServerReport {
        if self.life == ServerLife::Detached {
            return rex_report(None);
        }
        let host = self.host;
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rex-sessions-end".into())
            .spawn(move || {
                let _ = tx.send(host.stop().map_err(|e| e.to_string()));
            });
        let ended = match spawned {
            Err(e) => Err(format!("no thread to end them: {e}")),
            Ok(_) => match rx.recv_timeout(REX_TEARDOWN_WAIT) {
                Ok(done) => done,
                Err(_) => Err("they did not end in time".into()),
            },
        };
        rex_report(Some(ended))
    }
}

/// The report of a rex run's end: the sessions kept (`None`), or what ending them gave.
fn rex_report(ended: Option<Result<(), String>>) -> ServerReport {
    match ended {
        None => ServerReport {
            clean: true,
            summary: "the home's rex sessions keep running for the next start".into(),
            json: json!({ "server": "rex", "stopped": false, "kept": true }),
        },
        Some(Ok(())) => ServerReport {
            clean: true,
            summary: "the home's rex sessions ended; the rex server keeps running".into(),
            json: json!({ "server": "rex", "stopped": true }),
        },
        Some(Err(e)) => ServerReport {
            clean: false,
            summary: format!("the home's rex sessions: {e}"),
            json: json!({ "server": "rex", "stopped": false, "error": e }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rex_runs_end_reports_sessions_kept_ended_or_left_behind() {
        let kept = rex_report(None);
        assert!(kept.clean, "{}", kept.summary);
        assert_eq!(kept.json["kept"], json!(true));
        assert_eq!(kept.json["stopped"], json!(false));
        let ended = rex_report(Some(Ok(())));
        assert!(ended.clean, "{}", ended.summary);
        assert_eq!(ended.json["stopped"], json!(true));
        let left = rex_report(Some(Err("no".into())));
        assert!(!left.clean, "{}", left.summary);
        assert_eq!(left.json["error"], json!("no"));
        assert_eq!(left.json["server"], json!("rex"));
    }
}
