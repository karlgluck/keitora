//! `keitora session gate`: a hook entry point that decides nothing.
//!
//! Older versions installed this as an agent's permission hook, and hook files written
//! then still call it, with `--provider <agent>`. It prints nothing and exits 0 on every
//! path, which an agent reads as "no decision" and answers by showing its own dialog.
//!
//! For Codex this hook is also where a lane is recorded as waiting on a permission
//! prompt, so that is kept, with its report to a rex terminal. Claude records waiting from another hook, so its gate
//! records nothing. The hook's payload is never read.

use keitora_tasks::{current_worktree, resolve, Config, LocalStore, PathRoots};

use crate::program_status::{self, Agent, Kind, State};

/// What a gate call does besides exiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateAct {
    /// Nothing at all.
    Nothing,
    /// Record the worktree's session as `waiting`.
    RecordWaiting,
}

/// What the gate does for `--provider`, or the log message for a missing or unknown one.
pub fn gate_act(provider: Option<&str>) -> Result<GateAct, String> {
    match provider {
        Some("claude") => Ok(GateAct::Nothing),
        Some("codex") => Ok(GateAct::RecordWaiting),
        Some(p) => Err(format!("gate: unknown provider {p:?}")),
        None => Err("gate: no --provider given".to_string()),
    }
}

/// Record `me` as waiting, with its active task. Like every write that names no agent
/// session, it clears the session id stored for the lane.
pub fn record_waiting(local: &LocalStore, me: &str) -> keitora_tasks::Result<()> {
    let current = local.active_task_id(me).ok().flatten();
    local.session_upsert(me, "waiting", current, None)
}

/// Run the gate for this process's worktree. Every failure is logged to the hook log and
/// otherwise ignored.
fn gate(roots: &PathRoots, provider: Option<&str>) {
    use keitora_tasks::HookLogLevel::Error;
    let log = |message: &str| crate::hook_log::log(roots, Error, message);
    match gate_act(provider) {
        Ok(GateAct::Nothing) => {}
        Ok(GateAct::RecordWaiting) => {
            let recorded = resolve(roots, crate::project_env().as_deref())
                .map_err(|e| format!("gate: no project here: {e}"))
                .map(Config::from_project)
                .and_then(|config| {
                    LocalStore::open(&config.db_path)
                        .map_err(|e| format!("gate: store open failed: {e}"))
                })
                .and_then(|local| {
                    let me = current_worktree();
                    record_waiting(&local, &me)
                        .map_err(|e| format!("gate: recording waiting failed: {e}"))?;
                    // Inside a rex terminal the prompt is reported there too.
                    program_status::report(
                        roots,
                        &local,
                        &me,
                        Some(State::Blocked(Some(Kind::Permission))),
                        Some(Agent::Codex),
                    );
                    Ok(())
                });
            if let Err(message) = recorded {
                log(&message);
            }
        }
        Err(message) => log(&message),
    }
}

/// `keitora session gate --provider <p>`: print nothing and exit 0 on every path,
/// ignoring `--json`.
pub fn gate_main(roots: &PathRoots, provider: Option<&str>) -> ! {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gate(roots, provider))).is_err() {
        crate::hook_log::log(roots, keitora_tasks::HookLogLevel::Error, "gate: panicked");
    }
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_codex_records_and_an_unknown_provider_is_named() {
        assert_eq!(gate_act(Some("claude")), Ok(GateAct::Nothing));
        assert_eq!(gate_act(Some("codex")), Ok(GateAct::RecordWaiting));
        assert_eq!(
            gate_act(Some("gemini")).unwrap_err(),
            "gate: unknown provider \"gemini\""
        );
        assert_eq!(gate_act(None).unwrap_err(), "gate: no --provider given");
    }

    #[test]
    fn recording_waiting_writes_the_state_and_names_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::open(dir.path().join("tasks.db").to_str().unwrap()).unwrap();
        local
            .session_upsert_with_id("alpha", "busy", None, None, Some("s-1"))
            .unwrap();
        record_waiting(&local, "alpha").unwrap();
        assert_eq!(
            local.session_state_get("alpha").unwrap().as_deref(),
            Some("waiting")
        );
        assert!(local.session_ids().unwrap().is_empty());
    }
}
