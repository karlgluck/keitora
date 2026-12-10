//! The Ready column's sort and status filter, from the button in its header (like the
//! rail's worktree sort and emoji filter beside "Projects"). A card's status is what it
//! waits on: its `pending` step, or none. The view is kept in the state file
//! (`crate::state_file`).

use std::cmp::Ordering;
use std::collections::BTreeSet;

use crate::rail::menus::{Emphasis, MenuRow};
use keitora_surfaces::tasks::{Pending, Task, TaskWithDeps};

/// How the Ready column orders its cards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadySort {
    /// The board's priority order.
    #[default]
    Priority,
    /// By what each card waits on, priority order within a status.
    Status,
}

impl ReadySort {
    pub const ALL: [ReadySort; 2] = [ReadySort::Priority, ReadySort::Status];

    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            ReadySort::Priority => "priority",
            ReadySort::Status => "status",
        }
    }

    pub fn parse(s: &str) -> Option<ReadySort> {
        ReadySort::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// What the menu calls it.
    pub fn label(self) -> &'static str {
        match self {
            ReadySort::Priority => "Priority",
            ReadySort::Status => "By status",
        }
    }
}

/// The Ready column's view: its sort, and the statuses whose cards it hides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadyView {
    pub sort: ReadySort,
    /// Hidden statuses ([`status_key`] values).
    pub hidden: Vec<String>,
}

impl ReadyView {
    /// Some statuses are hidden: the button reads as a filter in use.
    pub fn filtering(&self) -> bool {
        !self.hidden.is_empty()
    }

    /// The sort button's title: the sort, and how many statuses are hidden.
    pub fn title(&self) -> String {
        let mut title = format!("Sort Ready: {}", self.sort.label());
        match self.hidden.len() {
            0 => {}
            1 => title.push_str(" · 1 status hidden"),
            n => title.push_str(&format!(" · {n} statuses hidden")),
        }
        title
    }

    /// The view as stored in the state file.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "sort": self.sort.as_str(), "hidden": self.hidden })
    }

    /// A stored view, or `None` when it doesn't have the right shape (a known sort and a
    /// list of strings).
    pub fn from_json(v: &serde_json::Value) -> Option<ReadyView> {
        let sort = ReadySort::parse(v.get("sort")?.as_str()?)?;
        let hidden = v
            .get("hidden")?
            .as_array()?
            .iter()
            .map(|h| h.as_str().map(str::to_string))
            .collect::<Option<Vec<String>>>()?;
        Some(ReadyView { sort, hidden })
    }
}

/// The status of a card with no `pending` step.
pub const NO_STATUS: &str = "none";

/// A Ready card's status: its `pending` step, or [`NO_STATUS`].
pub fn status_key(t: &Task) -> &str {
    t.pending
        .as_deref()
        .filter(|p| !p.is_empty())
        .unwrap_or(NO_STATUS)
}

/// What the Show list calls a status: a known step's label, an unknown one as written.
pub fn status_label(key: &str) -> &str {
    if key == NO_STATUS {
        return "No status";
    }
    Pending::parse(key).map_or(key, |p| p.label())
}

/// Known steps in picker order, then unknown ones by name, then no status.
fn status_rank(key: &str) -> (usize, &str) {
    if key == NO_STATUS {
        return (Pending::ALL.len() + 1, "");
    }
    match Pending::ALL.iter().position(|p| p.as_str() == key) {
        Some(i) => (i, ""),
        None => (Pending::ALL.len(), key),
    }
}

fn compare_status(a: &str, b: &str) -> Ordering {
    status_rank(a).cmp(&status_rank(b))
}

/// The statuses the filter lists: every one a card has plus every hidden one (so a hidden
/// status can be turned back on after its last card left), in status order.
pub fn status_choices<'a>(
    tasks: impl IntoIterator<Item = &'a Task>,
    hidden: &'a [String],
) -> Vec<String> {
    let set: BTreeSet<&str> = tasks
        .into_iter()
        .map(status_key)
        .chain(hidden.iter().map(String::as_str))
        .collect();
    let mut out: Vec<String> = set.into_iter().map(str::to_string).collect();
    out.sort_by(|a, b| compare_status(a, b));
    out
}

/// The cards shown: hidden statuses left out, then sorted by status when asked (stable,
/// so priority order holds within a status). `tasks` itself is left as it is.
pub fn apply_ready_view(tasks: &[TaskWithDeps], view: &ReadyView) -> Vec<TaskWithDeps> {
    let mut shown: Vec<TaskWithDeps> = tasks
        .iter()
        .filter(|t| !view.hidden.iter().any(|h| h == status_key(t)))
        .cloned()
        .collect();
    if view.sort == ReadySort::Status {
        shown.sort_by(|a, b| compare_status(status_key(a), status_key(b)));
    }
    shown
}

/// `hidden` with `status` toggled: removed when there, appended when not.
pub fn toggle_status(hidden: &[String], status: &str) -> Vec<String> {
    if hidden.iter().any(|h| h == status) {
        hidden.iter().filter(|h| *h != status).cloned().collect()
    } else {
        let mut out = hidden.to_vec();
        out.push(status.to_string());
        out
    }
}

/// One entry of the Ready column's sort menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadyMenuItem {
    Sort(ReadySort),
    /// Show or hide the status at this index of the menu's choices.
    Status(usize),
    /// "No cards yet" (always disabled).
    NoCards,
}

/// The sort menu's rows: the sorts, the one in use checked; then the Show list, a row per
/// status in `choices`, checked while shown.
pub fn ready_menu_rows(view: &ReadyView, choices: &[String]) -> Vec<MenuRow<ReadyMenuItem>> {
    let check = |on: bool, label: &str| {
        if on {
            format!("✓ {label}")
        } else {
            label.to_string()
        }
    };
    let mut rows = vec![MenuRow::Heading {
        text: "Sort Ready".into(),
        title: view.title(),
    }];
    for sort in ReadySort::ALL {
        rows.push(MenuRow::Entry {
            item: ReadyMenuItem::Sort(sort),
            label: check(sort == view.sort, sort.label()),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    rows.push(MenuRow::Separator);
    rows.push(MenuRow::Heading {
        text: "Show".into(),
        title: "Cards with a status turned off are hidden".into(),
    });
    if choices.is_empty() {
        rows.push(MenuRow::Entry {
            item: ReadyMenuItem::NoCards,
            label: "No cards yet".into(),
            disabled: Some("Move a task to Ready to filter it by status".into()),
            emphasis: Emphasis::Normal,
        });
    }
    for (i, s) in choices.iter().enumerate() {
        rows.push(MenuRow::Entry {
            item: ReadyMenuItem::Status(i),
            label: check(!view.hidden.contains(s), status_label(s)),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::tasks::TaskStatus;

    fn task(id: i64, pending: Option<&str>) -> Task {
        let mut t = Task::new(id, "t", TaskStatus::Ready);
        t.pending = pending.map(str::to_string);
        t
    }

    fn tasks() -> Vec<TaskWithDeps> {
        [
            task(1, Some("merge")),
            task(2, None),
            task(3, Some("planning")),
            task(4, Some("merge")),
            task(5, Some("someday")),
            task(6, Some("planning")),
        ]
        .into_iter()
        .map(TaskWithDeps::new)
        .collect()
    }

    fn ids(v: &[TaskWithDeps]) -> Vec<i64> {
        v.iter().map(|t| t.id).collect()
    }

    fn view(sort: ReadySort, hidden: &[&str]) -> ReadyView {
        ReadyView {
            sort,
            hidden: hidden.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn keeps_the_priority_order_by_default() {
        let all = tasks();
        assert_eq!(
            ids(&apply_ready_view(&all, &ReadyView::default())),
            [1, 2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn sorts_by_status_in_picker_order_unknown_after_no_status_last_stably() {
        let all = tasks();
        let v = view(ReadySort::Status, &[]);
        assert_eq!(ids(&apply_ready_view(&all, &v)), [3, 6, 1, 4, 5, 2]);
        // Its input keeps its order.
        assert_eq!(ids(&all), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn leaves_out_hidden_statuses() {
        let v = view(ReadySort::Priority, &["merge", NO_STATUS]);
        assert_eq!(ids(&apply_ready_view(&tasks(), &v)), [3, 5, 6]);
    }

    #[test]
    fn lists_statuses_in_use_plus_hidden_ones_in_status_order() {
        let some = [task(1, Some("merge")), task(2, None)];
        assert_eq!(
            status_choices(&some, &["unblocking".to_string()]),
            ["merge", "unblocking", NO_STATUS]
        );
        assert!(status_choices(&[], &[]).is_empty());
        // A blank `pending` is no status.
        assert_eq!(status_choices(&[task(1, Some(""))], &[]), [NO_STATUS]);
    }

    #[test]
    fn names_known_unknown_and_missing_statuses() {
        assert_eq!(status_label("ci_playtest"), "CI Playtest");
        assert_eq!(status_label("someday"), "someday");
        assert_eq!(status_label(NO_STATUS), "No status");
    }

    #[test]
    fn a_stored_view_round_trips_and_a_malformed_one_is_refused() {
        let v = view(ReadySort::Status, &["merge"]);
        assert_eq!(ReadyView::from_json(&v.to_json()), Some(v));
        let bad = |j: serde_json::Value| ReadyView::from_json(&j);
        assert_eq!(
            bad(serde_json::json!({"sort": "alpha", "hidden": []})),
            None
        );
        assert_eq!(
            bad(serde_json::json!({"sort": "priority", "hidden": [1]})),
            None
        );
        assert_eq!(bad(serde_json::json!({"sort": "priority"})), None);
        assert_eq!(bad(serde_json::Value::Null), None);
    }

    #[test]
    fn toggling_a_status_hides_it_then_shows_it_again() {
        let hidden = toggle_status(&[], "merge");
        assert_eq!(hidden, ["merge"]);
        assert!(toggle_status(&hidden, "merge").is_empty());
    }

    #[test]
    fn the_title_names_the_sort_and_how_many_statuses_are_hidden() {
        assert_eq!(ReadyView::default().title(), "Sort Ready: Priority");
        assert_eq!(
            view(ReadySort::Status, &["merge"]).title(),
            "Sort Ready: By status · 1 status hidden"
        );
        assert_eq!(
            view(ReadySort::Priority, &["merge", NO_STATUS]).title(),
            "Sort Ready: Priority · 2 statuses hidden"
        );
    }

    #[test]
    fn the_menu_checks_the_sort_and_the_shown_statuses() {
        let v = view(ReadySort::Status, &["merge"]);
        let choices = ["merge".to_string(), NO_STATUS.to_string()];
        let labels: Vec<String> = ready_menu_rows(&v, &choices)
            .iter()
            .filter_map(|r| match r {
                MenuRow::Entry { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Priority", "✓ By status", "Merge", "✓ No status"]);
        let empty = ready_menu_rows(&ReadyView::default(), &[]);
        assert!(empty.iter().any(|r| matches!(
            r,
            MenuRow::Entry {
                item: ReadyMenuItem::NoCards,
                disabled: Some(_),
                ..
            }
        )));
    }
}
