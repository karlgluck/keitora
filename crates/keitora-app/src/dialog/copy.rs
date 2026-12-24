//! The dialogs' copy and rules, ported from the earlier TypeScript dialogs (`WorktreePicker.tsx`, `CreateWorktreeDialog.tsx`) and the task store's worktree-name
//! check, so the dialogs say and refuse exactly what those did.

use keitora_surfaces::format::plural;

/// The worktree picker's primary button.
pub fn track_label(chosen: usize, saving: bool) -> String {
    match (saving, chosen) {
        (true, _) => "Saving…".into(),
        (false, n) => format!("Track {n} {}", plural(n as u64, "worktree")),
    }
}

/// Where the worktree picker is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerVariant {
    /// The add-project flow's second step.
    Onboarding,
    /// On its own, over the app.
    Modal,
}

impl PickerVariant {
    /// The button that leaves without tracking.
    pub fn dismiss_label(self) -> &'static str {
        match self {
            PickerVariant::Onboarding => "Skip for now",
            PickerVariant::Modal => "Cancel",
        }
    }

    /// The button under "No worktrees found".
    pub fn empty_label(self) -> &'static str {
        match self {
            PickerVariant::Onboarding => "Continue",
            PickerVariant::Modal => "Close",
        }
    }
}

/// A session action that ends what is running: the rail's Restart, Start fresh and
/// Terminate (React's confirm-kill surface in `TerminalPane.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKill {
    Restart,
    Fresh,
    Terminate,
}

/// What the confirm says before a [`SessionKill`]: the message and the confirm label are
/// React's `restartConfirmCopy` / `terminateConfirmCopy` word for word; the title is the
/// menu entry that asked (React's surface sits in the pane and has none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionKillCopy {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
}

impl SessionKill {
    pub fn copy(self) -> SessionKillCopy {
        let (title, message, confirm_label) = match self {
            SessionKill::Restart => (
                "Restart session?",
                "This will terminate the running session and resume its most recent \
                 conversation. Output since your last visit will be lost.",
                "Confirm kill",
            ),
            SessionKill::Fresh => (
                "Start fresh conversation?",
                "This will end the running session and start a new, empty conversation. The \
                 previous conversation stays on disk.",
                "Confirm fresh start",
            ),
            SessionKill::Terminate => (
                "Terminate session?",
                "This will terminate the running session. It stays down, and is not resumed, \
                 until you launch it again.",
                "Confirm terminate",
            ),
        };
        SessionKillCopy {
            title: title.into(),
            message: message.into(),
            confirm_label: confirm_label.into(),
        }
    }

    /// Whether to ask first (`restartNeedsConfirm`): only while a session may be running.
    /// A worktree the user terminated, or whose session is offline (ended, lost, never
    /// started), has nothing to kill, so the action runs at once. A session the snapshot
    /// doesn't know yet is taken as running: asking once too often beats killing a turn.
    pub fn needs_confirm(
        terminated: bool,
        state: Option<keitora_surfaces::types::SessionState>,
    ) -> bool {
        !terminated && state != Some(keitora_surfaces::types::SessionState::Offline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_kill_copy_is_reacts_word_for_word() {
        let r = SessionKill::Restart.copy();
        assert_eq!(
            r.message,
            "This will terminate the running session and resume its most recent conversation. \
             Output since your last visit will be lost."
        );
        assert_eq!(r.confirm_label, "Confirm kill");
        let f = SessionKill::Fresh.copy();
        assert_eq!(
            f.message,
            "This will end the running session and start a new, empty conversation. The \
             previous conversation stays on disk."
        );
        assert_eq!(f.confirm_label, "Confirm fresh start");
        let t = SessionKill::Terminate.copy();
        assert_eq!(
            t.message,
            "This will terminate the running session. It stays down, and is not resumed, until \
             you launch it again."
        );
        assert_eq!(t.confirm_label, "Confirm terminate");
        assert_eq!(r.title, "Restart session?");
        assert_eq!(f.title, "Start fresh conversation?");
        assert_eq!(t.title, "Terminate session?");
    }

    #[test]
    fn only_a_session_that_may_be_running_asks_first() {
        use keitora_surfaces::types::SessionState as S;
        for s in [S::Idle, S::Busy, S::Waiting] {
            assert!(SessionKill::needs_confirm(false, Some(s)), "{s:?}");
            assert!(
                !SessionKill::needs_confirm(true, Some(s)),
                "terminated {s:?}"
            );
        }
        assert!(!SessionKill::needs_confirm(false, Some(S::Offline)));
        assert!(SessionKill::needs_confirm(false, None));
        assert!(!SessionKill::needs_confirm(true, None));
    }

    #[test]
    fn the_track_button_counts_the_chosen_worktrees() {
        assert_eq!(track_label(1, false), "Track 1 worktree");
        assert_eq!(track_label(3, false), "Track 3 worktrees");
        assert_eq!(track_label(0, false), "Track 0 worktrees");
        assert_eq!(track_label(3, true), "Saving…");
    }

    #[test]
    fn the_picker_s_dismiss_and_empty_buttons_follow_its_host() {
        assert_eq!(PickerVariant::Onboarding.dismiss_label(), "Skip for now");
        assert_eq!(PickerVariant::Modal.dismiss_label(), "Cancel");
        assert_eq!(PickerVariant::Onboarding.empty_label(), "Continue");
        assert_eq!(PickerVariant::Modal.empty_label(), "Close");
    }
}
