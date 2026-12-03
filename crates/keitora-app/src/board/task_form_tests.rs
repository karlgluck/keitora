//! The task form, opened from the board's "+ New", a project's rail menu and the
//! inspector's Edit, on the mock's `normal` board.

use gpui::TestAppContext;
use keitora_demo::{Action, ActionKind};
use keitora_surfaces::tasks::{Priority, TaskUpdatePatch};

use super::tests::{open, Rig};
use crate::focus::View;
use crate::ids;
use crate::rail::menus::ProjectMenuItem;

impl Rig {
    fn new_form(&self, cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        self.click(cx, ids::BOARD_NEW);
        assert!(self.exists(cx, ids::TASK_FORM_SUBMIT));
    }

    fn form_open(&self, cx: &mut TestAppContext) -> bool {
        self.exists(cx, ids::TASK_FORM_SUBMIT)
    }

    fn shows_text(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.texts(cx).iter().any(|t| t == text)
    }

    /// Put the focus in the tags field.
    fn focus_tags(&self, cx: &mut TestAppContext) {
        self.click(cx, ids::TASK_FORM_TAGS_INPUT);
    }
}

#[gpui::test]
fn the_new_form_reads_as_react_s(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    for t in [
        "New task",
        "Create a task on my-game's board.",
        "Project",
        "Title",
        "Priority",
        "Tags",
        "PR",
        "Description",
        "Cancel",
        "Create",
    ] {
        assert!(r.shows_text(cx, t), "{t}");
    }
}

#[gpui::test]
fn a_title_is_required(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.mock.clear_log();
    r.type_text(cx, "   ");
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert!(r.shows_text(cx, "Title is required."));
    assert!(r.form_open(cx));
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn enter_never_submits(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.mock.clear_log();
    // The title has the focus.
    r.type_text(cx, "Write the patch notes");
    r.press(cx, "enter");
    assert!(r.form_open(cx));
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn a_new_task_is_created_trimmed_with_its_tags(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.mock.clear_log();
    r.type_text(cx, "  Write the patch notes ");
    r.focus_tags(cx);
    r.type_text(cx, "docs, polish");
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert_eq!(
        r.actions(),
        [Action::TaskNew {
            project: None,
            title: "Write the patch notes".into(),
            description: String::new(),
            priority: Priority::Normal,
            tags: vec!["docs".into(), "polish".into()],
        }]
    );
    assert!(!r.form_open(cx), "saved: it closes");
    assert!(r.exists(cx, ids::card(25)), "the board shows the new card");
}

#[gpui::test]
fn the_tags_field_offers_the_project_s_tags(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Tag it");
    r.focus_tags(cx);
    // A click in the field opens the list with every tag.
    assert!(r.exists(cx, ids::TASK_FORM_TAG_LIST));
    assert!(r.exists(cx, ids::task_form_tag("accessibility")));
    // Typing narrows it and highlights the first; Enter picks it, and the list stays.
    r.type_text(cx, "bu");
    assert!(r.exists(cx, ids::task_form_tag("bug")));
    assert!(r.exists(cx, ids::task_form_tag("build")));
    assert!(!r.exists(cx, ids::task_form_tag("accessibility")));
    r.press(cx, "enter");
    assert!(r.form_open(cx), "Enter picked, not submitted");
    assert!(r.exists(cx, ids::TASK_FORM_TAG_LIST));
    assert!(
        !r.exists(cx, ids::task_form_tag("bug")),
        "a picked tag isn't offered again"
    );
    // Down then Enter picks the first remaining; a click picks another.
    r.press(cx, "down");
    r.press(cx, "enter");
    r.click(cx, ids::task_form_tag("docs"));
    assert!(
        r.exists(cx, ids::TASK_FORM_TAG_LIST),
        "still open after a click"
    );
    // Escape closes the list first, then the dialog.
    r.press(cx, "escape");
    assert!(!r.exists(cx, ids::TASK_FORM_TAG_LIST));
    assert!(r.form_open(cx));
    r.type_text(cx, "x");
    r.mock.clear_log();
    r.press(cx, "escape");
    r.press(cx, "escape");
    assert!(!r.form_open(cx));
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn picked_tags_are_what_the_task_gets(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Tag it");
    r.focus_tags(cx);
    r.type_text(cx, "bu");
    // "bug" sorts before "build": Enter takes the first match.
    r.press(cx, "enter");
    r.type_text(cx, "pe");
    r.click(cx, ids::task_form_tag("perf"));
    // The list stays for the next tag; close it to reach the button under it.
    r.press(cx, "escape");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { tags, .. }] => assert_eq!(tags, &["bug", "perf"]),
        a => panic!("{a:?}"),
    }
}

#[gpui::test]
fn the_priority_is_picked_from_a_list(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Urgent thing");
    r.click(cx, ids::TASK_FORM_PRIORITY);
    // normal → high → urgent.
    r.press(cx, "down");
    r.press(cx, "down");
    r.press(cx, "enter");
    assert!(r.form_open(cx), "Enter in the list never submits");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { priority, .. }] => assert_eq!(*priority, Priority::Urgent),
        a => panic!("{a:?}"),
    }
}

#[gpui::test]
fn a_refused_save_shows_inline_and_keeps_the_form(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Write the patch notes");
    r.mock.fail_next(ActionKind::TaskNew);
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert!(r.exists(cx, ids::TASK_FORM_ERROR));
    assert!(r.shows_text(cx, "injected failure: TaskNew"));
    assert!(r.form_open(cx));
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert!(!r.form_open(cx));
}

#[gpui::test]
fn cancel_and_escape_create_nothing(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.mock.clear_log();
    r.new_form(cx);
    r.type_text(cx, "Never mind");
    r.click(cx, ids::TASK_FORM_CANCEL);
    assert!(!r.form_open(cx));
    r.new_form(cx);
    // A fresh form each time.
    assert!(!r.shows_text(cx, "Never mind"));
    r.press(cx, "escape");
    assert!(!r.form_open(cx));
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn edit_saves_the_title_priority_and_description(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    cx.update(|cx| cx.set_reduce_motion(true));
    r.click(cx, ids::card(21));
    r.click(cx, ids::INSPECTOR_EDIT);
    assert!(r.form_open(cx));
    for t in [
        "Edit task",
        "Update this task's details, tags and dependencies.",
        "Tags",
        "Blocked by",
        "Save",
    ] {
        assert!(r.shows_text(cx, t), "{t}");
    }
    // The title is filled in; add to its end.
    r.press(cx, "end");
    r.type_text(cx, " now");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert_eq!(
        r.actions(),
        [Action::TaskUpdate {
            project: None,
            id: 21,
            patch: TaskUpdatePatch {
                title: Some("Ship the level-load hotfix now".into()),
                description: Some(
                    "Land the fix behind the crash on level load.\nCheck the save slots after."
                        .into()
                ),
                priority: Some(Priority::High),
                ..Default::default()
            },
        }]
    );
    assert!(!r.form_open(cx));
    assert!(r.shows_text(cx, "Ship the level-load hotfix now"));
    assert!(r.shows_text(cx, "title, description, priority"));
}

#[gpui::test]
fn the_description_takes_enter_as_a_newline(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Notes");
    r.click(cx, ids::TASK_FORM_DESCRIPTION);
    r.type_text(cx, "one");
    r.press(cx, "enter");
    r.type_text(cx, "two");
    assert!(r.form_open(cx));
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { description, .. }] => assert_eq!(description, "one\ntwo"),
        a => panic!("{a:?}"),
    }
}

impl Rig {
    /// Open the Edit form on task `id` from the inspector.
    fn edit_form(&self, cx: &mut TestAppContext, id: i64) {
        cx.update(|cx| cx.set_reduce_motion(true));
        self.click(cx, ids::card(id));
        self.click(cx, ids::INSPECTOR_EDIT);
        assert!(self.form_open(cx));
    }

    /// Clear the field under `id` (clicked for the focus) and type `text` into it.
    fn retype(&self, cx: &mut TestAppContext, id: &'static str, text: &str) {
        self.click(cx, id);
        self.press(cx, "end");
        for _ in 0..40 {
            self.press(cx, "backspace");
        }
        self.type_text(cx, text);
    }
}

#[gpui::test]
fn edit_fills_in_the_task_s_tags_and_blockers(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.edit_form(cx, 21);
    assert!(r.exists(cx, ids::TASK_FORM_BLOCKED_BY));
    // Seeded with its tags and its blocker: saving untouched leaves both alone.
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskUpdate { id: 21, patch, .. }] => assert_eq!(patch.tags, None),
        a => panic!("{a:?}"),
    }
}

#[gpui::test]
fn edit_saves_new_tags_and_swaps_a_blocker_removals_first(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.edit_form(cx, 21);
    r.retype(cx, ids::TASK_FORM_TAGS_INPUT, "bug, ui");
    r.press(cx, "escape");
    r.retype(cx, ids::TASK_FORM_BLOCKED_BY_INPUT, "#17 20");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    let acts = r.actions();
    match acts.as_slice() {
        [Action::TaskUpdate { id: 21, patch, .. }, rest @ ..] => {
            assert_eq!(patch.tags, Some(vec!["bug".into(), "ui".into()]));
            assert_eq!(
                rest,
                [
                    Action::TaskRemoveDep {
                        id: 21,
                        depends_on: 18
                    },
                    Action::TaskAddDep {
                        id: 21,
                        depends_on: 17
                    },
                    Action::TaskAddDep {
                        id: 21,
                        depends_on: 20
                    },
                ]
            );
        }
        a => panic!("{a:?}"),
    }
    assert!(!r.form_open(cx));
}

#[gpui::test]
fn edit_names_a_blocker_that_is_not_a_task_id(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.edit_form(cx, 21);
    r.retype(cx, ids::TASK_FORM_BLOCKED_BY_INPUT, "#18, abc");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert!(r.shows_text(cx, "Not a task id: abc"));
    assert!(r.form_open(cx));
    assert_eq!(r.actions(), []);
}

#[gpui::test]
fn edit_shows_a_refused_cycle_and_stays_open(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    // 18 is what 21 waits on: 18 waiting on 21 closes a loop.
    r.edit_form(cx, 18);
    r.retype(cx, ids::TASK_FORM_BLOCKED_BY_INPUT, "21");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    assert!(r.form_open(cx));
    assert!(r.shows_text(cx, "adding this dependency would create a cycle"));
    let kinds: Vec<_> = r.actions().iter().map(Action::kind).collect();
    assert_eq!(
        kinds,
        [
            ActionKind::TaskUpdate,
            ActionKind::TaskRemoveDep,
            ActionKind::TaskAddDep
        ]
    );
}

#[gpui::test]
fn a_new_task_with_a_pr_is_created_then_given_it(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.mock.clear_log();
    r.type_text(cx, "Review the patch");
    r.click(cx, ids::TASK_FORM_PR_INPUT);
    r.type_text(cx, " https://example.com/pr/7 ");
    r.click(cx, ids::TASK_FORM_SUBMIT);
    let acts = r.actions();
    match acts.as_slice() {
        [Action::TaskNew { title, .. }, Action::TaskUpdate { id: 25, patch, .. }] => {
            assert_eq!(title, "Review the patch");
            assert_eq!(
                *patch,
                TaskUpdatePatch {
                    pr_url: Some("https://example.com/pr/7".into()),
                    ..Default::default()
                }
            );
        }
        a => panic!("{a:?}"),
    }
    assert!(!r.form_open(cx));
}

#[gpui::test]
fn a_new_task_without_a_pr_is_only_created(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.mock.clear_log();
    r.type_text(cx, "No link");
    r.click(cx, ids::TASK_FORM_SUBMIT);
    let kinds: Vec<_> = r.actions().iter().map(Action::kind).collect();
    assert_eq!(kinds, [ActionKind::TaskNew]);
}

#[gpui::test]
fn edit_sets_then_clears_the_task_s_pr(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.edit_form(cx, 21);
    // None yet: saving untouched leaves it alone.
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskUpdate { id: 21, patch, .. }] => assert_eq!(patch.pr_url, None),
        a => panic!("{a:?}"),
    }
    r.edit_form(cx, 21);
    r.retype(cx, ids::TASK_FORM_PR_INPUT, "https://example.com/pr/9");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskUpdate { id: 21, patch, .. }] => {
            assert_eq!(patch.pr_url.as_deref(), Some("https://example.com/pr/9"))
        }
        a => panic!("{a:?}"),
    }
    // The form opens on it; emptying the field clears it.
    r.edit_form(cx, 21);
    r.retype(cx, ids::TASK_FORM_PR_INPUT, "");
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskUpdate { id: 21, patch, .. }] => assert_eq!(patch.pr_url.as_deref(), Some("")),
        a => panic!("{a:?}"),
    }
}

#[gpui::test]
fn a_task_goes_to_the_project_picked_in_the_form(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    r.new_form(cx);
    r.type_text(cx, "Bump the shared dep");
    // my-game → shared-tools, the next project in rail order.
    r.click(cx, ids::TASK_FORM_PROJECT);
    r.press(cx, "down");
    r.press(cx, "enter");
    assert!(r.form_open(cx), "Enter in the list never submits");
    assert!(r.shows_text(cx, "Create a task on shared-tools's board."));
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { project, title, .. }] => {
            assert_eq!(project.as_deref(), Some("shared-tools"));
            assert_eq!(title, "Bump the shared dep");
        }
        a => panic!("{a:?}"),
    }
    assert!(!r.form_open(cx));
}

#[gpui::test]
fn a_project_menu_s_new_task_opens_the_form_on_that_project(cx: &mut TestAppContext) {
    let r = open(cx, View::Board);
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update(|cx| {
        r.rail.update(cx, |v, cx| {
            v.pick_project_item("other-proj", ProjectMenuItem::NewTask, cx)
        })
    });
    cx.run_until_parked();
    assert!(r.form_open(cx));
    assert!(r.shows_text(cx, "Create a task on other-proj's board."));
    assert_eq!(r.view(cx), View::Board, "no switch");
    r.mock.clear_log();
    r.type_text(cx, "Wire in the new API");
    r.click(cx, ids::TASK_FORM_PR_INPUT);
    r.type_text(cx, "https://example.com/pr/9");
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { project: p1, .. }, Action::TaskUpdate { project: p2, .. }] => {
            assert_eq!(p1.as_deref(), Some("other-proj"));
            assert_eq!(p2.as_deref(), Some("other-proj"));
        }
        a => panic!("{a:?}"),
    }
    assert!(!r.form_open(cx));
    assert!(
        r.texts(cx)
            .iter()
            .any(|t| t.starts_with("Created #") && t.ends_with(" in other-proj")),
        "the task that went elsewhere is toasted"
    );
}

#[gpui::test]
fn auto_title_writes_the_title_from_the_description(cx: &mut TestAppContext) {
    use crate::dialog::task_form::{AUTO_TITLE, AUTO_TITLE_BUSY};
    let r = open(cx, View::Board);
    r.new_form(cx);
    assert!(r.shows_text(cx, AUTO_TITLE));
    r.mock.clear_log();
    // Off until the description has text.
    r.click(cx, ids::TASK_FORM_AUTO_TITLE);
    assert_eq!(r.actions(), []);
    r.click(cx, ids::TASK_FORM_DESCRIPTION);
    r.type_text(cx, "Fix the login bug.");
    r.press(cx, "enter");
    r.type_text(cx, "It drops the session.");
    r.click(cx, ids::TASK_FORM_AUTO_TITLE);
    assert!(!r.shows_text(cx, AUTO_TITLE_BUSY), "settled");
    assert_eq!(
        r.actions(),
        [Action::TaskSuggestTitle {
            description: "Fix the login bug.\nIt drops the session.".into()
        }]
    );
    r.mock.clear_log();
    r.click(cx, ids::TASK_FORM_SUBMIT);
    match r.actions().as_slice() {
        [Action::TaskNew { title, .. }] => assert_eq!(title, "Fix the login bug"),
        a => panic!("{a:?}"),
    }
}
