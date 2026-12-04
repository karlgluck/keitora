//! The worktree menu's Park: type `/park` into a worktree's agent session and submit
//! it, so the agent resets the worktree onto its parking branch at the latest main.

use keitora_core::session::SessionKey;
use keitora_core::transfer::{PaneControl, PaneError};
use keitora_surfaces::BackendError;
use keitora_tasks::dispatch::SUBMIT_DELAY;

/// The slash command Park types into the agent.
pub(crate) const PARK_COMMAND: &str = "/park";

/// Type [`PARK_COMMAND`] into `key`'s agent session and submit it. The panes type only
/// into a live session whose pane runs the worktree's agent CLI; one that refuses (no
/// such session, or not ready yet) is `Unavailable`.
pub(crate) fn park(panes: &dyn PaneControl, key: &SessionKey) -> Result<(), BackendError> {
    let delay_ms = u32::try_from(SUBMIT_DELAY.as_millis()).unwrap_or(u32::MAX);
    panes.write_line(key, PARK_COMMAND, delay_ms).map_err(|e| {
        let why = format!("could not park @{}: {e}", key.worktree);
        match e {
            PaneError::Refused(_) => BackendError::Unavailable(why),
            PaneError::Failed(_) => BackendError::Failed(why),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flows::fakes::FakePaneControl;
    use keitora_core::locks::lock;

    fn key() -> SessionKey {
        SessionKey {
            project: "proj".into(),
            worktree: "alpha".into(),
        }
    }

    #[test]
    fn park_types_the_park_command_into_the_session() {
        let panes = FakePaneControl::default();
        park(&panes, &key()).unwrap();
        assert_eq!(*lock(&panes.calls), vec!["write /park".to_string()]);
    }

    #[test]
    fn a_refused_write_is_unavailable_and_names_the_worktree() {
        let panes = FakePaneControl::default();
        *lock(&panes.write) = Err(PaneError::Refused("no session runs".into()));
        match park(&panes, &key()) {
            Err(BackendError::Unavailable(m)) => {
                assert!(m.starts_with("could not park @alpha"), "{m}")
            }
            other => panic!("{other:?}"),
        }
        *lock(&panes.write) = Err(PaneError::Failed("pipe closed".into()));
        assert!(matches!(
            park(&panes, &key()),
            Err(BackendError::Failed(m)) if m.contains("pipe closed")
        ));
    }
}
