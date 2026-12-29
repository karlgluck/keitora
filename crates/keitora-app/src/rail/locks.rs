//! A lane's lock chip: what its jobs hold of the machine's named locks, or wait for.

use keitora_surfaces::machine_locks::{LaneLocks, LockMode};

/// The lock chip's tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LockTone {
    /// A job of the lane is waiting for a lock: the lane is held up.
    Waiting,
    /// The lane's jobs hold locks and wait for none.
    Holding,
}

/// The first name and how many more there are: `ubt`, `ubt +1`.
fn first_and_more<'a>(mut names: impl Iterator<Item = &'a str>) -> Option<String> {
    let first = names.next()?;
    Some(match names.count() {
        0 => first.to_string(),
        more => format!("{first} +{more}"),
    })
}

/// Compact chip text, and its tone: `waiting · ubt` while any job waits, else
/// `holds ubt +1`. `None` when the lane's jobs neither hold nor wait.
pub fn lock_chip(locks: &LaneLocks) -> Option<(String, LockTone)> {
    if let Some(names) = first_and_more(locks.waits.iter().map(|w| w.name.as_str())) {
        return Some((format!("waiting · {names}"), LockTone::Waiting));
    }
    first_and_more(locks.holds.iter().map(|h| h.name.as_str()))
        .map(|names| (format!("holds {names}"), LockTone::Holding))
}

/// `a`, `a and b`, `a, b and c`.
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The chip's title, in full: every lock held and how, every lock waited for and who is
/// in the way.
pub fn lock_title(locks: &LaneLocks) -> String {
    let mut lines = Vec::new();
    if !locks.holds.is_empty() {
        let held: Vec<String> = locks
            .holds
            .iter()
            .map(|h| match h.mode {
                LockMode::Alone => format!("{} alone", h.name),
                LockMode::Share => format!("{} shared", h.name),
            })
            .collect();
        lines.push(format!("Holds {}.", listed(&held)));
    }
    for wait in &locks.waits {
        let what = match wait.mode {
            LockMode::Alone => format!("Waiting to have {} alone", wait.name),
            LockMode::Share => format!("Waiting to share {}", wait.name),
        };
        lines.push(if wait.behind.is_empty() {
            format!("{what}.")
        } else {
            format!("{what}, behind {}.", listed(&wait.behind))
        });
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::machine_locks::{LaneHold, LaneWait};

    fn hold(name: &str, mode: LockMode) -> LaneHold {
        LaneHold {
            name: name.into(),
            mode,
        }
    }

    fn wait(name: &str, mode: LockMode, behind: &[&str]) -> LaneWait {
        LaneWait {
            name: name.into(),
            mode,
            behind: behind.iter().map(|b| b.to_string()).collect(),
        }
    }

    #[test]
    fn a_lane_with_no_locks_has_no_chip() {
        assert_eq!(lock_chip(&LaneLocks::default()), None);
        assert_eq!(lock_title(&LaneLocks::default()), "");
    }

    #[test]
    fn holding_names_the_first_lock_and_counts_the_rest() {
        let mut locks = LaneLocks {
            holds: vec![hold("ubt", LockMode::Alone)],
            waits: vec![],
        };
        assert_eq!(
            lock_chip(&locks),
            Some(("holds ubt".into(), LockTone::Holding))
        );
        assert_eq!(lock_title(&locks), "Holds ubt alone.");

        locks.holds.push(hold("machine", LockMode::Share));
        locks.holds.push(hold("desktop", LockMode::Alone));
        assert_eq!(
            lock_chip(&locks),
            Some(("holds ubt +2".into(), LockTone::Holding))
        );
        assert_eq!(
            lock_title(&locks),
            "Holds ubt alone, machine shared and desktop alone."
        );
    }

    #[test]
    fn waiting_wins_and_says_who_is_in_the_way() {
        let locks = LaneLocks {
            holds: vec![hold("desktop", LockMode::Alone)],
            waits: vec![
                wait("machine", LockMode::Alone, &["proj/alpha", "pid 9"]),
                wait("ubt", LockMode::Share, &[]),
            ],
        };
        assert_eq!(
            lock_chip(&locks),
            Some(("waiting · machine +1".into(), LockTone::Waiting))
        );
        assert_eq!(
            lock_title(&locks),
            "Holds desktop alone.\n\
             Waiting to have machine alone, behind proj/alpha and pid 9.\n\
             Waiting to share ubt."
        );
    }
}
