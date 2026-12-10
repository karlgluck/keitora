//! Keeps the board's selected card and the current worktree in step: selecting a card in a
//! worktree's row makes that worktree current, and moving to a worktree selects the first
//! card in its row (none when the row is empty). Pure helpers; the board wires them to the
//! rail's selection.

use std::collections::HashMap;

use keitora_surfaces::tasks::{TaskStatus, TaskWithDeps};

use crate::board::lanes::{build_lanes, LaneKind};

/// The worktree whose row shows `task`, or `None` when it sits in the Open or Done lane.
pub fn card_worktree<'a>(task: &'a TaskWithDeps, worktree_names: &[String]) -> Option<&'a str> {
    if matches!(
        task.status,
        TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Backlog
    ) {
        return None;
    }
    task.assigned_to
        .as_deref()
        .filter(|a| worktree_names.iter().any(|n| n == a))
}

/// The card to select once `worktree` becomes current: the selected card when it is
/// already in that worktree's row, else the row's first card (in board order), else none.
pub fn card_for_worktree(
    tasks: &[TaskWithDeps],
    worktree_names: &[String],
    worktree: &str,
    selected: Option<i64>,
) -> Option<i64> {
    let current = selected.and_then(|id| tasks.iter().find(|t| t.id == id));
    if current.and_then(|t| card_worktree(t, worktree_names)) == Some(worktree) {
        return selected;
    }
    if !worktree_names.iter().any(|n| n == worktree) {
        return None;
    }
    build_lanes(tasks, &[worktree.to_string()], &HashMap::new(), false)
        .into_iter()
        .find(|l| l.kind == LaneKind::Worktree)
        .and_then(|l| l.tasks.first().map(|t| t.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::tasks::Task;

    fn task(id: i64, status: TaskStatus, assigned_to: Option<&str>) -> TaskWithDeps {
        let mut t = Task::new(id, &format!("Task {id}"), status);
        t.assigned_to = assigned_to.map(str::to_string);
        TaskWithDeps::new(t)
    }

    fn names() -> Vec<String> {
        vec!["alpha".into(), "bravo".into()]
    }

    #[test]
    fn a_card_s_worktree_is_the_row_that_shows_it() {
        let n = names();
        let open = task(1, TaskStatus::Open, Some("alpha"));
        let active = task(2, TaskStatus::Active, Some("bravo"));
        let review = task(3, TaskStatus::Review, Some("alpha"));
        assert_eq!(card_worktree(&open, &n), Some("alpha"));
        assert_eq!(card_worktree(&active, &n), Some("bravo"));
        assert_eq!(card_worktree(&review, &n), Some("alpha"));
    }

    #[test]
    fn open_and_done_lane_cards_have_no_worktree() {
        let n = names();
        for t in [
            task(1, TaskStatus::Open, None),
            task(2, TaskStatus::Open, Some("charlie")),
            task(3, TaskStatus::Done, Some("alpha")),
            task(4, TaskStatus::Cancelled, Some("alpha")),
            task(5, TaskStatus::Backlog, Some("alpha")),
        ] {
            assert_eq!(card_worktree(&t, &n), None, "#{}", t.id);
        }
    }

    fn board() -> Vec<TaskWithDeps> {
        vec![
            task(1, TaskStatus::Open, Some("alpha")),
            task(2, TaskStatus::Active, Some("alpha")),
            task(3, TaskStatus::Open, None),
            task(4, TaskStatus::Done, Some("bravo")),
        ]
    }

    #[test]
    fn moving_to_a_worktree_selects_its_row_s_first_card() {
        let (t, n) = (board(), names());
        // The active card leads its row.
        assert_eq!(card_for_worktree(&t, &n, "alpha", None), Some(2));
        assert_eq!(card_for_worktree(&t, &n, "alpha", Some(3)), Some(2));
    }

    #[test]
    fn a_card_already_in_that_row_stays_selected() {
        assert_eq!(
            card_for_worktree(&board(), &names(), "alpha", Some(1)),
            Some(1)
        );
    }

    #[test]
    fn an_empty_row_selects_nothing() {
        let (t, n) = (board(), names());
        assert_eq!(card_for_worktree(&t, &n, "bravo", Some(1)), None);
        assert_eq!(card_for_worktree(&t, &n, "bravo", Some(4)), None);
    }

    #[test]
    fn a_worktree_without_a_row_selects_nothing() {
        assert_eq!(
            card_for_worktree(&board(), &names(), "charlie", Some(2)),
            None
        );
    }

    #[test]
    fn a_selected_card_that_is_gone_falls_back_to_the_row_s_first() {
        assert_eq!(
            card_for_worktree(&board(), &names(), "alpha", Some(99)),
            Some(2)
        );
    }
}
