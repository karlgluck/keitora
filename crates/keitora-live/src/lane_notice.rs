//! One-line notices Keitora owes a lane's agent.
//!
//! When a lane that was sent a file dispatch ends that turn, the lane that asked for the
//! dispatch is told in one typed line. A notice waits for the asking lane's agent to be up
//! and idle (the gate a dispatch waits for), is typed once, and is dropped if that takes
//! too long. Notices are kept in memory only: a lost one costs the asker a look at the
//! project's own records, never state.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use keitora_core::session::SessionKey;
use keitora_surfaces::rules::Gate;
use keitora_tasks::dispatch::SUBMIT_DELAY;
use keitora_tasks::UserConfig;

use crate::real::State;

/// How long a notice waits for its lane. Later than this it is old news: the asker has
/// had to look for itself.
pub(crate) const NOTICE_FOR: Duration = Duration::from_secs(3600);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

type Queue = VecDeque<(String, Instant)>;

/// The notices owed, oldest first, by (resolved project, worktree).
#[derive(Default)]
pub(crate) struct LaneNotices(Mutex<HashMap<(String, String), Queue>>);

impl LaneNotices {
    /// Owe `worktree` of `project` the line `text` from `at`.
    pub(crate) fn owe(&self, project: &str, worktree: &str, text: String, at: Instant) {
        lock(&self.0)
            .entry((project.to_string(), worktree.to_string()))
            .or_default()
            .push_back((text, at));
    }

    /// The lines `worktree` of `project` is owed, oldest first.
    #[cfg(test)]
    pub(crate) fn owed(&self, project: &str, worktree: &str) -> Vec<String> {
        lock(&self.0)
            .get(&(project.to_string(), worktree.to_string()))
            .map(|q| q.iter().map(|(t, _)| t.clone()).collect())
            .unwrap_or_default()
    }

    fn lanes(&self) -> Vec<(String, String)> {
        lock(&self.0).keys().cloned().collect()
    }

    /// The lane's oldest notice and when it was owed.
    fn front(&self, lane: &(String, String)) -> Option<(String, Instant)> {
        lock(&self.0).get(lane).and_then(|q| q.front().cloned())
    }

    /// Forget the lane's oldest notice.
    fn pop(&self, lane: &(String, String)) {
        let mut all = lock(&self.0);
        if let Some(q) = all.get_mut(lane) {
            q.pop_front();
            if q.is_empty() {
                all.remove(lane);
            }
        }
    }

    fn forget(&self, lane: &(String, String)) {
        lock(&self.0).remove(lane);
    }
}

/// What to do about a lane's oldest notice now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Type,
    Wait,
    Drop,
}

/// Pure: the step for a notice owed since `waited` ago to a lane whose send gate reads
/// `gate`.
pub(crate) fn step(gate: &Gate, waited: Duration) -> Step {
    match gate {
        Gate::Go => Step::Type,
        _ if waited >= NOTICE_FOR => Step::Drop,
        _ => Step::Wait,
    }
}

/// Type the oldest notice of each lane that is ready for one, on the backend's worker (the
/// poll). One a lane a tick: the typed line holds the lane until its turn is seen. `user`
/// is the registry as the tick read it.
pub(crate) fn type_owed(s: &State, user: &UserConfig) {
    for lane in s.lane_notices.lanes() {
        if !s.is_live() {
            return;
        }
        let (project, worktree) = (&lane.0, &lane.1);
        let Ok((_, config)) = s.project_config_by_name_in(user, project) else {
            s.lane_notices.forget(&lane);
            continue;
        };
        // Held from the gate's read to the hold's mark, as a dispatch does.
        let _gate = lock(&s.send_gate);
        let read = s.dispatch_lane(&config, worktree);
        let now = Instant::now();
        // The ones too old to matter go first, whatever the lane is doing.
        let text = loop {
            let Some((text, since)) = s.lane_notices.front(&lane) else {
                break None;
            };
            match step(&read.gate, now.saturating_duration_since(since)) {
                Step::Type => break Some(text),
                Step::Wait => break None,
                Step::Drop => {
                    s.lane_notices.pop(&lane);
                    eprintln!("keitora-app: {project}/{worktree} never went idle for: {text}");
                }
            }
        };
        let Some(text) = text else {
            continue;
        };
        // Owed once, whatever the typing comes to.
        s.lane_notices.pop(&lane);
        let session = SessionKey {
            project: project.clone(),
            worktree: worktree.clone(),
        };
        let delay = u32::try_from(SUBMIT_DELAY.as_millis()).unwrap_or(u32::MAX);
        match s.panes.write_line(&session, &text, delay) {
            Ok(()) => {
                if let Some(row) = &read.row {
                    s.dispatch_holds.mark(project, worktree, row, now);
                }
            }
            Err(e) => {
                eprintln!("keitora-app: couldn't type a notice into {project}/{worktree}: {e}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_typed_into_an_idle_lane_waits_for_a_busy_one_and_is_dropped_late() {
        let min = Duration::from_secs(60);
        assert_eq!(step(&Gate::Go, min), Step::Type);
        assert_eq!(step(&Gate::Go, NOTICE_FOR * 2), Step::Type);
        for gate in [
            Gate::Starting,
            Gate::NotIdle("busy".into()),
            Gate::SendSettling,
            Gate::NoAgent,
            Gate::Offline,
        ] {
            assert_eq!(step(&gate, min), Step::Wait, "{gate:?}");
            assert_eq!(step(&gate, NOTICE_FOR), Step::Drop, "{gate:?}");
        }
    }

    #[test]
    fn notices_are_owed_oldest_first_a_lane_at_a_time() {
        let n = LaneNotices::default();
        let now = Instant::now();
        n.owe("proj", "main", "one".into(), now);
        n.owe("proj", "main", "two".into(), now);
        n.owe("proj", "alpha", "three".into(), now);
        let main = ("proj".to_string(), "main".to_string());
        assert_eq!(n.owed("proj", "main"), vec!["one", "two"]);
        assert_eq!(n.front(&main).map(|(t, _)| t).as_deref(), Some("one"));
        n.pop(&main);
        assert_eq!(n.owed("proj", "main"), vec!["two"]);
        n.pop(&main);
        assert!(n.owed("proj", "main").is_empty());
        assert_eq!(n.lanes(), vec![("proj".to_string(), "alpha".to_string())]);
        n.forget(&("proj".to_string(), "alpha".to_string()));
        assert!(n.lanes().is_empty());
    }
}
