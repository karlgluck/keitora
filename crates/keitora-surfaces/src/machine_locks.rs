//! The machine's named locks, as the `syslockrun` tool reports them: which jobs hold each
//! resource and which wait for it.
//!
//! Jobs take the locks by running through `syslockrun`; Keitora only shows them. A job is
//! tied to a lane by the folder it runs in.

use std::collections::HashMap;

use keitora_tasks::path_key::{is_within, normalize_path, FOLD_CASE};
use serde::Deserialize;

use crate::BackendFuture;

/// How a job has, or wants, a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LockMode {
    /// Nobody else has it.
    Alone,
    /// Others may share it.
    Share,
}

/// One job that holds a resource or waits for it.
///
/// The tool also reports how long ago `since` was; that is left out here because it
/// differs on every read, and two reads of an unchanged machine must compare equal.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LockParty {
    pub pid: u32,
    pub mode: LockMode,
    pub command: String,
    /// The folder the job runs in.
    pub cwd: String,
    /// When it started holding or waiting, in seconds since 1970.
    pub since: u64,
}

/// One resource that is held or waited for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LockResource {
    pub name: String,
    /// How many may share it at once, when the machine sets a limit.
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub holders: Vec<LockParty>,
    #[serde(default)]
    pub waiters: Vec<LockParty>,
}

/// What is known about the machine's locks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MachineLocks {
    /// The tool is not installed, or this world does not look.
    #[default]
    NotInstalled,
    /// The tool ran but its answer could not be used; why.
    Unreadable(String),
    /// Every resource that is held or waited for, in name order. Empty when none is.
    Known(Vec<LockResource>),
}

impl MachineLocks {
    pub fn resources(&self) -> &[LockResource] {
        match self {
            MachineLocks::Known(resources) => resources,
            _ => &[],
        }
    }
}

/// Reads what `syslockrun status --json` prints.
pub fn parse_status(json: &str) -> Result<Vec<LockResource>, String> {
    #[derive(Deserialize)]
    struct Status {
        resources: Vec<LockResource>,
    }
    serde_json::from_str::<Status>(json)
        .map(|status| status.resources)
        .map_err(|e| e.to_string())
}

/// The machine's locks, read on demand.
pub trait Locks: Send + Sync {
    fn machine_locks(&self) -> BackendFuture<MachineLocks>;
}

/// A world that does not look at the machine's locks.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocksOff;

impl Locks for LocksOff {
    fn machine_locks(&self) -> BackendFuture<MachineLocks> {
        Box::pin(async { Ok(MachineLocks::NotInstalled) })
    }
}

/// A lane and the folder its worktree is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanePlace {
    /// The lane's key, `project/worktree`.
    pub lane: String,
    pub path: String,
}

/// A resource a lane's job holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneHold {
    pub name: String,
    pub mode: LockMode,
}

/// A resource a lane's job waits for, and who is in its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneWait {
    pub name: String,
    pub mode: LockMode,
    /// Whoever is in the way: a lane's key where the job runs in a lane, and otherwise
    /// `pid N`. The holders, or with no holder the jobs waiting to have it alone.
    pub behind: Vec<String>,
}

/// What one lane's jobs hold and wait for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaneLocks {
    pub holds: Vec<LaneHold>,
    pub waits: Vec<LaneWait>,
}

impl LaneLocks {
    pub fn is_empty(&self) -> bool {
        self.holds.is_empty() && self.waits.is_empty()
    }
}

fn key(path: &str) -> String {
    normalize_path(path, cfg!(windows), FOLD_CASE)
}

/// Finds the lane a job runs in. Lanes are kept by folder, deepest first, so a worktree
/// nested in another checkout wins.
pub struct LaneFinder<'a> {
    by_path: Vec<(String, &'a str)>,
}

impl<'a> LaneFinder<'a> {
    pub fn new(lanes: &'a [LanePlace]) -> LaneFinder<'a> {
        let mut by_path: Vec<(String, &str)> = lanes
            .iter()
            .filter(|l| !l.path.trim().is_empty())
            .map(|l| (key(&l.path), l.lane.as_str()))
            .collect();
        by_path.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.1.cmp(b.1)));
        LaneFinder { by_path }
    }

    /// The lane whose worktree holds `cwd`.
    pub fn lane_of(&self, cwd: &str) -> Option<&'a str> {
        if cwd.trim().is_empty() {
            return None;
        }
        let cwd = key(cwd);
        self.by_path
            .iter()
            .find(|(path, _)| is_within(&cwd, path))
            .map(|(_, lane)| *lane)
    }

    /// How a job is named to a person: its lane, or its process id.
    pub fn name(&self, party: &LockParty) -> String {
        match self.lane_of(&party.cwd) {
            Some(lane) => lane.to_string(),
            None => format!("pid {}", party.pid),
        }
    }
}

/// Who is in the way of `waiter` on `resource`: the holders, or with none on record the
/// other jobs waiting to have it alone.
fn in_the_way(resource: &LockResource, waiter: &LockParty, places: &LaneFinder) -> Vec<String> {
    let mut behind: Vec<String> = resource.holders.iter().map(|h| places.name(h)).collect();
    if behind.is_empty() {
        behind = resource
            .waiters
            .iter()
            .filter(|w| w.pid != waiter.pid && w.mode == LockMode::Alone)
            .map(|w| places.name(w))
            .collect();
    }
    behind.dedup();
    behind
}

/// What each lane's jobs hold and wait for, by lane key. A lane with nothing is left out,
/// and so is a job that runs outside every lane.
pub fn lane_locks(resources: &[LockResource], lanes: &[LanePlace]) -> HashMap<String, LaneLocks> {
    let places = LaneFinder::new(lanes);
    let mut out: HashMap<String, LaneLocks> = HashMap::new();
    for resource in resources {
        for holder in &resource.holders {
            if let Some(lane) = places.lane_of(&holder.cwd) {
                let hold = LaneHold {
                    name: resource.name.clone(),
                    mode: holder.mode,
                };
                let holds = &mut out.entry(lane.to_string()).or_default().holds;
                if !holds.contains(&hold) {
                    holds.push(hold);
                }
            }
        }
        for waiter in &resource.waiters {
            if let Some(lane) = places.lane_of(&waiter.cwd) {
                let wait = LaneWait {
                    name: resource.name.clone(),
                    mode: waiter.mode,
                    behind: in_the_way(resource, waiter, &places),
                };
                let waits = &mut out.entry(lane.to_string()).or_default().waits;
                if !waits.contains(&wait) {
                    waits.push(wait);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(pid: u32, mode: LockMode, cwd: &str) -> LockParty {
        LockParty {
            pid,
            mode,
            command: "build.bat".into(),
            cwd: cwd.into(),
            since: 100,
        }
    }

    fn lanes() -> Vec<LanePlace> {
        [
            ("proj/main", "D:/repos/proj"),
            ("proj/alpha", "D:/repos/proj/.wt/alpha"),
            ("proj/bravo", "D:/repos/proj-bravo"),
            ("other-proj/main", ""),
        ]
        .map(|(lane, path)| LanePlace {
            lane: lane.into(),
            path: path.into(),
        })
        .to_vec()
    }

    #[test]
    fn the_tools_answer_is_read_and_its_age_is_left_out() {
        let json = r#"{"resources":[
            {"name":"machine","limit":2,
             "holders":[{"pid":1,"mode":"share","command":"build.bat -x","cwd":"D:/repos/proj","since":100,"seconds":20}],
             "waiters":[{"pid":2,"mode":"alone","command":"timing.bat","cwd":"D:/repos/proj-bravo","since":110,"seconds":10}]},
            {"name":"ubt","limit":null,"holders":[],"waiters":[]}]}"#;
        let resources = parse_status(json).unwrap();
        assert_eq!(resources.len(), 2);
        assert_eq!(resources[0].limit, Some(2));
        assert_eq!(resources[0].holders[0], {
            let mut p = party(1, LockMode::Share, "D:/repos/proj");
            p.command = "build.bat -x".into();
            p
        });
        assert_eq!(resources[0].waiters[0].mode, LockMode::Alone);
        assert_eq!(resources[1].limit, None);

        // The same machine read a moment later compares equal.
        let later = json.replace("\"seconds\":20", "\"seconds\":23");
        assert_eq!(parse_status(&later).unwrap(), resources);
        assert_eq!(parse_status(r#"{"resources":[]}"#).unwrap(), vec![]);
        assert!(parse_status("not json").is_err());
        assert!(parse_status("{}").is_err());
    }

    #[test]
    fn a_job_belongs_to_the_deepest_lane_that_holds_its_folder() {
        let lanes = lanes();
        let places = LaneFinder::new(&lanes);
        assert_eq!(places.lane_of("D:/repos/proj"), Some("proj/main"));
        assert_eq!(places.lane_of("D:/repos/proj/Source/x"), Some("proj/main"));
        assert_eq!(
            places.lane_of("D:/repos/proj/.wt/alpha/Source"),
            Some("proj/alpha")
        );
        // A sibling whose name only starts the same is another lane.
        assert_eq!(places.lane_of("D:/repos/proj-bravo/"), Some("proj/bravo"));
        assert_eq!(places.lane_of("D:/scratch"), None);
        // A lane with no folder never matches, and neither does a job with none.
        assert_eq!(places.lane_of(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn folders_match_whatever_their_slashes_and_case() {
        let lanes = lanes();
        let places = LaneFinder::new(&lanes);
        assert_eq!(
            places.lane_of(r"d:\Repos\Proj\.wt\Alpha"),
            Some("proj/alpha")
        );
        assert_eq!(
            places.lane_of(r"\\?\D:\repos\proj-bravo"),
            Some("proj/bravo")
        );
    }

    #[test]
    fn each_lane_gets_what_its_jobs_hold_and_wait_for() {
        let resources = vec![
            LockResource {
                name: "machine".into(),
                limit: Some(2),
                holders: vec![
                    party(1, LockMode::Share, "D:/repos/proj/.wt/alpha"),
                    party(9, LockMode::Share, "D:/scratch"),
                ],
                waiters: vec![party(2, LockMode::Alone, "D:/repos/proj-bravo")],
            },
            LockResource {
                name: "ubt".into(),
                limit: None,
                holders: vec![party(1, LockMode::Alone, "D:/repos/proj/.wt/alpha")],
                waiters: vec![party(3, LockMode::Alone, "D:/repos/proj/Source")],
            },
        ];
        let by_lane = lane_locks(&resources, &lanes());
        assert_eq!(by_lane.len(), 3);

        let alpha = &by_lane["proj/alpha"];
        let held: Vec<(&str, LockMode)> = alpha
            .holds
            .iter()
            .map(|h| (h.name.as_str(), h.mode))
            .collect();
        assert_eq!(
            held,
            [("machine", LockMode::Share), ("ubt", LockMode::Alone)]
        );
        assert!(alpha.waits.is_empty());

        // A holder outside every lane is named by its process id.
        let bravo = &by_lane["proj/bravo"];
        assert!(bravo.holds.is_empty());
        assert_eq!(bravo.waits[0].name, "machine");
        assert_eq!(bravo.waits[0].behind, ["proj/alpha", "pid 9"]);

        assert_eq!(by_lane["proj/main"].waits[0].behind, ["proj/alpha"]);
    }

    #[test]
    fn with_no_holder_a_waiter_is_behind_those_waiting_to_be_alone() {
        let resources = vec![LockResource {
            name: "machine".into(),
            limit: None,
            holders: vec![],
            waiters: vec![
                party(2, LockMode::Alone, "D:/repos/proj-bravo"),
                party(3, LockMode::Share, "D:/repos/proj"),
            ],
        }];
        let by_lane = lane_locks(&resources, &lanes());
        assert_eq!(by_lane["proj/main"].waits[0].behind, ["proj/bravo"]);
        // The one waiting to be alone is behind nobody on record.
        assert!(by_lane["proj/bravo"].waits[0].behind.is_empty());
    }

    #[test]
    fn a_world_that_does_not_look_reports_the_tool_missing() {
        let read = futures::executor::block_on(LocksOff.machine_locks());
        assert_eq!(read, Ok(MachineLocks::NotInstalled));
        assert!(MachineLocks::NotInstalled.resources().is_empty());
    }
}
