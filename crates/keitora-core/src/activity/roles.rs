//! Which role a worktree plays in the staged agent workflow, told from its files alone:
//!
//! - **Concierge**: on a `concierge/*` branch, with `concierge.md` at the root.
//! - **Coordinator**: its ledger (`WORKFLOW_STATE.json`) is coordinated
//!   ([`WorkflowState::coordinated`]).
//! - **Lane**: its branch is one a coordinator's ledger lists under `lanes`.
//!
//! The workflow owns these rules; Keitora only reads them back.

use std::path::Path;

use serde::Serialize;

use super::workflow::WorkflowState;

/// The concierge's branch prefix.
const CONCIERGE_BRANCH_PREFIX: &str = "concierge/";
/// The file at a concierge worktree's root.
const CONCIERGE_FILE: &str = "concierge.md";

/// A worktree's role in the workflow.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowRole {
    Concierge,
    Coordinator,
    /// One of a coordinator's lanes, with what the coordinator's ledger says of it.
    Lane {
        coordinator_project: String,
        coordinator_worktree: String,
        lane: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
}

/// What [`resolve_roles`] reads of one worktree.
pub struct RoleInput<'a> {
    pub project: &'a str,
    pub worktree: &'a str,
    pub branch: Option<&'a str>,
    pub workflow: Option<&'a WorkflowState>,
    /// `concierge.md` is at the worktree's root.
    pub concierge_file: bool,
}

/// Whether a worktree on `branch` at `path` could be a concierge: checks the file only for
/// a concierge branch, so other worktrees cost nothing.
pub fn has_concierge_file(path: &Path, branch: Option<&str>) -> bool {
    branch.is_some_and(|b| b.starts_with(CONCIERGE_BRANCH_PREFIX))
        && path.join(CONCIERGE_FILE).is_file()
}

/// Each input's role, in input order. A lane belongs only to a coordinator in its own
/// project (a coordinator's lanes are linked worktrees of its checkout), so a worktree of
/// another project on a branch of the same name (`main`, say) is never taken for one; when
/// several coordinators of the project list the branch, the first by worktree name wins. A
/// coordinator's own branch is never one of its lanes (a ledger may list its integration
/// line there).
pub fn resolve_roles(inputs: &[RoleInput<'_>]) -> Vec<Option<WorkflowRole>> {
    let mut coordinators: Vec<&RoleInput<'_>> = inputs
        .iter()
        .filter(|i| i.workflow.is_some_and(|w| w.coordinated))
        .collect();
    coordinators.sort_by_key(|c| (c.project, c.worktree));
    inputs
        .iter()
        .map(|i| {
            let concierge = i.concierge_file
                && i.branch
                    .is_some_and(|b| b.starts_with(CONCIERGE_BRANCH_PREFIX));
            if concierge {
                return Some(WorkflowRole::Concierge);
            }
            if i.workflow.is_some_and(|w| w.coordinated) {
                return Some(WorkflowRole::Coordinator);
            }
            let branch = i.branch?;
            let lists = |c: &&&RoleInput<'_>| {
                c.branch != Some(branch)
                    && c.workflow
                        .is_some_and(|w| w.lanes.iter().any(|l| l.branch == branch))
            };
            let owner = coordinators
                .iter()
                .filter(|c| c.project == i.project)
                .find(lists)?;
            let lane = owner.workflow?.lanes.iter().find(|l| l.branch == branch)?;
            Some(WorkflowRole::Lane {
                coordinator_project: owner.project.to_string(),
                coordinator_worktree: owner.worktree.to_string(),
                lane: lane.name.clone(),
                stage: lane.stage.clone(),
                status: lane.status.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::workflow::parse_workflow;
    use super::*;
    use serde_json::json;

    fn ledger(v: serde_json::Value) -> WorkflowState {
        parse_workflow(&v.to_string(), 0, 0, None).unwrap()
    }

    fn coordinator(lanes: &[(&str, &str)]) -> WorkflowState {
        let lanes: serde_json::Map<String, serde_json::Value> = lanes
            .iter()
            .map(|(n, b)| {
                (
                    n.to_string(),
                    json!({"branch": b, "stage": "s1", "status": "working"}),
                )
            })
            .collect();
        ledger(
            json!({"stage":"implementing","branch":"feat","execution":{"mode":"coordinated"},"lanes":lanes}),
        )
    }

    fn input<'a>(
        project: &'a str,
        worktree: &'a str,
        branch: Option<&'a str>,
        workflow: Option<&'a WorkflowState>,
    ) -> RoleInput<'a> {
        RoleInput {
            project,
            worktree,
            branch,
            workflow,
            concierge_file: false,
        }
    }

    #[test]
    fn concierge_needs_both_the_branch_and_the_file() {
        let mut c = input("desk", "main", Some("concierge/host-a"), None);
        assert_eq!(resolve_roles(&[c]), [None]);
        c = RoleInput {
            concierge_file: true,
            ..input("desk", "main", Some("concierge/host-a"), None)
        };
        assert_eq!(resolve_roles(&[c]), [Some(WorkflowRole::Concierge)]);
        let wrong_branch = RoleInput {
            concierge_file: true,
            ..input("desk", "main", Some("main"), None)
        };
        assert_eq!(resolve_roles(&[wrong_branch]), [None]);
    }

    #[test]
    fn has_concierge_file_checks_the_file_only_on_a_concierge_branch() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!has_concierge_file(tmp.path(), Some("concierge/a")));
        std::fs::write(tmp.path().join(CONCIERGE_FILE), "# Concierge").unwrap();
        assert!(has_concierge_file(tmp.path(), Some("concierge/a")));
        assert!(!has_concierge_file(tmp.path(), Some("main")));
        assert!(!has_concierge_file(tmp.path(), None));
    }

    #[test]
    fn lanes_are_matched_by_branch_to_their_coordinator() {
        let coord = coordinator(&[("core", "feat-core"), ("art", "feat-art"), ("int", "feat")]);
        let single = ledger(json!({"stage":"plan","branch":"x"}));
        let inputs = [
            input("proj", "main", Some("feat"), Some(&coord)),
            input("proj", "alpha", Some("feat-core"), None),
            input("proj", "bravo", Some("feat-art"), None),
            input("proj", "charlie", Some("other"), Some(&single)),
            input("proj", "wt", None, None),
        ];
        let roles = resolve_roles(&inputs);
        assert_eq!(roles[0], Some(WorkflowRole::Coordinator));
        assert_eq!(
            roles[1],
            Some(WorkflowRole::Lane {
                coordinator_project: "proj".into(),
                coordinator_worktree: "main".into(),
                lane: "core".into(),
                stage: Some("s1".into()),
                status: Some("working".into()),
            })
        );
        assert!(matches!(&roles[2], Some(WorkflowRole::Lane { lane, .. }) if lane == "art"));
        assert_eq!(roles[3], None, "a single-mode ledger is no role");
        assert_eq!(roles[4], None);
    }

    #[test]
    fn a_lane_belongs_only_to_a_coordinator_of_its_own_project() {
        let a = coordinator(&[("core", "lane-x")]);
        let b = coordinator(&[("core", "lane-x")]);
        let inputs = [
            input("aaa", "main", Some("a-int"), Some(&a)),
            input("zzz", "main", Some("z-int"), Some(&b)),
            input("zzz", "alpha", Some("lane-x"), None),
            input("other", "alpha", Some("lane-x"), None),
        ];
        let roles = resolve_roles(&inputs);
        match &roles[2] {
            Some(WorkflowRole::Lane {
                coordinator_project,
                ..
            }) => assert_eq!(coordinator_project, "zzz"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            roles[3], None,
            "a same-named branch in another project is not a lane"
        );
    }

    #[test]
    fn a_coordinator_is_never_its_own_lane() {
        let coord = coordinator(&[("int", "feat")]);
        let roles = resolve_roles(&[input("proj", "main", Some("feat"), Some(&coord))]);
        assert_eq!(roles, [Some(WorkflowRole::Coordinator)]);
    }

    #[test]
    fn roles_serialize_with_a_kind_tag() {
        let v = serde_json::to_value(WorkflowRole::Lane {
            coordinator_project: "proj".into(),
            coordinator_worktree: "main".into(),
            lane: "core".into(),
            stage: None,
            status: None,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({"kind":"lane","coordinator_project":"proj","coordinator_worktree":"main","lane":"core"})
        );
        assert_eq!(
            serde_json::to_value(WorkflowRole::Concierge).unwrap(),
            json!({"kind":"concierge"})
        );
    }
}
