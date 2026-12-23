//! The CLI's drive requests served from the home's task stores.
//!
//! - Request serving ([`serve`]) needs real projects: the user's store is opened only if it
//!   already exists on this build's schema, and serving follows [`super::drive_live`].
//! - The CLI's pane verbs `read`, `send`, `reset` and `wake` are served
//!   ([`super::drive_serve`] has `send` and the relaunches) on real projects only with the
//!   live flows. A `swap` is refused: no window confirms one.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use keitora_core::drive::request::{parse_request, resolve_row, tail_cap, Outcome, Parsed};
use keitora_surfaces::BackendError;
use keitora_tasks::{DriveRequest, LocalStore, DRIVE_READ_RESULT_MAX};

use crate::real::{open_task_db, State};

use super::drive_live::{self as live, Live};
use super::drive_serve::{self as serving, Pre};
pub use super::drive_serve::{NO_SWAP, SERVE_BUG};

/// Reads a session's pane for a served `read`.
pub trait PaneReader: Send + Sync {
    /// The last `lines` lines of `worktree`'s pane in the project registered as `key`.
    fn read(&self, key: &str, worktree: &str, lines: u32) -> Result<String, String>;
}

/// No pane can be read: the backend has no sessions.
pub struct NoPaneReader;

impl PaneReader for NoPaneReader {
    fn read(&self, _: &str, _: &str, _: u32) -> Result<String, String> {
        Err("the home's herdr server is not running".into())
    }
}

/// The task store of the registered project resolved as `resolved`
/// ([`State::project_config_by_name`]).
pub(crate) fn drive_db_by_name(state: &State, resolved: &str) -> Result<PathBuf, BackendError> {
    Ok(state.project_config_by_name(resolved)?.1.tasks.db_path)
}

/// Serve every pending drive request of the projects resolved as `names`, oldest first:
/// claim it, decide it, record the outcome. Only on real projects; a store that doesn't
/// exist yet, or has nothing pending, is never opened writable.
pub(crate) fn serve(state: &State, names: &[String]) {
    for name in names {
        // A backend that stopped serves nothing more; real projects while no other Keitora
        // app holds their `status.db` (checked per row).
        if !state.home().real_projects() || !state.is_live() {
            return;
        }
        if let Err(e) = serve_project(state, name) {
            eprintln!("keitora-app: couldn't serve the drive requests of {name}: {e:?}");
        }
    }
}

fn serve_project(state: &State, name: &str) -> Result<(), BackendError> {
    serve_live_project(state, name)
}

/// Record a claimed row's outcome: a deferred row back to pending with why, any other
/// resolved.
fn settle(local: &LocalStore, req: &DriveRequest, name: &str, outcome: &Outcome) {
    if outcome.status == "deferred" {
        let _ = local.drive_request_requeue(req.id);
        let _ = local.drive_request_note_wait(req.id, &outcome.reason);
    } else {
        resolve_row(local, req, name, outcome);
    }
}

/// Serve the drive requests of the real project resolved as `name` (see [`live`]): judged
/// read-only first, so a store with nothing for the app is never opened writable; the
/// rest claimed one by one while no Keitora app holds the user's `status.db`, each recorded
/// first so a later run can refuse its own leftovers. A swap's waiter owns its row and claim
/// once it starts.
fn serve_live_project(state: &State, name: &str) -> Result<(), BackendError> {
    let Some(claims) = state.home().drive_claims_file().map(live::Claims::at) else {
        return Ok(());
    };
    let db = drive_db_by_name(state, name)?;
    let project = serving::project(state, name);
    let now = chrono::Utc::now();
    let rows: Vec<(DriveRequest, Live)> = match open_task_db(&db).map_err(BackendError::Failed)? {
        Some(ro) => ro
            .drive_requests_pending()
            .unwrap_or_default()
            .into_iter()
            .map(|r| {
                let d = live::decision(state, name, project.as_ref(), &r, now);
                (r, d)
            })
            .filter(|(_, d)| *d != Live::Leave)
            .collect(),
        None => return Ok(()),
    };
    let leftovers = state.drive_rt.needs_sweep(&db) && claims.has(&db);
    if rows.is_empty() && !leftovers {
        return Ok(());
    }
    let local = live::open_store(&db)?;
    if state.drive_rt.first_sweep(&db) {
        claims.sweep(&db, &local);
    }
    for (req, d) in rows {
        if !state.is_live() {
            break;
        }
        // What a claimed row becomes.
        let claim = match d {
            Live::Leave | Live::Wait(_) => {
                if let Live::Wait(reason) = d {
                    let _ = local.drive_request_note_wait(req.id, &reason);
                }
                continue;
            }
            Live::Refuse(reason) => LiveClaim::Refuse(Outcome::refused(reason)),
            Live::Take => {
                let pre =
                    catch_unwind(AssertUnwindSafe(|| serving::pre(state, name, &local, &req)))
                        .unwrap_or(Pre::Serve);
                match pre {
                    Pre::Wait(reason) => {
                        let _ = local.drive_request_note_wait(req.id, &reason);
                        continue;
                    }
                    Pre::Relaunch(r) => LiveClaim::Relaunch(r),
                    Pre::Swap => LiveClaim::Refuse(Outcome::refused(serving::NO_CONFIRMER)),
                    Pre::Serve => LiveClaim::Decide,
                }
            }
        };
        // The user's Keitora app may have started since: it serves from then on.
        if !state.home().live_requests_open() {
            break;
        }
        match local.drive_request_begin(req.id) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => return Err(BackendError::Failed(e.to_string())),
        }
        // Recorded once it is ours, so a later run refuses it only if this one left it
        // claimed (best effort: the row is settled below either way).
        claims.add(&db, req.id);
        let outcome = match claim {
            LiveClaim::Refuse(o) => Some(o),
            LiveClaim::Decide => Some(
                catch_unwind(AssertUnwindSafe(|| decide(state, name, &local, &req)))
                    .unwrap_or_else(|_| Outcome::refused(SERVE_BUG)),
            ),
            LiveClaim::Relaunch(r) => catch_unwind(AssertUnwindSafe(|| {
                serving::start_relaunch(state, name, &req, r, claims.clone())
            }))
            .unwrap_or_else(|_| Some(Outcome::refused(SERVE_BUG))),
        };
        // A relaunch's job records its outcome and forgets its claim itself.
        let Some(outcome) = outcome else {
            continue;
        };
        settle(&local, &req, name, &outcome);
        claims.forget_if_settled(&db, &local, req.id);
    }
    Ok(())
}

/// What a claimed row on real projects becomes.
enum LiveClaim {
    /// Refused with this outcome.
    Refuse(Outcome),
    /// Decided now ([`decide`]).
    Decide,
    /// A reset or wake for the session worker ([`serving::start_relaunch`]).
    Relaunch(serving::Relaunch),
}

/// How request `req` of the project resolved as `name` ends: a `read` served, a `send`
/// delivered (or put back), and anything a pass judged not to relaunch refused.
pub(crate) fn decide(state: &State, name: &str, local: &LocalStore, req: &DriveRequest) -> Outcome {
    let lines = match parse_request(&req.kind, &req.payload) {
        Err(e) => return Outcome::refused(e),
        Ok(Parsed::Read { lines }) => lines,
        Ok(Parsed::Send { text, wake }) => {
            return serving::send(state, name, local, req, &text, wake)
        }
        // A swap is claimed through its own path: here only without the live flows.
        Ok(Parsed::Swap { .. }) => return Outcome::refused(NO_SWAP),
        Ok(Parsed::Restart { to, mode, .. }) => {
            return serving::restart_refusal(state, name, local, req, to.as_deref(), mode)
        }
    };
    let key = match serving::common(state, name, local, req, false) {
        Ok((key, _)) => key,
        Err(reason) => return Outcome::refused(reason),
    };
    match state.reader.read(&key, &req.worktree, lines) {
        Ok(text) => Outcome::applied(tail_cap(&text, DRIVE_READ_RESULT_MAX)),
        Err(e) => Outcome::refused(format!("could not read @{}: {e}", req.worktree)),
    }
}
