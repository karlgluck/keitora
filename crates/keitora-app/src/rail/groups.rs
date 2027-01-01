//! The rail's per-project data model (`src/lib/railGroups.ts`): one `GroupModel` per
//! registered project, each with its lanes and a collapsed-header summary.
//!
//! Two strings identify a project and they can differ: the registry key
//! (`ProjectSummary::name`, `ProjectOverview::key`) and the resolved `[project].name`
//! (`ProjectSummary::resolved_name`). Overview entries are matched by key; everything in
//! the session and daemon namespace (activity, live counts, the active project) by
//! resolved name.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::board::lane_state::{block_state_cls, DotState};
use keitora_surfaces::format::parse_utc;
use keitora_surfaces::types::{
    AttentionKind, CliKind, ProjectOverview, ProjectSummary, SessionState, TaskRef,
    WorktreeActivity, WorktreeInfo, WorktreeSession, WorktreeStatus,
};

use keitora_surfaces::hosts::is_host_key;
use keitora_surfaces::keys::activity_key;
use keitora_surfaces::machine_locks::{lane_locks, LaneLocks, LanePlace, LockResource};

use crate::rail::workflow_roles::{lane_workflows, LaneWorkflow};
use crate::rail::worktree_order::{is_hidden, sort_worktrees, RailViewPrefs};

/// One worktree lane.
#[derive(Clone, Debug, PartialEq)]
pub struct LaneModel {
    pub name: String,
    pub path: String,
    pub cli: CliKind,
    pub status: WorktreeStatus,
    /// The user terminated the session (only ever set on an available worktree).
    pub terminated: bool,
    /// In the project's dispatch pool: it may receive dispatched tasks.
    pub dispatch: bool,
    pub session_state: Option<SessionState>,
    /// Active group: from attention. Other groups: `Waiting` iff the session is waiting.
    pub attn: Option<AttentionKind>,
    /// The worktree's active task.
    pub task: Option<TaskRef>,
    /// Only for available worktrees.
    pub activity: Option<WorktreeActivity>,
    /// The session's last hook event; `None` without one.
    pub last_heartbeat: Option<String>,
    pub building: bool,
    pub working: bool,
    pub block_state: DotState,
    /// The session's state could not be confirmed against a fresh rex snapshot.
    pub stale: bool,
    /// The worktree's emoji; always `None` while emoji are off.
    pub emoji: Option<String>,
    /// What the lane's jobs hold of the machine's named locks, and wait for.
    pub locks: LaneLocks,
    /// The lane's role in the staged agent workflow, and its open-questions badge.
    pub workflow: Option<LaneWorkflow>,
}

/// A group's collapsed-header summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryStats {
    /// Daemon sessions for the project (not derived from lanes).
    pub live: u32,
    pub waiting: u32,
    /// Lanes doing work that is not a build.
    pub busy: u32,
    pub building: u32,
    /// Block state of each available lane in lane order, cut to `max_dots`.
    pub dots: Vec<DotState>,
    /// Index into `dots` of the selected lane; active group only.
    pub focused_dot: Option<usize>,
    /// Available lanes left out of `dots` (the "+N").
    pub overflow: usize,
    /// The latest `last_heartbeat` across the lanes.
    pub last_activity: Option<String>,
    /// Some lane is working right now: a busy session, background work, or a build.
    pub active: bool,
}

/// One project group.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupModel {
    pub key: String,
    pub resolved_name: String,
    /// The project's summary as `list_projects` returned it (`name` is the key).
    pub summary: ProjectSummary,
    pub is_active: bool,
    /// Built from the overview, which has not loaded yet.
    pub loading: bool,
    /// The lanes the rail shows, sorted; the ones the emoji filter hides are left out.
    pub lanes: Vec<LaneModel>,
    /// Every lane's name in sort order, hidden ones included: what a drag reorders.
    pub order: Vec<String>,
    /// Lanes left out by the emoji filter.
    pub hidden_lanes: usize,
    /// Lanes show their emoji and offer to set one.
    pub emoji_on: bool,
    /// Over every lane, hidden ones included, so a hidden lane still raises its flag.
    pub summary_stats: SummaryStats,
}

/// Everything `build_groups` reads.
#[derive(Clone, Debug, Default)]
pub struct BuildGroupsInput {
    /// Every registered project in display order.
    pub projects: Vec<ProjectSummary>,
    pub active_resolved_name: Option<String>,
    /// The active project's registry key; only this entry renders the live lanes.
    pub active_key: Option<String>,
    /// The active project's rich sources below belong to it.
    pub active_ready: bool,
    pub active_worktrees: Vec<WorktreeInfo>,
    /// The active project's sessions, keyed by worktree.
    pub sessions: HashMap<String, WorktreeSession>,
    pub attention: HashMap<String, AttentionKind>,
    pub active_task_by_worktree: HashMap<String, TaskRef>,
    pub overview: Option<Vec<ProjectOverview>>,
    /// Keyed by `activity_key(resolved_name, worktree)`.
    pub activity: HashMap<String, WorktreeActivity>,
    /// Daemon session count per resolved name.
    pub live_counts: HashMap<String, u32>,
    /// The active project's selected worktree.
    pub selected: Option<String>,
    pub max_dots: usize,
    /// How lanes are sorted and filtered; the default is registry order, no emoji.
    pub view: RailViewPrefs,
    /// Dropped worktree orders by registry key, not yet reported by the project list.
    pub worktree_orders: HashMap<String, Vec<String>>,
    /// The machine's named locks that are held or waited for.
    pub locks: Vec<LockResource>,
}

/// One lane's model. `attention` applies only to an available worktree.
pub fn build_lane(
    w: &WorktreeInfo,
    resolved_name: &str,
    session: Option<&WorktreeSession>,
    attention: Option<AttentionKind>,
    task: Option<TaskRef>,
    activity_map: &HashMap<String, WorktreeActivity>,
) -> LaneModel {
    let ok = w.status == WorktreeStatus::Available;
    let activity = if ok {
        activity_map
            .get(&activity_key(resolved_name, &w.name))
            .cloned()
    } else {
        None
    };
    let building = activity
        .as_ref()
        .and_then(|a| a.build.as_ref())
        .is_some_and(|b| b.state == keitora_surfaces::types::BuildState::Running);
    let attn = if ok { attention } else { None };
    let terminated = ok && w.terminated;
    LaneModel {
        name: w.name.clone(),
        path: w.path.clone(),
        cli: w.cli,
        status: w.status,
        terminated,
        dispatch: w.dispatch,
        session_state: session.map(|s| s.state),
        attn,
        task,
        working: activity.as_ref().is_some_and(|a| a.working),
        last_heartbeat: session
            .map(|s| s.last_heartbeat.clone())
            .filter(|h| !h.is_empty()),
        building,
        block_state: block_state_cls(attn, session, ok, building, terminated),
        stale: session.is_some_and(|s| s.stale),
        activity,
        emoji: None,
        locks: LaneLocks::default(),
        workflow: None,
    }
}

/// The collapsed-header summary of a group's lanes. `focused` names the selected lane
/// (`None` outside the active group). When the dots overflow `max_dots` and the focused
/// lane would be cut, it takes the last visible slot so it stays visible.
pub fn summarize(
    lanes: &[LaneModel],
    live: u32,
    focused: Option<&str>,
    max_dots: usize,
) -> SummaryStats {
    let available: Vec<&LaneModel> = lanes
        .iter()
        .filter(|l| l.status == WorktreeStatus::Available)
        .collect();
    let all: Vec<DotState> = available.iter().map(|l| l.block_state).collect();
    let focus_idx = focused.and_then(|f| available.iter().position(|l| l.name == f));
    let max = max_dots;

    let mut dots = all.clone();
    let mut focused_dot = focus_idx;
    if all.len() > max {
        dots.truncate(max);
        if let Some(fi) = focus_idx.filter(|fi| *fi >= max) {
            if max > 0 {
                dots[max - 1] = all[fi];
                focused_dot = Some(max - 1);
            } else {
                focused_dot = None;
            }
        }
    }

    // Compared as times: heartbeats may come zoneless (SQLite) or as zoned ISO strings.
    let mut last_activity: Option<String> = None;
    let mut latest = i64::MIN;
    for l in lanes {
        if let Some(t) = parse_utc(l.last_heartbeat.as_deref()) {
            if t > latest {
                latest = t;
                last_activity = l.last_heartbeat.clone();
            }
        }
    }

    let count = |f: &dyn Fn(&LaneModel) -> bool| lanes.iter().filter(|l| f(l)).count() as u32;
    SummaryStats {
        live,
        waiting: count(&|l| l.block_state == DotState::Waiting),
        busy: count(&|l| l.working && !l.building),
        building: count(&|l| l.building),
        overflow: all.len() - dots.len(),
        dots,
        focused_dot,
        last_activity,
        active: lanes
            .iter()
            .any(|l| l.working || l.building || l.session_state == Some(SessionState::Busy)),
    }
}

/// The registry key of the active project, given its resolved name. Among several
/// entries resolving to that name, the one the registry marks active wins; with no match
/// the resolved name stands in for the key.
pub fn active_registry_key(
    projects: &[ProjectSummary],
    resolved_name: Option<&str>,
) -> Option<String> {
    let resolved_name = resolved_name?;
    let named: Vec<&ProjectSummary> = projects
        .iter()
        .filter(|p| p.resolved_name == resolved_name)
        .collect();
    let pick = named.iter().find(|p| p.active).or(named.first());
    Some(pick.map_or_else(|| resolved_name.to_string(), |p| p.name.clone()))
}

/// One `GroupModel` per project, in `projects` order.
pub fn build_groups(i: &BuildGroupsInput) -> Vec<GroupModel> {
    let mut groups = build_groups_without_locks(i);
    set_lane_locks(&mut groups, &i.locks);
    set_lane_workflows(&mut groups, i);
    groups
}

/// Gives each lane its workflow role chip and questions badge. The concierge's total is
/// over every project's activity, so a coordinator in a collapsed or hidden group still
/// counts.
fn set_lane_workflows(groups: &mut [GroupModel], i: &BuildGroupsInput) {
    if !i.activity.values().any(|a| a.role.is_some()) {
        return;
    }
    // `get`, not `remove`: two registry keys can resolve to one project, and each twin's
    // group shows the same lanes' roles.
    let by_key = lane_workflows(&i.activity, &i.projects);
    for g in groups.iter_mut() {
        for l in &mut g.lanes {
            if l.status == WorktreeStatus::Available {
                l.workflow = by_key
                    .get(&activity_key(&g.resolved_name, &l.name))
                    .cloned();
            }
        }
    }
}

/// A lane's key among every project's lanes.
pub fn lane_key(group: &str, lane: &str) -> String {
    format!("{group}/{lane}")
}

/// Gives each lane what its jobs hold and wait for. A job is tied to a lane by its folder,
/// across every project here, so a lane can name the lane it waits behind. Another
/// machine's lanes take no part: their folders are not on this machine.
fn set_lane_locks(groups: &mut [GroupModel], locks: &[LockResource]) {
    if locks.is_empty() {
        return;
    }
    let places: Vec<LanePlace> = groups
        .iter()
        .filter(|g| !is_host_key(&g.key))
        .flat_map(|g| {
            g.lanes.iter().map(|l| LanePlace {
                lane: lane_key(&g.key, &l.name),
                path: l.path.clone(),
            })
        })
        .collect();
    let mut by_lane = lane_locks(locks, &places);
    for g in groups.iter_mut() {
        for l in &mut g.lanes {
            if let Some(found) = by_lane.remove(&lane_key(&g.key, &l.name)) {
                l.locks = found;
            }
        }
    }
}

fn build_groups_without_locks(i: &BuildGroupsInput) -> Vec<GroupModel> {
    let view = i.view.effective();
    i.projects
        .iter()
        .map(|p| {
            let key = &p.name;
            let resolved_name = &p.resolved_name;
            let is_active = i.active_resolved_name.as_deref() == Some(resolved_name.as_str());
            // The active group renders from the rich active-only sources once they belong
            // to it (and to this registry key); until then it falls back to the overview.
            let rich = is_active && i.active_ready && i.active_key.as_deref() == Some(key.as_str());

            let lanes: Vec<LaneModel> = if rich {
                i.active_worktrees
                    .iter()
                    .map(|w| {
                        build_lane(
                            w,
                            resolved_name,
                            i.sessions.get(&w.name),
                            i.attention.get(&w.name).copied(),
                            i.active_task_by_worktree.get(&w.name).cloned(),
                            &i.activity,
                        )
                    })
                    .collect()
            } else {
                let entry = i
                    .overview
                    .as_ref()
                    .and_then(|o| o.iter().find(|o| &o.key == key));
                match entry {
                    None => Vec::new(),
                    Some(entry) => entry
                        .worktrees
                        .iter()
                        .map(|w| {
                            let session =
                                entry.sessions.iter().rev().find(|s| s.worktree == w.name);
                            let task = entry
                                .active_tasks
                                .iter()
                                .rev()
                                .find(|t| t.worktree == w.name)
                                .map(|t| TaskRef {
                                    id: t.id,
                                    title: t.title.clone(),
                                });
                            let attn = session
                                .is_some_and(|s| s.state == SessionState::Waiting)
                                .then_some(AttentionKind::Waiting);
                            build_lane(w, resolved_name, session, attn, task, &i.activity)
                        })
                        .collect(),
                }
            };
            let emoji_of = |name: &str| {
                view.emoji
                    .then(|| p.worktree_emoji.get(name).cloned())
                    .flatten()
            };
            let order = i.worktree_orders.get(key).unwrap_or(&p.worktree_order);
            let sorted: Vec<LaneModel> = sort_worktrees(
                &lanes,
                view.worktree_sort,
                order,
                |l| l.name.as_str(),
                emoji_of,
            )
            .into_iter()
            .map(|mut l| {
                l.emoji = emoji_of(&l.name);
                l
            })
            .collect();
            let live = i.live_counts.get(resolved_name).copied().unwrap_or(0);
            let focused = if rich { i.selected.as_deref() } else { None };
            let summary_stats = summarize(&sorted, live, focused, i.max_dots);
            let order: Vec<String> = sorted.iter().map(|l| l.name.clone()).collect();
            let shown: Vec<LaneModel> = sorted
                .into_iter()
                .filter(|l| !is_hidden(l.emoji.as_deref(), &view.hidden_emoji))
                .collect();
            GroupModel {
                key: key.clone(),
                resolved_name: resolved_name.clone(),
                summary: p.clone(),
                is_active,
                loading: !rich && i.overview.is_none(),
                summary_stats,
                hidden_lanes: order.len() - shown.len(),
                order,
                emoji_on: view.emoji,
                lanes: shown,
            }
        })
        .collect()
}

/// The result of `share_groups`.
#[derive(Clone, Debug)]
pub struct SharedGroups {
    /// The next groups; an unchanged one is the previous `Arc` itself.
    pub groups: Vec<Arc<GroupModel>>,
    /// Keys of the groups that are new or changed (their views need a re-render).
    pub changed: HashSet<String>,
}

/// `next` with every group equal to its counterpart (by key) in `prev` replaced by the
/// previous `Arc`, plus the changed-group set. Equality is structural (`PartialEq`), which
/// is the TS `sameData`: only the changed groups' views are notified.
pub fn share_groups(prev: Option<&[Arc<GroupModel>]>, next: Vec<GroupModel>) -> SharedGroups {
    let Some(prev) = prev else {
        return SharedGroups {
            changed: next.iter().map(|g| g.key.clone()).collect(),
            groups: next.into_iter().map(Arc::new).collect(),
        };
    };
    let prev_by_key: HashMap<&str, &Arc<GroupModel>> =
        prev.iter().map(|g| (g.key.as_str(), g)).collect();
    let mut changed = HashSet::new();
    let groups: Vec<Arc<GroupModel>> = next
        .into_iter()
        .map(|g| match prev_by_key.get(g.key.as_str()) {
            Some(p) if ***p == g => Arc::clone(p),
            _ => {
                changed.insert(g.key.clone());
                Arc::new(g)
            }
        })
        .collect();
    SharedGroups { groups, changed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rail::worktree_order::WorktreeSort;
    use keitora_surfaces::types::{ActiveTask, BuildProgress, BuildState};

    // ── Fixtures ────────────────────────────────────────────────────────────────
    // Every project's registry key differs from its resolved name, so any join done on
    // the wrong string shows up as a missing lane or count.

    fn summary(key: &str, resolved: &str) -> ProjectSummary {
        ProjectSummary {
            name: key.into(),
            resolved_name: resolved.into(),
            root: format!("/p/{key}"),
            active: false,
            db_path: format!("/p/{key}/tasks.db"),
            worktrees: Vec::new(),
            backend: "sqlite".into(),
            worktree_order: Vec::new(),
            worktree_emoji: Default::default(),
            host: None,
        }
    }

    fn wt(name: &str) -> WorktreeInfo {
        WorktreeInfo {
            name: name.into(),
            path: format!("/w/{name}"),
            status: WorktreeStatus::Available,
            cli: CliKind::Claude,
            terminated: false,
            dispatch: true,
        }
    }

    fn wt_status(name: &str, status: WorktreeStatus) -> WorktreeInfo {
        WorktreeInfo { status, ..wt(name) }
    }

    fn wt_terminated(name: &str, status: WorktreeStatus) -> WorktreeInfo {
        WorktreeInfo {
            status,
            terminated: true,
            ..wt(name)
        }
    }

    fn session(project: &str, worktree: &str, state: SessionState) -> WorktreeSession {
        WorktreeSession::new(project, worktree, state)
    }

    fn running() -> BuildProgress {
        BuildProgress {
            adapter: "ubt".into(),
            label: "Build".into(),
            done: 1,
            total: 2,
            phase: None,
            state: BuildState::Running,
            started_at: 0,
            eta_secs: None,
            percent: 50,
            message: None,
        }
    }

    #[derive(Default)]
    struct Act {
        working: bool,
        building: bool,
    }

    fn activity(project: &str, worktree: &str, o: Act) -> (String, WorktreeActivity) {
        (
            activity_key(project, worktree),
            WorktreeActivity {
                build: o.building.then(running),
                working: o.working,
                ..WorktreeActivity::new(project, worktree)
            },
        )
    }

    fn acts<const N: usize>(
        rows: [(String, WorktreeActivity); N],
    ) -> HashMap<String, WorktreeActivity> {
        rows.into_iter().collect()
    }

    fn alpha() -> ProjectSummary {
        summary("alpha", "alpha-res")
    }
    fn beta() -> ProjectSummary {
        summary("beta", "beta-res")
    }

    fn task(worktree: &str, id: i64, title: &str) -> ActiveTask {
        ActiveTask {
            worktree: worktree.into(),
            id,
            title: title.into(),
        }
    }

    fn beta_overview() -> ProjectOverview {
        ProjectOverview {
            key: "beta".into(),
            resolved_name: "beta-res".into(),
            worktrees: vec![wt("b1"), wt("b2"), wt_status("b3", WorktreeStatus::Missing)],
            sessions: vec![
                session("beta-res", "b1", SessionState::Waiting),
                session("beta-res", "b2", SessionState::Busy),
            ],
            active_tasks: vec![
                task("b2", 12, "Beta work"),
                task("gone", 13, "Unconfigured worktree"),
            ],
        }
    }

    fn alpha_overview() -> ProjectOverview {
        ProjectOverview {
            key: "alpha".into(),
            resolved_name: "alpha-res".into(),
            worktrees: vec![wt("ov-only")],
            sessions: Vec::new(),
            active_tasks: vec![task("ov-only", 99, "Stale overview task")],
        }
    }

    fn tref(id: i64, title: &str) -> TaskRef {
        TaskRef {
            id,
            title: title.into(),
        }
    }

    fn input() -> BuildGroupsInput {
        BuildGroupsInput {
            projects: vec![alpha(), beta()],
            active_resolved_name: Some("alpha-res".into()),
            active_key: Some("alpha".into()),
            active_ready: true,
            active_worktrees: vec![wt("a1"), wt("a2")],
            sessions: [(
                "a1".to_string(),
                session("alpha-res", "a1", SessionState::Idle),
            )]
            .into(),
            attention: HashMap::new(),
            active_task_by_worktree: [("a1".to_string(), tref(7, "Fix it"))].into(),
            overview: Some(vec![alpha_overview(), beta_overview()]),
            activity: HashMap::new(),
            live_counts: HashMap::new(),
            selected: None,
            max_dots: 8,
            view: RailViewPrefs::default(),
            worktree_orders: HashMap::new(),
            locks: Vec::new(),
        }
    }

    fn names(g: &GroupModel) -> Vec<&str> {
        g.lanes.iter().map(|l| l.name.as_str()).collect()
    }

    fn many(n: usize) -> Vec<WorktreeInfo> {
        (0..n).map(|i| wt(&format!("a{i}"))).collect()
    }

    // ── activeRegistryKey ───────────────────────────────────────────────────────

    #[test]
    fn active_key_prefers_the_registrys_active_entry_among_same_named() {
        let twin = summary("alpha-twin", "alpha-res");
        let active = ProjectSummary {
            active: true,
            ..summary("alpha", "alpha-res")
        };
        assert_eq!(
            active_registry_key(&[twin, active], Some("alpha-res")).as_deref(),
            Some("alpha")
        );
    }

    #[test]
    fn active_key_falls_back_to_the_first_match_then_the_resolved_name() {
        assert_eq!(
            active_registry_key(&[alpha(), beta()], Some("beta-res")).as_deref(),
            Some("beta")
        );
        assert_eq!(
            active_registry_key(&[alpha()], Some("unknown")).as_deref(),
            Some("unknown")
        );
        assert_eq!(active_registry_key(&[alpha()], None), None);
    }

    // ── buildGroups ─────────────────────────────────────────────────────────────

    #[test]
    fn lanes_carry_their_workflow_role_and_the_concierge_counts_every_coordinator() {
        use keitora_surfaces::types::{QuestionBatch, WorkflowRole};
        let batch = |id: &str, blocking| QuestionBatch {
            id: id.into(),
            coordinator: None,
            blocking,
            waits: None,
            deadline: None,
            deadline_at: None,
        };
        let role = |key: (String, WorktreeActivity), r: WorkflowRole, q: Vec<QuestionBatch>| {
            let (k, mut a) = key;
            a.role = Some(r);
            a.questions = q;
            (k, a)
        };
        let g = build_groups(&BuildGroupsInput {
            activity: acts([
                role(
                    activity("alpha-res", "a1", Act::default()),
                    WorkflowRole::Coordinator,
                    vec![batch("a1-1", true)],
                ),
                role(
                    activity("alpha-res", "a2", Act::default()),
                    WorkflowRole::Lane {
                        coordinator_project: "alpha-res".into(),
                        coordinator_worktree: "a1".into(),
                        lane: "core".into(),
                        stage: None,
                        status: None,
                    },
                    vec![],
                ),
                role(
                    activity("beta-res", "b1", Act::default()),
                    WorkflowRole::Concierge,
                    vec![batch("c-1", false)],
                ),
                // A missing worktree's role never reaches a lane.
                role(
                    activity("beta-res", "b3", Act::default()),
                    WorkflowRole::Coordinator,
                    vec![batch("b3-1", false)],
                ),
            ]),
            ..input()
        });
        let lane = |g: &GroupModel, n: &str| g.lanes.iter().find(|l| l.name == n).unwrap().clone();
        let a1 = lane(&g[0], "a1").workflow.unwrap();
        assert_eq!(a1.chip, "coordinator");
        let q = a1.questions.unwrap();
        assert_eq!((q.open, q.blocking), (1, 1));
        assert_eq!(
            q.target,
            Some(("beta".into(), "b1".into())),
            "by registry key"
        );
        assert_eq!(lane(&g[0], "a2").workflow.unwrap().chip, "lane of a1");
        let b1 = lane(&g[1], "b1").workflow.unwrap();
        let total = b1.questions.unwrap();
        assert_eq!(
            (total.open, total.blocking),
            (3, 1),
            "the concierge's own, a1's, and the missing b3's batch: every coordinator counts"
        );
        assert!(lane(&g[1], "b3").workflow.is_none());
        assert!(lane(&g[1], "b2").workflow.is_none());
        // No role anywhere: nothing is set.
        assert!(build_groups(&input())
            .iter()
            .flat_map(|g| &g.lanes)
            .all(|l| l.workflow.is_none()));
    }

    #[test]
    fn both_twin_groups_show_a_lanes_workflow_role() {
        use keitora_surfaces::types::WorkflowRole;
        let twin = summary("alpha-twin", "alpha-res");
        let twin_overview = ProjectOverview {
            key: "alpha-twin".into(),
            resolved_name: "alpha-res".into(),
            worktrees: vec![wt("a1")],
            sessions: Vec::new(),
            active_tasks: Vec::new(),
        };
        let (k, mut a) = activity("alpha-res", "a1", Act::default());
        a.role = Some(WorkflowRole::Coordinator);
        let g = build_groups(&BuildGroupsInput {
            projects: vec![alpha(), twin],
            overview: Some(vec![alpha_overview(), twin_overview]),
            activity: acts([(k, a)]),
            ..input()
        });
        for group in &g[..2] {
            let a1 = group.lanes.iter().find(|l| l.name == "a1").unwrap();
            assert_eq!(
                a1.workflow.as_ref().map(|w| w.chip.as_str()),
                Some("coordinator"),
                "group {}",
                group.key
            );
        }
    }

    #[test]
    fn live_lanes_only_for_the_active_registry_key_when_two_resolve_alike() {
        let twin = summary("alpha-twin", "alpha-res");
        let twin_overview = ProjectOverview {
            key: "alpha-twin".into(),
            resolved_name: "alpha-res".into(),
            worktrees: vec![wt("t1")],
            sessions: Vec::new(),
            active_tasks: Vec::new(),
        };
        let g = build_groups(&BuildGroupsInput {
            projects: vec![alpha(), twin],
            overview: Some(vec![alpha_overview(), twin_overview]),
            ..input()
        });
        assert_eq!(names(&g[0]), ["a1", "a2"]);
        assert_eq!(names(&g[1]), ["t1"]);
    }

    #[test]
    fn carries_each_lanes_heartbeat_and_the_groups_latest() {
        let hb = |w: &str, t: &str| WorktreeSession {
            last_heartbeat: t.into(),
            ..session("beta-res", w, SessionState::Idle)
        };
        let overview = vec![
            alpha_overview(),
            ProjectOverview {
                sessions: vec![
                    hb("b1", "2026-10-16 09:00:00"),
                    hb("b2", "2026-10-16 11:00:00"),
                ],
                ..beta_overview()
            },
        ];
        let g = build_groups(&BuildGroupsInput {
            overview: Some(overview),
            ..input()
        });
        let (a, b) = (&g[0], &g[1]);
        let beats: Vec<_> = b
            .lanes
            .iter()
            .map(|l| l.last_heartbeat.as_deref())
            .collect();
        assert_eq!(
            beats,
            [
                Some("2026-10-16 09:00:00"),
                Some("2026-10-16 11:00:00"),
                None
            ]
        );
        assert_eq!(
            b.summary_stats.last_activity.as_deref(),
            Some("2026-10-16 11:00:00")
        );
        // Mixed formats compare as times, not strings.
        let mixed = vec![
            alpha_overview(),
            ProjectOverview {
                sessions: vec![
                    hb("b1", "2026-10-16T09:00:00Z"),
                    hb("b2", "2026-10-16 12:00:00"),
                ],
                ..beta_overview()
            },
        ];
        let g2 = build_groups(&BuildGroupsInput {
            overview: Some(mixed),
            ..input()
        });
        assert_eq!(
            g2[1].summary_stats.last_activity.as_deref(),
            Some("2026-10-16 12:00:00")
        );
        assert!(!b.summary_stats.active);
        // A busy session counts as working right now.
        assert!(build_groups(&input())[1].summary_stats.active);
        // An empty heartbeat (the fixture default) counts as none.
        assert_eq!(a.lanes[0].last_heartbeat, None);
        assert_eq!(a.summary_stats.last_activity, None);
    }

    #[test]
    fn keeps_project_order_and_reports_key_and_resolved_name_separately() {
        let g = build_groups(&BuildGroupsInput {
            projects: vec![beta(), alpha()],
            ..input()
        });
        let keys: Vec<_> = g.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, ["beta", "alpha"]);
        let res: Vec<_> = g.iter().map(|g| g.resolved_name.as_str()).collect();
        assert_eq!(res, ["beta-res", "alpha-res"]);
        assert_eq!(g[0].summary, beta());
    }

    #[test]
    fn marks_the_active_group_by_resolved_name() {
        let g = build_groups(&input());
        assert!(g[0].is_active);
        assert!(!g[1].is_active);
        // A key that happens to equal the active resolved name is not a match.
        let g2 = build_groups(&BuildGroupsInput {
            active_resolved_name: Some("alpha".into()),
            ..input()
        });
        assert!(!g2[0].is_active);
    }

    #[test]
    fn builds_the_active_group_from_the_rich_sources() {
        let g = build_groups(&BuildGroupsInput {
            attention: [("a2".to_string(), AttentionKind::Waiting)].into(),
            ..input()
        });
        let a = &g[0];
        assert!(!a.loading);
        assert_eq!(names(a), ["a1", "a2"]);
        assert_eq!(a.lanes[0].session_state, Some(SessionState::Idle));
        assert_eq!(a.lanes[0].task, Some(tref(7, "Fix it")));
        assert_eq!(a.lanes[1].attn, Some(AttentionKind::Waiting));
        assert_eq!(a.lanes[1].block_state, DotState::Waiting);
    }

    #[test]
    fn marks_a_lane_stale_only_when_its_session_is() {
        let g = build_groups(&BuildGroupsInput {
            sessions: [
                (
                    "a1".to_string(),
                    WorktreeSession {
                        stale: true,
                        ..session("alpha-res", "a1", SessionState::Busy)
                    },
                ),
                (
                    "a2".to_string(),
                    session("alpha-res", "a2", SessionState::Idle),
                ),
            ]
            .into(),
            ..input()
        });
        let stale: Vec<_> = g[0].lanes.iter().map(|l| l.stale).collect();
        assert_eq!(stale, [true, false]);
        assert_eq!(g[0].lanes[0].block_state, DotState::Busy);
    }

    #[test]
    fn carries_a_finished_attention_without_turning_it_orange() {
        let g = build_groups(&BuildGroupsInput {
            attention: [("a1".to_string(), AttentionKind::Finished)].into(),
            ..input()
        });
        assert_eq!(g[0].lanes[0].attn, Some(AttentionKind::Finished));
        assert_eq!(g[0].lanes[0].block_state, DotState::Idle);
    }

    #[test]
    fn builds_a_non_active_group_from_its_overview_entry_by_key() {
        let b = &build_groups(&input())[1];
        assert!(!b.loading);
        assert_eq!(names(b), ["b1", "b2", "b3"]);
        let states: Vec<_> = b.lanes.iter().map(|l| l.session_state).collect();
        assert_eq!(
            states,
            [Some(SessionState::Waiting), Some(SessionState::Busy), None]
        );
    }

    #[test]
    fn shows_a_non_active_groups_tasks_from_its_overview_entry() {
        let g = build_groups(&input());
        let tasks: Vec<_> = g[1].lanes.iter().map(|l| l.task.clone()).collect();
        assert_eq!(tasks, [None, Some(tref(12, "Beta work")), None]);
        let tasks: Vec<_> = g[0].lanes.iter().map(|l| l.task.clone()).collect();
        assert_eq!(tasks, [Some(tref(7, "Fix it")), None]);
    }

    #[test]
    fn surfaces_only_a_waiting_session_as_attention_in_a_non_active_group() {
        let b = &build_groups(&input())[1];
        assert_eq!(b.lanes[0].attn, Some(AttentionKind::Waiting));
        assert_eq!(b.lanes[0].block_state, DotState::Waiting);
        assert_eq!(b.lanes[1].attn, None);
        assert_eq!(b.lanes[1].block_state, DotState::Busy);
        // An unavailable worktree never carries attention.
        let g = build_groups(&BuildGroupsInput {
            overview: Some(vec![ProjectOverview {
                worktrees: vec![wt_status("b1", WorktreeStatus::Missing)],
                sessions: vec![session("beta-res", "b1", SessionState::Waiting)],
                ..beta_overview()
            }]),
            ..input()
        });
        assert_eq!(g[1].lanes[0].attn, None);
    }

    #[test]
    fn falls_back_to_the_overview_until_the_rich_sources_are_ready() {
        let g = build_groups(&BuildGroupsInput {
            active_ready: false,
            ..input()
        });
        assert!(g[0].is_active);
        assert_eq!(names(&g[0]), ["ov-only"]);
        assert_eq!(g[0].summary_stats.focused_dot, None);
    }

    #[test]
    fn flags_loading_while_the_overview_has_not_arrived() {
        let g = build_groups(&BuildGroupsInput {
            overview: None,
            ..input()
        });
        assert!(!g[0].loading);
        assert!(g[1].loading);
        assert!(g[1].lanes.is_empty());
        let g2 = build_groups(&BuildGroupsInput {
            overview: None,
            active_ready: false,
            ..input()
        });
        assert!(g2[0].loading);
        assert!(g2[0].lanes.is_empty());
    }

    #[test]
    fn gives_a_project_missing_from_the_overview_no_lanes_not_loading() {
        let g = build_groups(&BuildGroupsInput {
            overview: Some(vec![alpha_overview()]),
            ..input()
        });
        assert!(!g[1].loading);
        assert!(g[1].lanes.is_empty());
        assert!(g[1].summary_stats.dots.is_empty());
    }

    #[test]
    fn joins_activity_by_resolved_name_only_for_available_worktrees() {
        let g = build_groups(&BuildGroupsInput {
            activity: acts([
                activity(
                    "beta-res",
                    "b1",
                    Act {
                        building: true,
                        ..Act::default()
                    },
                ),
                activity(
                    "beta-res",
                    "b2",
                    Act {
                        working: true,
                        ..Act::default()
                    },
                ),
                activity(
                    "beta-res",
                    "b3",
                    Act {
                        working: true,
                        ..Act::default()
                    },
                ),
                // Keyed by registry key: must not be picked up.
                activity(
                    "beta",
                    "b1",
                    Act {
                        working: true,
                        ..Act::default()
                    },
                ),
            ]),
            ..input()
        });
        let b = &g[1];
        assert!(b.lanes[0].building);
        assert!(!b.lanes[0].working);
        assert_eq!(b.lanes[0].block_state, DotState::Waiting); // waiting wins over a build
        assert!(b.lanes[1].working);
        assert_eq!(b.lanes[2].activity, None); // missing worktree
        assert!(!b.lanes[2].working);
    }

    #[test]
    fn tints_a_building_lane_working_in_the_active_group() {
        let g = build_groups(&BuildGroupsInput {
            activity: acts([activity(
                "alpha-res",
                "a1",
                Act {
                    building: true,
                    ..Act::default()
                },
            )]),
            ..input()
        });
        assert!(g[0].lanes[0].building);
        assert_eq!(g[0].lanes[0].block_state, DotState::Working);
    }

    #[test]
    fn marks_terminated_only_on_available_worktrees() {
        let g = build_groups(&BuildGroupsInput {
            active_worktrees: vec![
                wt_terminated("a1", WorktreeStatus::Available),
                wt_terminated("a2", WorktreeStatus::NotGit),
            ],
            ..input()
        });
        assert!(g[0].lanes[0].terminated);
        assert_eq!(g[0].lanes[0].block_state, DotState::Terminated);
        assert!(!g[0].lanes[1].terminated);
        assert_eq!(g[0].lanes[1].block_state, DotState::Offline);
    }

    #[test]
    fn counts_waiting_busy_building_and_takes_live_by_resolved_name() {
        let g = build_groups(&BuildGroupsInput {
            overview: Some(vec![ProjectOverview {
                worktrees: vec![wt("b1"), wt("b2"), wt("b3"), wt("b4")],
                sessions: vec![
                    session("beta-res", "b1", SessionState::Waiting),
                    session("beta-res", "b4", SessionState::Waiting),
                ],
                ..beta_overview()
            }]),
            activity: acts([
                activity(
                    "beta-res",
                    "b2",
                    Act {
                        working: true,
                        ..Act::default()
                    },
                ),
                activity(
                    "beta-res",
                    "b3",
                    Act {
                        working: true,
                        building: true,
                    },
                ),
            ]),
            live_counts: [("beta-res".to_string(), 3), ("beta".to_string(), 99)].into(),
            ..input()
        });
        let s = &g[1].summary_stats;
        assert_eq!(s.waiting, 2);
        assert_eq!(s.busy, 1); // working but not building
        assert_eq!(s.building, 1);
        assert_eq!(s.live, 3);
    }

    #[test]
    fn reports_zero_live_sessions_when_the_project_has_none() {
        assert_eq!(build_groups(&input())[0].summary_stats.live, 0);
    }

    #[test]
    fn lists_dots_for_available_lanes_only_in_lane_order() {
        let b = &build_groups(&input())[1];
        assert_eq!(b.summary_stats.dots, [DotState::Waiting, DotState::Busy]);
        assert_eq!(b.summary_stats.overflow, 0);
    }

    #[test]
    fn marks_the_selected_lanes_dot_in_the_active_group_only() {
        let g = build_groups(&BuildGroupsInput {
            selected: Some("a2".into()),
            ..input()
        });
        assert_eq!(g[0].summary_stats.focused_dot, Some(1));
        assert_eq!(g[1].summary_stats.focused_dot, None);
        let g2 = build_groups(&BuildGroupsInput {
            selected: Some("nope".into()),
            ..input()
        });
        assert_eq!(g2[0].summary_stats.focused_dot, None);
    }

    #[test]
    fn indexes_the_focused_dot_among_available_lanes() {
        let g = build_groups(&BuildGroupsInput {
            active_worktrees: vec![wt_status("a0", WorktreeStatus::Missing), wt("a1"), wt("a2")],
            selected: Some("a2".into()),
            ..input()
        });
        assert_eq!(g[0].summary_stats.dots.len(), 2);
        assert_eq!(g[0].summary_stats.focused_dot, Some(1));
    }

    #[test]
    fn caps_dots_at_max_dots_and_reports_the_rest_as_overflow() {
        let g = build_groups(&BuildGroupsInput {
            active_worktrees: many(11),
            sessions: HashMap::new(),
            max_dots: 8,
            ..input()
        });
        assert_eq!(g[0].summary_stats.dots.len(), 8);
        assert_eq!(g[0].summary_stats.overflow, 3);
    }

    #[test]
    fn keeps_an_overflowing_focused_dot_visible_in_the_last_slot() {
        let g = build_groups(&BuildGroupsInput {
            active_worktrees: many(11),
            sessions: [(
                "a10".to_string(),
                session("alpha-res", "a10", SessionState::Busy),
            )]
            .into(),
            selected: Some("a10".into()),
            max_dots: 8,
            ..input()
        });
        let s = &g[0].summary_stats;
        assert_eq!(s.dots.len(), 8);
        assert_eq!(s.dots[7], DotState::Busy);
        assert_eq!(s.focused_dot, Some(7));
        assert_eq!(s.overflow, 3);
    }

    #[test]
    fn leaves_a_focused_dot_that_already_fits_in_place() {
        let g = build_groups(&BuildGroupsInput {
            active_worktrees: many(11),
            sessions: HashMap::new(),
            selected: Some("a3".into()),
            max_dots: 8,
            ..input()
        });
        assert_eq!(g[0].summary_stats.focused_dot, Some(3));
    }

    // ── summarize ───────────────────────────────────────────────────────────────

    #[test]
    fn shows_no_dots_and_drops_the_focus_when_max_dots_is_zero() {
        let g = build_groups(&BuildGroupsInput {
            selected: Some("a1".into()),
            ..input()
        });
        let s = summarize(&g[0].lanes, 0, Some("a1"), 0);
        assert!(s.dots.is_empty());
        assert_eq!(s.focused_dot, None);
        assert_eq!(s.overflow, 2);
    }

    // ── buildLane ───────────────────────────────────────────────────────────────

    fn lane_acts() -> HashMap<String, WorktreeActivity> {
        acts([activity(
            "res",
            "a",
            Act {
                building: true,
                working: true,
            },
        )])
    }

    #[test]
    fn lane_derives_block_state_activity_and_attention_when_available() {
        let s = session("res", "a", SessionState::Busy);
        let l = build_lane(
            &wt("a"),
            "res",
            Some(&s),
            Some(AttentionKind::Waiting),
            None,
            &lane_acts(),
        );
        assert_eq!(l.block_state, DotState::Waiting);
        assert_eq!(l.attn, Some(AttentionKind::Waiting));
        assert!(l.building);
        assert!(l.working);
        assert_eq!(l.session_state, Some(SessionState::Busy));
    }

    #[test]
    fn lane_ignores_attention_activity_and_terminated_when_unavailable() {
        let l = build_lane(
            &wt_terminated("a", WorktreeStatus::Missing),
            "res",
            None,
            Some(AttentionKind::Waiting),
            None,
            &lane_acts(),
        );
        assert_eq!(l.attn, None);
        assert_eq!(l.activity, None);
        assert!(!l.terminated);
        assert_eq!(l.block_state, DotState::Offline);
    }

    #[test]
    fn lane_marks_an_available_terminated_worktree_terminated() {
        let l = build_lane(
            &wt_terminated("a", WorktreeStatus::Available),
            "res",
            None,
            None,
            None,
            &HashMap::new(),
        );
        assert!(l.terminated);
        assert_eq!(l.block_state, DotState::Terminated);
    }

    // ── equality (the TS sameData) ──────────────────────────────────────────────

    #[test]
    fn model_equality_is_structural() {
        let a = build_groups(&input());
        let b = build_groups(&input());
        assert_eq!(a, b);
        let c = build_groups(&BuildGroupsInput {
            selected: Some("a1".into()),
            ..input()
        });
        assert_ne!(a[0], c[0]);
        assert_eq!(a[1], c[1]);
    }

    // ── shareGroups ─────────────────────────────────────────────────────────────

    // A fresh build each call, as each activity tick produces.
    fn build_with(over: BuildGroupsInput) -> Vec<GroupModel> {
        build_groups(&over)
    }

    fn base_acts() -> HashMap<String, WorktreeActivity> {
        acts([
            activity("alpha-res", "a1", Act::default()),
            activity("beta-res", "b1", Act::default()),
        ])
    }

    fn shared_input() -> BuildGroupsInput {
        BuildGroupsInput {
            activity: base_acts(),
            ..input()
        }
    }

    fn prev() -> Vec<Arc<GroupModel>> {
        share_groups(None, build_with(shared_input())).groups
    }

    #[test]
    fn share_takes_the_next_groups_as_they_are_without_a_previous_list() {
        let next = build_with(shared_input());
        let s = share_groups(None, next.clone());
        assert_eq!(
            s.groups.iter().map(|g| (**g).clone()).collect::<Vec<_>>(),
            next
        );
        assert_eq!(
            s.changed,
            HashSet::from(["alpha".to_string(), "beta".to_string()])
        );
    }

    #[test]
    fn share_returns_the_previous_list_when_a_rebuild_changed_nothing() {
        let p = prev();
        let s = share_groups(Some(&p), build_with(shared_input()));
        assert!(s.changed.is_empty());
        assert!(s.groups.iter().zip(&p).all(|(a, b)| Arc::ptr_eq(a, b)));
    }

    #[test]
    fn share_keeps_unchanged_groups_replacing_only_what_changed() {
        let p = prev();
        let next = build_with(BuildGroupsInput {
            activity: acts([
                activity("alpha-res", "a1", Act::default()),
                activity(
                    "beta-res",
                    "b1",
                    Act {
                        working: true,
                        ..Act::default()
                    },
                ),
            ]),
            ..input()
        });
        let s = share_groups(Some(&p), next);
        assert!(Arc::ptr_eq(&s.groups[0], &p[0]));
        assert!(!Arc::ptr_eq(&s.groups[1], &p[1]));
        assert_eq!(s.changed, HashSet::from(["beta".to_string()]));
        let (b, pb) = (&s.groups[1], &p[1]);
        assert_ne!(b.lanes[0], pb.lanes[0]);
        assert!(b.lanes[0].working);
        // Siblings of the changed lane, and the unchanged summary, compare equal.
        assert_eq!(b.lanes[1], pb.lanes[1]);
        assert_eq!(b.lanes[2], pb.lanes[2]);
        assert_eq!(b.summary, pb.summary);
        assert_ne!(b.summary_stats, pb.summary_stats);
    }

    #[test]
    fn share_follows_the_next_order_and_drops_or_adds_groups_by_key() {
        let p = prev();
        let gamma = summary("gamma", "gamma-res");
        let s = share_groups(
            Some(&p),
            build_with(BuildGroupsInput {
                projects: vec![beta(), gamma],
                ..shared_input()
            }),
        );
        let keys: Vec<_> = s.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, ["beta", "gamma"]);
        assert!(Arc::ptr_eq(&s.groups[0], &p[1]));
        assert_eq!(s.changed, HashSet::from(["gamma".to_string()]));
    }

    #[test]
    fn share_does_not_keep_a_group_whose_flags_changed() {
        // beta has no lanes either way; only `loading` flips once an overview arrives.
        let p = share_groups(
            None,
            build_with(BuildGroupsInput {
                overview: None,
                ..shared_input()
            }),
        )
        .groups;
        let s = share_groups(
            Some(&p),
            build_with(BuildGroupsInput {
                overview: Some(vec![alpha_overview()]),
                ..shared_input()
            }),
        );
        assert!(p[1].loading);
        assert!(!s.groups[1].loading);
        assert!(!Arc::ptr_eq(&s.groups[1], &p[1]));
        assert_eq!(s.groups[1].lanes, p[1].lanes);
    }

    #[test]
    fn share_sees_a_reordered_lane_list_as_a_change() {
        let p = prev();
        let s = share_groups(
            Some(&p),
            build_with(BuildGroupsInput {
                active_worktrees: vec![wt("a2"), wt("a1")],
                ..shared_input()
            }),
        );
        let a = &s.groups[0];
        assert_eq!(names(a), ["a2", "a1"]);
        assert!(!Arc::ptr_eq(a, &p[0]));
        assert_eq!(a.lanes[0], p[0].lanes[1]);
        assert_eq!(a.lanes[1], p[0].lanes[0]);
    }

    /// Lanes follow the project's custom order (a dropped one first), carry their emoji
    /// only with emoji on, and a hidden emoji's lane leaves the list but keeps its place
    /// in the order and its flag in the header.
    #[test]
    fn lanes_follow_the_custom_order_and_the_emoji_filter() {
        let mut alpha = alpha();
        alpha.worktree_order = vec!["a2".into()];
        alpha.worktree_emoji = [("a1".to_string(), "💤".to_string())].into();
        let base = BuildGroupsInput {
            projects: vec![alpha, beta()],
            attention: [("a1".to_string(), AttentionKind::Waiting)].into(),
            ..input()
        };
        let g = build_groups(&base);
        assert_eq!(names(&g[0]), ["a2", "a1"]);
        assert_eq!(g[0].lanes[1].emoji, None, "emoji are off");
        assert!(!g[0].emoji_on);

        let view = RailViewPrefs {
            emoji: true,
            worktree_sort: WorktreeSort::Custom,
            hidden_emoji: vec!["💤".into()],
        };
        let g = build_groups(&BuildGroupsInput {
            view: view.clone(),
            ..base.clone()
        });
        assert_eq!(names(&g[0]), ["a2"]);
        assert_eq!(g[0].order, ["a2", "a1"]);
        assert_eq!(g[0].hidden_lanes, 1);
        assert!(g[0].emoji_on);
        assert_eq!(g[0].summary_stats.waiting, 1, "the hidden lane still flags");

        // A dropped order shows before the list reports it.
        let g = build_groups(&BuildGroupsInput {
            worktree_orders: [("alpha".to_string(), vec!["a1".into(), "a2".into()])].into(),
            view: RailViewPrefs {
                hidden_emoji: vec![],
                ..view
            },
            ..base
        });
        assert_eq!(names(&g[0]), ["a1", "a2"]);
        assert_eq!(g[0].lanes[0].emoji.as_deref(), Some("💤"));
    }

    // ── machine locks ───────────────────────────────────────────────────────────

    use keitora_surfaces::machine_locks::{LockMode, LockParty};

    fn job(pid: u32, mode: LockMode, cwd: &str) -> LockParty {
        LockParty {
            pid,
            mode,
            command: "build.bat".into(),
            cwd: cwd.into(),
            since: 100,
        }
    }

    #[test]
    fn a_lane_gets_the_locks_of_the_jobs_in_its_folder_across_projects() {
        let mut i = input();
        i.locks = vec![LockResource {
            name: "ubt".into(),
            limit: None,
            holders: vec![job(1, LockMode::Alone, "/w/a1/Source")],
            waiters: vec![job(2, LockMode::Alone, "/w/b1")],
        }];
        let groups = build_groups(&i);
        let lane = |group: &str, name: &str| {
            let g = groups.iter().find(|g| g.key == group).unwrap();
            g.lanes.iter().find(|l| l.name == name).unwrap().clone()
        };
        let a1 = lane("alpha", "a1");
        assert_eq!(a1.locks.holds.len(), 1);
        assert_eq!(a1.locks.holds[0].name, "ubt");
        assert!(lane("alpha", "a2").locks.is_empty());
        // The waiter in another project names the lane it is behind.
        let b1 = lane("beta", "b1");
        assert_eq!(b1.locks.waits[0].behind, ["alpha/a1"]);
    }

    #[test]
    fn with_no_locks_held_no_lane_has_any() {
        let groups = build_groups(&input());
        assert!(groups
            .iter()
            .flat_map(|g| &g.lanes)
            .all(|l| l.locks.is_empty()));
    }
}
