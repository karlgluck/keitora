//! The task form's rules (`TaskFormDialog.tsx` and `tagEntry.ts`): its copy per mode, the
//! title check, the comma-separated tag field with its suggestions, the task's PR, and the
//! edit form's "Blocked by" list of task ids with the dependency edges it adds and removes.

use keitora_surfaces::tasks::DepNode;

use crate::board::tag_filter::filter_tags;

/// New task or edit task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormMode {
    New,
    Edit,
}

impl FormMode {
    pub fn title(self) -> &'static str {
        match self {
            FormMode::New => "New task",
            FormMode::Edit => "Edit task",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            FormMode::New => "Create a task in the shared board.",
            FormMode::Edit => "Update this task's details, tags and dependencies.",
        }
    }

    pub fn submit_label(self) -> &'static str {
        match self {
            FormMode::New => "Create",
            FormMode::Edit => "Save",
        }
    }
}

/// The New task form's description: it names the project when the form has a Project
/// field.
pub fn new_description(project: Option<&str>) -> String {
    match project {
        Some(p) => format!("Create a task on {p}'s board."),
        None => FormMode::New.description().to_string(),
    }
}

/// The project a new task's writes name (`taskProjectArg`): `None` for the active project,
/// so it goes exactly where the board reads; the registry key for any other.
pub fn task_project_arg<'a>(key: &'a str, active: Option<&str>) -> Option<&'a str> {
    (active != Some(key)).then_some(key)
}

/// The form's only check: a title, trimmed.
pub fn validate_title(title: &str) -> Result<String, &'static str> {
    let t = title.trim();
    if t.is_empty() {
        Err("Title is required.")
    } else {
        Ok(t.to_string())
    }
}

/// The tags in a comma-separated field: trimmed, blanks and repeats dropped, in the order
/// first seen (`parseTags`).
pub fn parse_tags(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in value.split(',').map(str::trim) {
        if !t.is_empty() && !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// Whether two tag lists hold the same tags, ignoring order.
pub fn same_tags(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && b.iter().all(|t| a.contains(t))
}

/// The PR to save from the form's PR field (`prUrlPatch`): none when it is unchanged,
/// trimmed otherwise, and `""` to clear one the field was emptied of.
pub fn pr_url_patch(current: Option<&str>, value: &str) -> Option<String> {
    let next = value.trim();
    (next != current.unwrap_or("")).then(|| next.to_string())
}

/// A "Blocked by" field's task ids (`#3, 5`, split by commas or spaces, repeats dropped),
/// and the tokens that are not positive ids, so the form can name them.
pub fn parse_task_ids(value: &str) -> (Vec<i64>, Vec<String>) {
    let mut ids = Vec::new();
    let mut invalid = Vec::new();
    for token in value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
    {
        let digits = token.strip_prefix('#').unwrap_or(token);
        let id = if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            digits.parse::<i64>().unwrap_or(0)
        } else {
            0
        };
        if id > 0 {
            if !ids.contains(&id) {
                ids.push(id);
            }
        } else {
            invalid.push(token.to_string());
        }
    }
    (ids, invalid)
}

/// Task ids as the "Blocked by" field shows them: `#3, #5`.
pub fn format_task_ids(ids: &[i64]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A task's direct dependencies (whatever their status), from its dependency tree.
pub fn direct_deps(deps: &[DepNode]) -> Vec<i64> {
    let mut ids = Vec::new();
    for d in deps.iter().filter(|d| d.depth == 1) {
        if !ids.contains(&d.id) {
            ids.push(d.id);
        }
    }
    ids
}

/// The dependency edges to add and to remove to turn `current` into `next`.
pub fn dep_changes(current: &[i64], next: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let add = next.iter().filter(|id| !current.contains(id)).copied();
    let remove = current.iter().filter(|id| !next.contains(id)).copied();
    (add.collect(), remove.collect())
}

/// The tag being typed: the trimmed text after the last comma (`currentToken`).
pub fn current_token(value: &str) -> &str {
    value.rsplit(',').next().unwrap_or("").trim()
}

/// The text before the last comma (the tags already entered), or nothing.
fn entered(value: &str) -> &str {
    value.rfind(',').map_or("", |i| &value[..i])
}

/// The project's tags to offer (`tagSuggestions`): those matching the tag being typed,
/// minus the ones already entered (case-insensitively), in `tags`' order.
pub fn tag_suggestions(tags: &[String], value: &str) -> Vec<String> {
    let taken: Vec<String> = parse_tags(entered(value))
        .iter()
        .map(|t| t.to_lowercase())
        .collect();
    filter_tags(tags, current_token(value))
        .iter()
        .filter(|t| !taken.contains(&t.to_lowercase()))
        .cloned()
        .collect()
}

/// The field after picking `tag` (`applyTag`): it replaces the tag being typed, the earlier
/// ones are normalised, and a trailing `, ` leaves room for the next.
pub fn apply_tag(value: &str, tag: &str) -> String {
    let mut tags = parse_tags(entered(value));
    tags.push(tag.to_string());
    format!("{}, ", tags.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_project_is_left_unnamed() {
        assert_eq!(task_project_arg("proj", Some("proj")), None);
    }

    #[test]
    fn another_project_is_named_by_its_registry_key() {
        assert_eq!(
            task_project_arg("other-proj", Some("proj")),
            Some("other-proj")
        );
    }

    #[test]
    fn the_project_is_named_when_none_is_active() {
        assert_eq!(task_project_arg("proj", None), Some("proj"));
    }

    #[test]
    fn the_new_form_names_its_project() {
        assert_eq!(
            new_description(Some("other-proj")),
            "Create a task on other-proj's board."
        );
        assert_eq!(new_description(None), "Create a task in the shared board.");
    }

    fn tags() -> Vec<String> {
        ["backend", "Bug", "docs", "ui"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn parse_tags_splits_on_commas_trims_and_drops_blanks() {
        assert_eq!(parse_tags(" ui ,backend,, "), ["ui", "backend"]);
        assert!(parse_tags("").is_empty());
        assert!(parse_tags(" , ").is_empty());
    }

    #[test]
    fn parse_tags_drops_repeats_keeping_the_first_seen_order() {
        assert_eq!(
            parse_tags(" ui, backend,,ui , docs"),
            ["ui", "backend", "docs"]
        );
    }

    #[test]
    fn same_tags_ignores_order_but_notices_any_change() {
        let v = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(same_tags(&v(&["a", "b"]), &v(&["b", "a"])));
        assert!(!same_tags(&v(&["a"]), &v(&["a", "b"])));
        assert!(!same_tags(&v(&["a", "b"]), &v(&["a"])));
        assert!(!same_tags(&v(&["a", "b"]), &v(&["a", "c"])));
    }

    #[test]
    fn pr_url_patch_sets_a_new_pr_trimmed() {
        assert_eq!(
            pr_url_patch(None, " https://example.com/pr/1 "),
            Some("https://example.com/pr/1".into())
        );
    }

    #[test]
    fn pr_url_patch_clears_a_pr_emptied_in_the_form() {
        assert_eq!(
            pr_url_patch(Some("https://example.com/pr/1"), "  "),
            Some(String::new())
        );
    }

    #[test]
    fn pr_url_patch_is_nothing_when_the_pr_did_not_change() {
        let u = "https://example.com/pr/1";
        assert_eq!(pr_url_patch(Some(u), &format!(" {u}")), None);
        assert_eq!(pr_url_patch(None, ""), None);
        assert_eq!(pr_url_patch(Some(""), " "), None);
    }

    #[test]
    fn task_ids_parse_with_or_without_hash_split_by_commas_or_spaces() {
        assert_eq!(parse_task_ids("#3, 5 #7,3"), (vec![3, 5, 7], vec![]));
        assert_eq!(parse_task_ids("  "), (vec![], vec![]));
    }

    #[test]
    fn task_ids_name_the_tokens_that_are_not_ids() {
        assert_eq!(
            parse_task_ids("3, abc, #0, 4x, #"),
            (
                vec![3],
                vec!["abc".to_string(), "#0".into(), "4x".into(), "#".into()]
            )
        );
    }

    #[test]
    fn task_ids_format_as_the_field_shows_them() {
        assert_eq!(format_task_ids(&[12, 15]), "#12, #15");
        assert_eq!(format_task_ids(&[]), "");
    }

    #[test]
    fn direct_deps_keep_depth_one_nodes_once_done_ones_included() {
        use keitora_surfaces::tasks::TaskStatus;
        let node = |id, depth, status| DepNode {
            id,
            depth,
            title: format!("task {id}"),
            status,
        };
        let tree = [
            node(2, 1, TaskStatus::Done),
            node(3, 1, TaskStatus::Open),
            node(4, 2, TaskStatus::Open),
            node(3, 1, TaskStatus::Open),
        ];
        assert_eq!(direct_deps(&tree), [2, 3]);
    }

    #[test]
    fn dep_changes_split_an_edit_into_edges_to_add_and_remove() {
        assert_eq!(dep_changes(&[1, 2, 3], &[2, 4]), (vec![4], vec![1, 3]));
        assert_eq!(dep_changes(&[1, 2], &[2, 1]), (vec![], vec![]));
    }

    #[test]
    fn current_token_is_the_trimmed_text_after_the_last_comma() {
        assert_eq!(current_token("ui, ba"), "ba");
        assert_eq!(current_token("ui, "), "");
        assert_eq!(current_token("do"), "do");
        assert_eq!(current_token(""), "");
    }

    #[test]
    fn suggestions_list_every_project_tag_for_an_empty_field() {
        assert_eq!(tag_suggestions(&tags(), ""), tags());
    }

    #[test]
    fn suggestions_narrow_by_the_tag_being_typed_case_insensitively() {
        assert_eq!(tag_suggestions(&tags(), "B"), ["backend", "Bug"]);
        assert_eq!(tag_suggestions(&tags(), "ui, do"), ["docs"]);
    }

    #[test]
    fn suggestions_hide_tags_already_entered_whatever_their_case() {
        assert_eq!(tag_suggestions(&tags(), "UI, bug, "), ["backend", "docs"]);
    }

    #[test]
    fn suggestions_still_offer_the_tag_being_typed_even_when_it_matches_exactly() {
        assert_eq!(tag_suggestions(&tags(), "docs"), ["docs"]);
    }

    #[test]
    fn suggestions_are_empty_when_nothing_matches() {
        assert!(tag_suggestions(&tags(), "zzz").is_empty());
    }

    #[test]
    fn apply_tag_replaces_the_tag_being_typed_and_leaves_room_for_the_next() {
        assert_eq!(apply_tag("ui, ba", "backend"), "ui, backend, ");
        assert_eq!(apply_tag("", "docs"), "docs, ");
        assert_eq!(apply_tag("ui,", "docs"), "ui, docs, ");
    }

    #[test]
    fn apply_tag_normalizes_earlier_entries() {
        assert_eq!(apply_tag(" ui ,, bug,d", "docs"), "ui, bug, docs, ");
    }

    #[test]
    fn the_title_is_required_and_trimmed() {
        assert_eq!(validate_title("  Fix it "), Ok("Fix it".to_string()));
        assert_eq!(validate_title("   "), Err("Title is required."));
    }

    #[test]
    fn each_mode_says_what_it_does() {
        assert_eq!(
            (FormMode::New.title(), FormMode::New.submit_label()),
            ("New task", "Create")
        );
        assert_eq!(
            (FormMode::Edit.title(), FormMode::Edit.submit_label()),
            ("Edit task", "Save")
        );
        assert_eq!(
            FormMode::Edit.description(),
            "Update this task's details, tags and dependencies."
        );
        assert_eq!(
            FormMode::New.description(),
            "Create a task in the shared board."
        );
    }
}
