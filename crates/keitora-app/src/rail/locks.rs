//! A lane's lock chip: what its jobs hold of the machine's named locks, or wait for.

use keitora_surfaces::machine_locks::{
    LaneFinder, LaneHold, LaneLocks, LanePlace, LockMode, LockParty, LockResource, MachineLocks,
};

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
/// `holds ubt +1` when a lock is held alone (named first), or `shares machine` when
/// every lock is shared. `None` when the lane's jobs neither hold nor wait.
pub fn lock_chip(locks: &LaneLocks) -> Option<(String, LockTone)> {
    if let Some(names) = first_and_more(locks.waits.iter().map(|w| w.name.as_str())) {
        return Some((format!("waiting · {names}"), LockTone::Waiting));
    }
    let alone = |h: &&LaneHold| h.mode == LockMode::Alone;
    let verb = if locks.holds.iter().any(|h| alone(&h)) {
        "holds"
    } else {
        "shares"
    };
    let shared = locks.holds.iter().filter(|h| !alone(h));
    let names = locks.holds.iter().filter(alone).chain(shared);
    first_and_more(names.map(|h| h.name.as_str()))
        .map(|names| (format!("{verb} {names}"), LockTone::Holding))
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

/// How many resources the dock lists before it sums up the rest.
pub const DOCK_LOCKS_SHOWN: usize = 6;

/// One resource in the dock: who holds it and who waits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockLock {
    pub name: String,
    /// Who holds it: `proj/alpha`, `proj/alpha +1`, or `free` with only waiters on record.
    pub held: String,
    /// `waiting: proj/bravo, pid 9`, while any job waits.
    pub waiting: Option<String>,
    /// Everything about it in full: each holder and waiter, how, and its command.
    pub title: String,
}

/// The dock's readout of the machine's locks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DockLocks {
    /// Nothing is held or waited for, or the tool is not installed: nothing is drawn.
    #[default]
    Hidden,
    /// The tool's answer could not be used; why.
    Unreadable(String),
    Shown {
        locks: Vec<DockLock>,
        /// Resources left out, past [`DOCK_LOCKS_SHOWN`].
        more: usize,
    },
}

fn party_line(lead: &str, party: &LockParty, lanes: &LaneFinder) -> String {
    format!("{lead} {}: {}", lanes.name(party), party.command)
}

fn dock_lock(resource: &LockResource, lanes: &LaneFinder) -> DockLock {
    let names = |parties: &[LockParty]| -> Vec<String> {
        let mut names: Vec<String> = parties.iter().map(|p| lanes.name(p)).collect();
        names.dedup();
        names
    };
    let held = match first_and_more(names(&resource.holders).iter().map(String::as_str)) {
        Some(held) => held,
        None => "free".to_string(),
    };
    let waiters = names(&resource.waiters);
    let waiting = (!waiters.is_empty()).then(|| format!("waiting: {}", waiters.join(", ")));

    let mut title = vec![match resource.limit {
        Some(limit) => format!("{} (shared by at most {limit})", resource.name),
        None => resource.name.clone(),
    }];
    for holder in &resource.holders {
        let lead = match holder.mode {
            LockMode::Alone => "Held alone by",
            LockMode::Share => "Shared by",
        };
        title.push(party_line(lead, holder, lanes));
    }
    for waiter in &resource.waiters {
        let lead = match waiter.mode {
            LockMode::Alone => "Waiting to have it alone:",
            LockMode::Share => "Waiting to share it:",
        };
        title.push(party_line(lead, waiter, lanes));
    }
    DockLock {
        name: resource.name.clone(),
        held,
        waiting,
        title: title.join("\n"),
    }
}

/// The dock's readout: resources with a waiter first (they are what holds work up), then
/// by name.
pub fn dock_locks(locks: &MachineLocks, lanes: &[LanePlace]) -> DockLocks {
    let resources = match locks {
        MachineLocks::NotInstalled => return DockLocks::Hidden,
        MachineLocks::Unreadable(why) => return DockLocks::Unreadable(why.clone()),
        MachineLocks::Known(resources) if resources.is_empty() => return DockLocks::Hidden,
        MachineLocks::Known(resources) => resources,
    };
    let finder = LaneFinder::new(lanes);
    let mut sorted: Vec<&LockResource> = resources.iter().collect();
    sorted.sort_by(|a, b| (a.waiters.is_empty(), &a.name).cmp(&(b.waiters.is_empty(), &b.name)));
    DockLocks::Shown {
        locks: sorted
            .iter()
            .take(DOCK_LOCKS_SHOWN)
            .map(|r| dock_lock(r, &finder))
            .collect(),
        more: sorted.len().saturating_sub(DOCK_LOCKS_SHOWN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::machine_locks::LaneWait;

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
    fn a_lane_that_only_shares_says_shares() {
        let mut locks = LaneLocks {
            holds: vec![hold("machine", LockMode::Share)],
            waits: vec![],
        };
        assert_eq!(
            lock_chip(&locks),
            Some(("shares machine".into(), LockTone::Holding))
        );
        assert_eq!(lock_title(&locks), "Holds machine shared.");

        locks.holds.push(hold("ubt", LockMode::Share));
        assert_eq!(
            lock_chip(&locks),
            Some(("shares machine +1".into(), LockTone::Holding))
        );
    }

    #[test]
    fn a_lock_held_alone_makes_it_holds_and_comes_first() {
        let locks = LaneLocks {
            holds: vec![
                hold("machine", LockMode::Share),
                hold("ubt", LockMode::Alone),
            ],
            waits: vec![],
        };
        assert_eq!(
            lock_chip(&locks),
            Some(("holds ubt +1".into(), LockTone::Holding))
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

    fn job(pid: u32, mode: LockMode, cwd: &str, command: &str) -> LockParty {
        LockParty {
            pid,
            mode,
            command: command.into(),
            cwd: cwd.into(),
            since: 100,
        }
    }

    fn places() -> Vec<LanePlace> {
        [
            ("proj/alpha", "D:/repos/proj/alpha"),
            ("proj/bravo", "D:/repos/proj/bravo"),
        ]
        .map(|(lane, path)| LanePlace {
            lane: lane.into(),
            path: path.into(),
        })
        .to_vec()
    }

    fn resource(name: &str, holders: Vec<LockParty>, waiters: Vec<LockParty>) -> LockResource {
        LockResource {
            name: name.into(),
            limit: None,
            holders,
            waiters,
        }
    }

    #[test]
    fn the_dock_shows_nothing_without_locks_and_says_why_it_cannot_read() {
        let lanes = places();
        assert_eq!(
            dock_locks(&MachineLocks::NotInstalled, &lanes),
            DockLocks::Hidden
        );
        assert_eq!(
            dock_locks(&MachineLocks::Known(vec![]), &lanes),
            DockLocks::Hidden
        );
        assert_eq!(
            dock_locks(&MachineLocks::Unreadable("timed out".into()), &lanes),
            DockLocks::Unreadable("timed out".into())
        );
    }

    #[test]
    fn the_dock_names_holders_and_waiters_by_lane() {
        let mut machine = resource(
            "machine",
            vec![
                job(1, LockMode::Share, "D:/repos/proj/alpha", "build.bat"),
                job(9, LockMode::Share, "D:/scratch", "cook.bat"),
            ],
            vec![job(
                2,
                LockMode::Alone,
                "D:/repos/proj/bravo/Source",
                "timing.bat -x",
            )],
        );
        machine.limit = Some(2);
        let ubt = resource(
            "ubt",
            vec![job(1, LockMode::Alone, "D:/repos/proj/alpha", "build.bat")],
            vec![],
        );
        // Given in name order, as the tool does; the one with a waiter comes first.
        let known = MachineLocks::Known(vec![ubt, machine]);
        let DockLocks::Shown { locks, more } = dock_locks(&known, &places()) else {
            panic!("expected locks to show");
        };
        assert_eq!(more, 0);
        assert_eq!(locks[0].name, "machine");
        assert_eq!(locks[0].held, "proj/alpha +1");
        assert_eq!(locks[0].waiting.as_deref(), Some("waiting: proj/bravo"));
        assert_eq!(
            locks[0].title,
            "machine (shared by at most 2)\n\
             Shared by proj/alpha: build.bat\n\
             Shared by pid 9: cook.bat\n\
             Waiting to have it alone: proj/bravo: timing.bat -x"
        );
        assert_eq!(locks[1].name, "ubt");
        assert_eq!(locks[1].held, "proj/alpha");
        assert_eq!(locks[1].waiting, None);
    }

    #[test]
    fn a_resource_only_waited_for_reads_free_and_the_rest_are_summed_up() {
        let many: Vec<LockResource> = (0..DOCK_LOCKS_SHOWN + 2)
            .map(|n| {
                resource(
                    &format!("r{n}"),
                    vec![],
                    vec![job(n as u32, LockMode::Share, "D:/scratch", "x")],
                )
            })
            .collect();
        let DockLocks::Shown { locks, more } = dock_locks(&MachineLocks::Known(many), &places())
        else {
            panic!("expected locks to show");
        };
        assert_eq!(locks.len(), DOCK_LOCKS_SHOWN);
        assert_eq!(more, 2);
        assert_eq!(locks[0].held, "free");
        assert_eq!(locks[0].waiting.as_deref(), Some("waiting: pid 0"));
    }
}
