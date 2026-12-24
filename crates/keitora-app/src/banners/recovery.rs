//! The recovery rules (`src/lib/recovery.ts`): the recovery banner's visibility, label,
//! count and spinner, and what a recovering pane says.

use keitora_surfaces::types::{
    DaemonRecovery, RecoveryItemState, RecoveryPhase, RecoveryQueueItem,
};

/// Recovery's reason code while the terminal server cannot be found (a stored name).
pub const HERDR_NOT_FOUND: &str = "herdr_not_found";

/// The banner shows while recovery is under way or sessions wait suspended. Not while the
/// terminal server cannot be found: the phase stays Healthy there, nothing is being
/// recovered, "Resume all" cannot work, and the rail's offline card already carries the
/// message.
pub fn banner_visible(info: &DaemonRecovery) -> bool {
    if info.reason_code.as_deref() == Some(HERDR_NOT_FOUND) {
        return false;
    }
    info.phase != RecoveryPhase::Healthy
        || info
            .queue
            .iter()
            .any(|i| i.state == RecoveryItemState::Suspended)
}

/// A pane's recovery state: waiting to be resumed, or parked until the user asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneRecoveryState {
    Recovering,
    Suspended,
}

/// The queue entry for `project`/`worktree`, if recovery owes it a resume.
pub fn recovery_item<'a>(
    info: &'a DaemonRecovery,
    project: &str,
    worktree: &str,
) -> Option<&'a RecoveryQueueItem> {
    info.queue
        .iter()
        .find(|i| i.project == project && i.worktree == worktree)
}

/// The pane's recovery state. A suspended entry wins in any phase (also leftovers while
/// Healthy). A session that already resumed this episode (`settled`) is live, so its pane
/// is not recovering, unless recovery is paused. Otherwise any phase but Healthy is
/// recovering, also for a pane recovery has not queued (yet) and for one whose resume failed.
#[cfg(test)]
pub fn pane_recovery_state(
    info: &DaemonRecovery,
    project: &str,
    worktree: &str,
) -> Option<PaneRecoveryState> {
    let item = recovery_item(info, project, worktree);
    pane_recovery_state_of(info, item, project, worktree)
}

/// [`pane_recovery_state`] with the session's queue entry already found
/// ([`recovery_item`]).
pub fn pane_recovery_state_of(
    info: &DaemonRecovery,
    item: Option<&RecoveryQueueItem>,
    project: &str,
    worktree: &str,
) -> Option<PaneRecoveryState> {
    if item.map(|i| i.state) == Some(RecoveryItemState::Suspended) {
        return Some(PaneRecoveryState::Suspended);
    }
    if info.phase != RecoveryPhase::Paused
        && info
            .settled
            .iter()
            .any(|s| s.project == project && s.worktree == worktree)
    {
        return None;
    }
    (info.phase != RecoveryPhase::Healthy).then_some(PaneRecoveryState::Recovering)
}

/// A recovering pane's line while the link to the rex server comes back.
pub const RECONNECTING: &str =
    "Reconnecting to rex \u{2014} your session will resume automatically";

/// What a recovering pane says about its session.
pub fn recovery_pane_message(
    info: &DaemonRecovery,
    item: Option<&RecoveryQueueItem>,
) -> &'static str {
    match item.map(|i| i.state) {
        Some(RecoveryItemState::Resuming) => return "Resuming your conversation\u{2026}",
        Some(RecoveryItemState::Queued) => return "Waiting for its turn to resume\u{2026}",
        _ => {}
    }
    if item.is_none()
        && matches!(
            info.phase,
            RecoveryPhase::Down | RecoveryPhase::AwaitHeadroom
        )
    {
        return "Waiting for memory \u{2014} your session will resume automatically";
    }
    match info.phase {
        RecoveryPhase::Restarting | RecoveryPhase::Reconciling => RECONNECTING,
        RecoveryPhase::Paused => "Recovery paused \u{2014} use \u{201C}Resume now\u{201D} above",
        _ => "Recovering\u{2026}",
    }
}

/// Whether the banner shows its resume button: when the backend allows a resume.
pub fn banner_resume_shown(info: &DaemonRecovery) -> bool {
    info.can_resume_now
}

/// The banner button's label.
pub fn banner_resume_label(info: &DaemonRecovery) -> &'static str {
    if info.reason_code.as_deref() == Some("headroom_cap")
        || info.phase == RecoveryPhase::AwaitHeadroom
    {
        return "Resume now (ignore memory check)";
    }
    if info.phase == RecoveryPhase::Healthy {
        return "Resume all";
    }
    "Resume now"
}

/// The banner's progress count while resuming (`{done} / {total}`), else `None`.
pub fn banner_count(info: &DaemonRecovery) -> Option<String> {
    (info.phase == RecoveryPhase::Resuming)
        .then(|| format!("{} / {}", info.resumed + info.failed, info.total))
}

/// Whether the banner shows its spinner: while the server restarts or sessions resume.
pub fn banner_busy(phase: RecoveryPhase) -> bool {
    matches!(
        phase,
        RecoveryPhase::Restarting | RecoveryPhase::Reconciling | RecoveryPhase::Resuming
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::types::RecoveryQueueItem;
    use RecoveryPhase::*;

    const PHASES: [RecoveryPhase; 7] = [
        Healthy,
        Down,
        AwaitHeadroom,
        Restarting,
        Reconciling,
        Resuming,
        Paused,
    ];

    fn info(f: impl FnOnce(&mut DaemonRecovery)) -> DaemonRecovery {
        let mut r = DaemonRecovery::healthy();
        f(&mut r);
        r
    }

    fn item(worktree: &str, state: RecoveryItemState) -> RecoveryQueueItem {
        RecoveryQueueItem {
            project: "p".into(),
            worktree: worktree.into(),
            state,
        }
    }

    // ---- bannerVisible ----

    #[test]
    fn stays_hidden_while_the_server_is_not_found_even_with_suspended_sessions() {
        let not_found = |r: &mut DaemonRecovery| {
            r.reason = Some("No rex server answers.".into());
            r.reason_code = Some(HERDR_NOT_FOUND.into());
        };
        assert!(!banner_visible(&info(not_found)));
        assert!(!banner_visible(&info(|r| {
            not_found(r);
            r.queue = vec![item("w", RecoveryItemState::Suspended)];
        })));
    }

    #[test]
    fn shows_while_not_healthy_or_while_sessions_wait_suspended() {
        assert!(!banner_visible(&DaemonRecovery::healthy()));
        assert!(!banner_visible(&info(
            |r| r.queue = vec![item("w", RecoveryItemState::Queued)]
        )));
        assert!(banner_visible(&info(
            |r| r.queue = vec![item("w", RecoveryItemState::Suspended)]
        )));
        for phase in PHASES.into_iter().filter(|p| *p != Healthy) {
            assert!(banner_visible(&info(|r| r.phase = phase)), "{phase:?}");
        }
    }

    /// The resume button shows exactly when the backend allows a resume.
    #[test]
    fn the_resume_button_shows_when_the_backend_allows_a_resume() {
        assert!(banner_resume_shown(&info(|r| {
            r.phase = Down;
            r.can_resume_now = true;
        })));
        assert!(!banner_resume_shown(&info(|r| r.phase = Down)));
    }

    // ---- bannerResumeLabel ----

    #[test]
    fn has_three_labels() {
        assert_eq!(
            banner_resume_label(&info(|r| r.phase = AwaitHeadroom)),
            "Resume now (ignore memory check)"
        );
        assert_eq!(
            banner_resume_label(&info(|r| {
                r.phase = Paused;
                r.reason_code = Some("headroom_cap".into());
            })),
            "Resume now (ignore memory check)"
        );
        assert_eq!(
            banner_resume_label(&info(
                |r| r.queue = vec![item("w", RecoveryItemState::Suspended)]
            )),
            "Resume all"
        );
        assert_eq!(
            banner_resume_label(&info(|r| {
                r.phase = Paused;
                r.reason_code = Some("crash_loop_early".into());
            })),
            "Resume now"
        );
        assert_eq!(banner_resume_label(&info(|r| r.phase = Down)), "Resume now");
    }

    // ---- bannerCount ----

    #[test]
    fn counts_finished_resumes_only_while_resuming() {
        let resuming = info(|r| {
            r.phase = Resuming;
            r.resumed = 2;
            r.failed = 1;
            r.total = 5;
        });
        assert_eq!(banner_count(&resuming).as_deref(), Some("3 / 5"));
        assert_eq!(
            banner_count(&info(|r| {
                r.phase = Down;
                r.total = 5;
            })),
            None
        );
    }

    /// The spinner turns exactly while the server restarts or sessions resume.
    #[test]
    fn banner_busy_while_restarting_reconciling_or_resuming() {
        for phase in PHASES {
            assert_eq!(
                banner_busy(phase),
                matches!(phase, Restarting | Reconciling | Resuming),
                "{phase:?}"
            );
        }
    }

    // ---- paneRecoveryState / recoveryPaneMessage ----

    /// Where the pane's key stands: absent, queued, resuming, suspended, or settled.
    #[derive(Clone, Copy, Debug)]
    enum Key {
        Absent,
        Queued,
        Resuming,
        Suspended,
        Settled,
    }

    const KEYS: [Key; 5] = [
        Key::Absent,
        Key::Queued,
        Key::Resuming,
        Key::Suspended,
        Key::Settled,
    ];

    fn session(worktree: &str) -> keitora_surfaces::types::RecoverySessionRef {
        keitora_surfaces::types::RecoverySessionRef {
            project: "p".into(),
            worktree: worktree.into(),
        }
    }

    /// A snapshot in `phase` where the key `p`/`w` stands at `key`, beside another
    /// session's suspended entry and settled ref that must not leak into it.
    fn keyed(phase: RecoveryPhase, key: Key) -> DaemonRecovery {
        info(|r| {
            r.phase = phase;
            r.queue = vec![item("other", RecoveryItemState::Suspended)];
            r.settled = vec![session("other-settled")];
            let state = match key {
                Key::Queued => Some(RecoveryItemState::Queued),
                Key::Resuming => Some(RecoveryItemState::Resuming),
                Key::Suspended => Some(RecoveryItemState::Suspended),
                Key::Absent | Key::Settled => None,
            };
            if let Some(state) = state {
                r.queue.push(item("w", state));
            }
            if matches!(key, Key::Settled) {
                r.settled.push(session("w"));
            }
        })
    }

    #[test]
    fn recovery_item_matches_project_and_worktree() {
        let r = keyed(Down, Key::Queued);
        assert_eq!(
            recovery_item(&r, "p", "w").map(|i| i.state),
            Some(RecoveryItemState::Queued)
        );
        assert!(recovery_item(&r, "q", "w").is_none());
        assert!(recovery_item(&r, "p", "x").is_none());
    }

    #[test]
    fn pane_recovery_state_for_every_phase_and_key() {
        use PaneRecoveryState::{Recovering, Suspended};
        for phase in PHASES {
            for key in KEYS {
                let want = match (phase, key) {
                    (_, Key::Suspended) => Some(Suspended),
                    (Paused, Key::Settled) => Some(Recovering),
                    (_, Key::Settled) => None,
                    (Healthy, _) => None,
                    _ => Some(Recovering),
                };
                assert_eq!(
                    pane_recovery_state(&keyed(phase, key), "p", "w"),
                    want,
                    "{phase:?} {key:?}"
                );
            }
        }
    }

    /// What the pane does with a recovery state, as the pane maps it (`None` is idle).
    fn pane_status_after(
        state: Option<PaneRecoveryState>,
        status: keitora_terminal::pane_status::Status,
    ) -> keitora_terminal::pane_status::Status {
        use keitora_terminal::pane_status::{next_pane_status, DaemonState, PaneRecovery};
        let rec = match state {
            None => PaneRecovery::Idle,
            Some(PaneRecoveryState::Recovering) => PaneRecovery::Recovering,
            Some(PaneRecoveryState::Suspended) => PaneRecovery::Suspended,
        };
        next_pane_status(status, DaemonState::Connected, rec).status
    }

    #[test]
    fn a_pane_launched_while_resuming_is_running_once_its_lane_is_settled() {
        use keitora_terminal::pane_status::{input_blocked, Status};
        // A resume in progress: another lane still queued, the person's lane not yet settled.
        let before = info(|r| {
            r.phase = Resuming;
            r.queue = vec![item("queued", RecoveryItemState::Queued)];
        });
        let state = pane_recovery_state(&before, "p", "w");
        assert_eq!(state, Some(PaneRecoveryState::Recovering));
        assert_eq!(
            pane_status_after(state, Status::Running),
            Status::Recovering
        );

        // Its launch settles the key (as the settle event does): the phase is still
        // Resuming, yet the pane is not recovering and lets input through.
        let after = info(|r| {
            r.phase = Resuming;
            r.queue = vec![item("queued", RecoveryItemState::Queued)];
            r.settled = vec![session("w")];
        });
        assert_eq!(after.phase, Resuming);
        let state = pane_recovery_state(&after, "p", "w");
        assert_eq!(state, None);
        let status = pane_status_after(state, Status::Running);
        assert_eq!(status, Status::Running);
        assert!(!input_blocked(status));

        // The lane still queued stays recovering and blocked, beside the settled one.
        let queued = pane_recovery_state(&after, "p", "queued");
        assert_eq!(queued, Some(PaneRecoveryState::Recovering));
        let status = pane_status_after(queued, Status::Running);
        assert_eq!(status, Status::Recovering);
        assert!(input_blocked(status));

        // Settling one lane does not settle another project's lane of the same name.
        assert_eq!(
            pane_recovery_state(&after, "q", "w"),
            Some(PaneRecoveryState::Recovering)
        );
    }

    #[test]
    fn a_healthy_phase_is_unaffected_by_the_settled_set() {
        use keitora_terminal::pane_status::Status;
        for settled in [false, true] {
            let r = info(|r| {
                r.phase = Healthy;
                if settled {
                    r.settled = vec![session("w")];
                }
            });
            let state = pane_recovery_state(&r, "p", "w");
            assert_eq!(state, None, "settled {settled}");
            assert_eq!(pane_status_after(state, Status::Running), Status::Running);
        }
    }

    #[test]
    fn another_projects_entry_is_not_this_pane() {
        let r = keyed(Healthy, Key::Suspended);
        assert_eq!(pane_recovery_state(&r, "q", "w"), None);
    }

    #[test]
    fn recovery_pane_message_for_every_phase_and_key() {
        const RESUMING: &str = "Resuming your conversation\u{2026}";
        const QUEUED: &str = "Waiting for its turn to resume\u{2026}";
        const MEMORY: &str = "Waiting for memory \u{2014} your session will resume automatically";
        const RESTARTING: &str =
            "Reconnecting to rex \u{2014} your session will resume automatically";
        const PAUSED: &str = "Recovery paused \u{2014} use \u{201C}Resume now\u{201D} above";
        const RECOVERING: &str = "Recovering\u{2026}";
        for phase in PHASES {
            for key in KEYS {
                let r = keyed(phase, key);
                let it = recovery_item(&r, "p", "w");
                let want = match key {
                    Key::Resuming => RESUMING,
                    Key::Queued => QUEUED,
                    _ if it.is_none() && matches!(phase, Down | AwaitHeadroom) => MEMORY,
                    _ if matches!(phase, Restarting | Reconciling) => RESTARTING,
                    _ if phase == Paused => PAUSED,
                    _ => RECOVERING,
                };
                assert_eq!(recovery_pane_message(&r, it), want, "{phase:?} {key:?}");
            }
        }
    }

    /// The copy is React's, byte for byte (`src/lib/recovery.ts`), one assertion per row.
    #[test]
    fn recovery_pane_message_matches_reacts_copy() {
        let msg = |phase, state: Option<RecoveryItemState>| {
            let it = state.map(|s| item("w", s));
            recovery_pane_message(&info(|r| r.phase = phase), it.as_ref())
        };
        assert_eq!(
            msg(Resuming, Some(RecoveryItemState::Resuming)),
            "Resuming your conversation…"
        );
        assert_eq!(
            msg(Resuming, Some(RecoveryItemState::Queued)),
            "Waiting for its turn to resume…"
        );
        assert_eq!(
            msg(Down, None),
            "Waiting for memory — your session will resume automatically"
        );
        assert_eq!(
            msg(AwaitHeadroom, None),
            "Waiting for memory — your session will resume automatically"
        );
        assert_eq!(
            msg(Restarting, None),
            "Reconnecting to rex — your session will resume automatically"
        );
        assert_eq!(
            msg(Reconciling, Some(RecoveryItemState::Suspended)),
            "Reconnecting to rex — your session will resume automatically"
        );
        assert_eq!(
            msg(Paused, None),
            "Recovery paused — use “Resume now” above"
        );
        assert_eq!(msg(Resuming, None), "Recovering…");
        assert_eq!(msg(Down, Some(RecoveryItemState::Suspended)), "Recovering…");
    }
}
