//! The staged agent workflow on the rail: each lane's role chip (concierge, coordinator,
//! or a coordinator's lane) and the open-questions badge. The concierge's badge counts
//! every coordinator's open batches plus its own; a coordinator's counts its own. Every
//! fact comes from the worktree activity; this module only folds it.

use std::collections::HashMap;

use keitora_surfaces::types::{ProjectSummary, QuestionBatch, WorkflowRole, WorktreeActivity};

/// The role chip's kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoleTag {
    Concierge,
    Coordinator,
    /// A lane of the coordinator in worktree `of` (in project `project`).
    Lane {
        lane: String,
        of: String,
        project: String,
    },
}

/// The open-questions badge on a concierge's or coordinator's lane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionsBadge {
    /// Open batches counted.
    pub open: usize,
    /// Of those, the blocking ones: the badge turns urgent.
    pub blocking: usize,
    /// The soonest deadline's `yyyy-mm-dd hh:mm`.
    pub nearest_deadline: Option<String>,
    /// The hover text: the counts per coordinator, what waits, the nearest deadline.
    pub title: String,
    /// Where a click goes: the concierge lane (group key, lane name), if there is one.
    pub target: Option<(String, String)>,
}

impl QuestionsBadge {
    /// The badge text: `? 3`.
    pub fn text(&self) -> String {
        format!("? {}", self.open)
    }

    pub fn urgent(&self) -> bool {
        self.blocking > 0
    }
}

/// What the rail shows of a lane's workflow role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneWorkflow {
    pub tag: RoleTag,
    /// The chip's text, upper-cased by the view.
    pub chip: String,
    /// The chip's hover text.
    pub chip_title: String,
    pub questions: Option<QuestionsBadge>,
}

/// One coordinator's (or the concierge's own) open batches, for the totals.
struct Source<'a> {
    label: String,
    batches: &'a [QuestionBatch],
}

/// The chip and badge of every activity row that plays a role, keyed by
/// `activity_key(project, worktree)` as the rail's activity map is. `projects` maps a
/// resolved name to the registry key a click selects in.
pub fn lane_workflows(
    activity: &HashMap<String, WorktreeActivity>,
    projects: &[ProjectSummary],
) -> HashMap<String, LaneWorkflow> {
    let mut rows: Vec<(&String, &WorktreeActivity)> =
        activity.iter().filter(|(_, a)| a.role.is_some()).collect();
    rows.sort_by(|a, b| (&a.1.project, &a.1.worktree).cmp(&(&b.1.project, &b.1.worktree)));
    let several_projects = {
        let mut ps: Vec<&str> = rows.iter().map(|(_, a)| a.project.as_str()).collect();
        ps.dedup();
        ps.len() > 1
    };
    let label = |a: &WorktreeActivity| {
        if several_projects {
            format!("{} ({})", a.worktree, a.project)
        } else {
            a.worktree.clone()
        }
    };
    let key_of = |resolved: &str| {
        projects
            .iter()
            .find(|p| p.resolved_name == resolved)
            .map_or_else(|| resolved.to_string(), |p| p.name.clone())
    };
    let concierge = rows
        .iter()
        .find(|(_, a)| a.role == Some(WorkflowRole::Concierge))
        .map(|(_, a)| (key_of(&a.project), a.worktree.clone()));
    let coordinators: Vec<Source<'_>> = rows
        .iter()
        .filter(|(_, a)| a.role == Some(WorkflowRole::Coordinator))
        .map(|(_, a)| Source {
            label: label(a),
            batches: &a.questions,
        })
        .collect();

    rows.iter()
        .map(|(key, a)| {
            let lw = match a.role.as_ref().expect("filtered") {
                WorkflowRole::Concierge => {
                    let own = Source {
                        label: "concierge".to_string(),
                        batches: &a.questions,
                    };
                    let all: Vec<&Source<'_>> =
                        std::iter::once(&own).chain(coordinators.iter()).collect();
                    LaneWorkflow {
                        tag: RoleTag::Concierge,
                        chip: "concierge".to_string(),
                        chip_title: "Concierge: brings you every coordinator's questions. \
                                     Type /judge in its session to answer them."
                            .to_string(),
                        questions: badge(&all, concierge.clone()),
                    }
                }
                WorkflowRole::Coordinator => LaneWorkflow {
                    tag: RoleTag::Coordinator,
                    chip: "coordinator".to_string(),
                    chip_title: format!("Coordinator {}: runs its task over its lanes", label(a)),
                    questions: badge(
                        &[&Source {
                            label: label(a),
                            batches: &a.questions,
                        }],
                        concierge.clone(),
                    ),
                },
                WorkflowRole::Lane {
                    coordinator_project,
                    coordinator_worktree,
                    lane,
                    stage,
                    status,
                } => {
                    let mut title = format!("Lane {lane} of coordinator {coordinator_worktree}");
                    if coordinator_project != &a.project {
                        title.push_str(&format!(" ({coordinator_project})"));
                    }
                    if let Some(s) = stage {
                        title.push_str(&format!("\nStage: {s}"));
                    }
                    if let Some(s) = status {
                        title.push_str(&format!("\nStatus: {s}"));
                    }
                    LaneWorkflow {
                        tag: RoleTag::Lane {
                            lane: lane.clone(),
                            of: coordinator_worktree.clone(),
                            project: coordinator_project.clone(),
                        },
                        chip: format!("lane of {coordinator_worktree}"),
                        chip_title: title,
                        questions: None,
                    }
                }
            };
            ((*key).clone(), lw)
        })
        .collect()
}

/// The badge over `sources`; `None` when nothing is open.
fn badge(sources: &[&Source<'_>], target: Option<(String, String)>) -> Option<QuestionsBadge> {
    let open: usize = sources.iter().map(|s| s.batches.len()).sum();
    if open == 0 {
        return None;
    }
    let all = || sources.iter().flat_map(|s| s.batches.iter());
    let blocking = all().filter(|b| b.blocking).count();
    let nearest = all()
        .filter_map(|b| b.deadline_at.as_ref().map(|at| (at, b)))
        .min_by(|a, b| a.0.cmp(b.0));
    let mut title = format!("{} open question batch{}", open, plural_es(open));
    if blocking > 0 {
        title.push_str(&format!(", {blocking} blocking"));
    }
    for s in sources.iter().filter(|s| !s.batches.is_empty()) {
        let n = s.batches.len();
        let b = s.batches.iter().filter(|b| b.blocking).count();
        title.push_str(&format!("\n{}: {n} open", s.label));
        if b > 0 {
            title.push_str(&format!(", {b} blocking"));
        }
        for w in s.batches.iter().filter_map(|b| b.waits.as_deref()) {
            title.push_str(&format!("\n  waits: {w}"));
        }
    }
    if let Some((_, b)) = nearest {
        let text = b.deadline.as_deref().unwrap_or_default();
        title.push_str(&format!("\nNearest deadline: {text} ({})", b.id));
    }
    if target.is_some() {
        title.push_str("\nType /judge in the concierge when ready.");
    }
    Some(QuestionsBadge {
        open,
        blocking,
        nearest_deadline: nearest.map(|(at, _)| at.clone()),
        title,
        target,
    })
}

fn plural_es(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "es"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::keys::activity_key;

    fn batch(id: &str, blocking: bool, deadline: Option<&str>) -> QuestionBatch {
        QuestionBatch {
            id: id.into(),
            coordinator: None,
            blocking,
            waits: blocking.then(|| format!("{id} waits")),
            deadline: deadline.map(|d| format!("{d} before the playtest")),
            deadline_at: deadline.map(str::to_string),
        }
    }

    fn act(
        project: &str,
        wt: &str,
        role: Option<WorkflowRole>,
        q: Vec<QuestionBatch>,
    ) -> (String, WorktreeActivity) {
        let mut a = WorktreeActivity::new(project, wt);
        a.role = role;
        a.questions = q;
        (activity_key(project, wt), a)
    }

    fn summary(key: &str, resolved: &str) -> ProjectSummary {
        ProjectSummary {
            name: key.into(),
            resolved_name: resolved.into(),
            root: "D:/repos/proj".into(),
            active: false,
            db_path: String::new(),
            worktrees: Vec::new(),
            backend: "sqlite".into(),
            worktree_order: Vec::new(),
            worktree_emoji: Default::default(),
            host: None,
        }
    }

    fn lane(of: &str, name: &str) -> WorkflowRole {
        WorkflowRole::Lane {
            coordinator_project: "proj".into(),
            coordinator_worktree: of.into(),
            lane: name.into(),
            stage: Some("s2".into()),
            status: None,
        }
    }

    #[test]
    fn the_concierge_counts_every_coordinator_and_its_own() {
        let map: HashMap<_, _> = [
            act(
                "desk",
                "main",
                Some(WorkflowRole::Concierge),
                vec![batch("c-1", false, None)],
            ),
            act(
                "proj",
                "main",
                Some(WorkflowRole::Coordinator),
                vec![
                    batch("m-1", true, Some("2026-12-30 18:00")),
                    batch("m-2", false, None),
                ],
            ),
            act(
                "proj",
                "bravo",
                Some(WorkflowRole::Coordinator),
                vec![batch("b-1", false, Some("2026-12-30 12:00"))],
            ),
            act("proj", "alpha", Some(lane("main", "core")), vec![]),
            act("proj", "plain", None, vec![batch("stray", true, None)]),
        ]
        .into_iter()
        .collect();
        let got = lane_workflows(&map, &[summary("desk-key", "desk")]);
        assert_eq!(got.len(), 4, "a worktree with no role gets nothing");
        let desk = &got[&activity_key("desk", "main")];
        assert_eq!(desk.tag, RoleTag::Concierge);
        let q = desk.questions.as_ref().unwrap();
        assert_eq!((q.open, q.blocking), (4, 1));
        assert!(q.urgent());
        assert_eq!(q.text(), "? 4");
        assert_eq!(q.nearest_deadline.as_deref(), Some("2026-12-30 12:00"));
        assert_eq!(q.target, Some(("desk-key".into(), "main".into())));
        assert!(
            q.title.contains("main (proj): 2 open, 1 blocking"),
            "{}",
            q.title
        );
        assert!(q.title.contains("waits: m-1 waits"), "{}", q.title);
        assert!(q.title.contains("b-1"), "{}", q.title);

        let main = &got[&activity_key("proj", "main")];
        assert_eq!(main.tag, RoleTag::Coordinator);
        assert_eq!(main.questions.as_ref().unwrap().open, 2);
        assert_eq!(
            main.questions.as_ref().unwrap().target,
            Some(("desk-key".into(), "main".into())),
            "a coordinator's badge also leads to the concierge"
        );
        let alpha = &got[&activity_key("proj", "alpha")];
        assert_eq!(alpha.chip, "lane of main");
        assert!(alpha.chip_title.contains("Lane core of coordinator main"));
        assert!(alpha.chip_title.contains("Stage: s2"));
        assert!(alpha.questions.is_none());
    }

    #[test]
    fn nothing_open_means_no_badge_and_no_concierge_means_no_target() {
        let map: HashMap<_, _> = [
            act("proj", "main", Some(WorkflowRole::Coordinator), vec![]),
            act(
                "proj",
                "bravo",
                Some(WorkflowRole::Coordinator),
                vec![batch("b-1", false, None)],
            ),
        ]
        .into_iter()
        .collect();
        let got = lane_workflows(&map, &[]);
        assert!(got[&activity_key("proj", "main")].questions.is_none());
        let b = got[&activity_key("proj", "bravo")]
            .questions
            .as_ref()
            .unwrap();
        assert!(!b.urgent());
        assert_eq!(b.target, None);
        assert!(!b.title.contains("/judge"));
        assert_eq!(b.title.lines().next(), Some("1 open question batch"));
    }
}
