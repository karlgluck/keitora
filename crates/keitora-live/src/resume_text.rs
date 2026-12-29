//! The line typed into a lane after Keitora resumed its session by itself.
//!
//! A worktree may keep one line in the registry (`keitora config resume-text`). When
//! recovery brings the worktree's session back, because the terminal server it ran on was
//! lost, the lane is owed that line: it is typed once, when the lane's agent is up and idle
//! (the gate a dispatch waits for). Nothing else owes it: not a session the user starts,
//! restarts or starts fresh, and not one the server still ran when the app opened.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use keitora_core::session::SessionKey;
use keitora_surfaces::rules::Gate;
use keitora_tasks::dispatch::SUBMIT_DELAY;
use keitora_tasks::UserConfig;

use crate::real::State;

/// How long a resumed lane is owed its line. An agent not idle by then is doing something
/// else, and a line typed that late would land in the middle of it.
pub(crate) const OWED_FOR: Duration = Duration::from_secs(600);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a lane is owed: the session recovery started (its generation) and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owed {
    pub(crate) gen: u64,
    pub(crate) since: Instant,
}

/// The lanes owed their line, by (resolved project, worktree).
#[derive(Default)]
pub(crate) struct ResumeTexts(Mutex<HashMap<(String, String), Owed>>);

impl ResumeTexts {
    /// Recovery resumed `worktree` of `project` as the session of generation `gen`.
    pub(crate) fn owe(&self, project: &str, worktree: &str, gen: u64, at: Instant) {
        let owed = Owed { gen, since: at };
        lock(&self.0).insert((project.to_string(), worktree.to_string()), owed);
    }

    /// What `worktree` of `project` is owed, if anything.
    #[cfg(test)]
    pub(crate) fn owed(&self, project: &str, worktree: &str) -> Option<Owed> {
        lock(&self.0)
            .get(&(project.to_string(), worktree.to_string()))
            .copied()
    }

    fn all(&self) -> Vec<((String, String), Owed)> {
        lock(&self.0).iter().map(|(k, o)| (k.clone(), *o)).collect()
    }

    fn settle(&self, lane: &(String, String)) {
        lock(&self.0).remove(lane);
    }
}

/// What to do about one owed lane now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Type the line.
    Type,
    /// Its agent is not ready: look again next time.
    Wait,
    /// Owed nothing any more, and why.
    Drop(&'static str),
}

/// Pure: the step for a lane owed since `waited` ago for the session of generation
/// `owed_gen`, whose session now runs as `running_gen`, whose worktree keeps a line
/// (`has_text`) and whose send gate reads `gate`.
pub(crate) fn step(
    owed_gen: u64,
    running_gen: Option<u64>,
    has_text: bool,
    gate: &Gate,
    waited: Duration,
) -> Step {
    if !has_text {
        return Step::Drop("its worktree keeps no line");
    }
    // A session the user started again since is theirs, not recovery's.
    if running_gen != Some(owed_gen) {
        return Step::Drop("its session ended or was started again");
    }
    match gate {
        Gate::Go => Step::Type,
        _ if waited >= OWED_FOR => Step::Drop("its agent never went idle"),
        _ => Step::Wait,
    }
}

/// Type the line each owed lane is ready for, on the backend's worker (the poll, before it
/// sends any task, so the line is the first thing a resumed agent reads). `user` is the
/// registry as the tick read it.
pub(crate) fn type_owed(s: &State, user: &UserConfig) {
    for (lane, owed) in s.resume_texts.all() {
        if !s.is_live() {
            return;
        }
        let (project, worktree) = (&lane.0, &lane.1);
        let Ok((key, config)) = s.project_config_by_name_in(user, project) else {
            s.resume_texts.settle(&lane);
            continue;
        };
        let text = user
            .projects
            .get(&key)
            .and_then(|p| p.resume_text.get(worktree));
        // Held from the gate's read to the hold's mark, as a dispatch does.
        let _gate = lock(&s.send_gate);
        let read = s.dispatch_lane(&config, worktree);
        let now = Instant::now();
        let todo = step(
            owed.gen,
            s.session_gen(&key, worktree),
            text.is_some(),
            &read.gate,
            now.saturating_duration_since(owed.since),
        );
        let text = match (todo, text) {
            (Step::Wait, _) => continue,
            (Step::Type, Some(text)) => text,
            (Step::Drop(why), Some(_)) => {
                s.resume_texts.settle(&lane);
                eprintln!("keitora-app: no resume text typed into {project}/{worktree}: {why}");
                continue;
            }
            (_, None) => {
                s.resume_texts.settle(&lane);
                continue;
            }
        };
        // Owed once, whatever the typing comes to.
        s.resume_texts.settle(&lane);
        let session = SessionKey {
            project: project.clone(),
            worktree: worktree.clone(),
        };
        let delay = u32::try_from(SUBMIT_DELAY.as_millis()).unwrap_or(u32::MAX);
        match s.panes.write_line(&session, text, delay) {
            Ok(()) => {
                // A task waits for this turn, as it would for another task's.
                if let Some(row) = &read.row {
                    s.dispatch_holds.mark(project, worktree, row, now);
                }
                eprintln!("keitora-app: typed the resume text into {project}/{worktree}");
            }
            Err(e) => eprintln!(
                "keitora-app: couldn't type the resume text into {project}/{worktree}: {e}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn a_line_is_typed_only_into_the_idle_session_recovery_started() {
        assert_eq!(step(4, Some(4), true, &Gate::Go, MIN), Step::Type);
        // Still typed late, as long as the lane is ready when it is looked at.
        assert_eq!(step(4, Some(4), true, &Gate::Go, OWED_FOR * 2), Step::Type);
        // Not ready yet: it waits, and gives up once the lane has been busy too long.
        for gate in [
            Gate::Starting,
            Gate::NotIdle("busy".into()),
            Gate::SendSettling,
            Gate::NoAgent,
            Gate::Offline,
        ] {
            assert_eq!(step(4, Some(4), true, &gate, MIN), Step::Wait, "{gate:?}");
            assert!(
                matches!(step(4, Some(4), true, &gate, OWED_FOR), Step::Drop(_)),
                "{gate:?}"
            );
        }
        // A session started again since, or gone, is owed nothing; nor is a worktree
        // with no line.
        assert!(matches!(
            step(4, Some(5), true, &Gate::Go, MIN),
            Step::Drop(_)
        ));
        assert!(matches!(step(4, None, true, &Gate::Go, MIN), Step::Drop(_)));
        assert!(matches!(
            step(4, Some(4), false, &Gate::Go, MIN),
            Step::Drop(_)
        ));
    }

    #[test]
    fn a_lane_is_owed_until_settled_and_a_later_resume_replaces_an_earlier() {
        let owed = ResumeTexts::default();
        let t0 = Instant::now();
        assert_eq!(owed.owed("proj", "alpha"), None);
        owed.owe("proj", "alpha", 1, t0);
        owed.owe("proj", "alpha", 2, t0);
        assert_eq!(owed.owed("proj", "alpha").map(|o| o.gen), Some(2));
        assert_eq!(owed.owed("proj", "bravo"), None);
        assert_eq!(owed.all().len(), 1);
        owed.settle(&("proj".into(), "alpha".into()));
        assert_eq!(owed.owed("proj", "alpha"), None);
    }
}
