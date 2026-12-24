//! Lanes on other machines in the shell: the drawer's Hosts section (each host's state,
//! and adding one or taking a changed identity only after a confirm that says what it
//! means), the host's group in the rail, and what a remote lane refuses with its one line.
//! The machines are the Demo's: nothing is connected to.

use futures::executor::block_on;
use gpui::{px, size};
use keitora_surfaces::hosts::{ADD_HOST_WARNING, REMOTE_LANE_NOTE};
use keitora_surfaces::{HostLink, HostRow, SettingsSection};

use super::*;
use crate::model::View;
use crate::rail::titles::host_subtitle;
use crate::settings::hosts::{ACCEPT, ADD, INTRO, NEW_LANE, REMOVE, TITLE};

const GROUP: &str = "@host-a";
const LANE: &str = "proj-3fa9";

impl Rig {
    fn says(&self, cx: &mut TestAppContext, want: &str) -> bool {
        self.texts(cx).iter().any(|t| t.contains(want))
    }

    fn host(&self, label: &str) -> HostRow {
        let rows = block_on(self.mock.keitora().hosts.hosts_list()).unwrap();
        rows.into_iter().find(|h| h.label == label).unwrap()
    }
}

/// The shell on the Demo's hosts scenario, in a window tall enough for the whole drawer.
fn open_hosts(cx: &mut TestAppContext) -> Rig {
    let window = size(px(1000.), px(super::settings::TALL));
    let r = open_terminals_sized(cx, "hosts", StateFile::memory(), window, |t| {
        Terminals::Mock(t.clone())
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    r.settle(cx);
    r
}

fn open_section(cx: &mut TestAppContext) -> Rig {
    let r = open_hosts(cx);
    r.activate(cx);
    r.open_settings(cx, SettingsSection::General);
    r.settle(cx);
    r
}

#[gpui::test]
fn the_section_lists_each_host_with_its_state_and_what_it_offers(cx: &mut TestAppContext) {
    let r = open_section(cx);
    for want in [
        TITLE,
        INTRO,
        "this-machine",
        "this machine",
        "host-a",
        "connected, 1 lane",
        "host-b",
        "unreachable, 1 lane",
        "host-c",
        "identity changed",
        "host-d",
        "not used",
        "https://host-a.example.com",
    ] {
        assert!(r.says(cx, want), "{want} in {:?}", r.texts(cx));
    }
    // Each row offers only what its state allows.
    assert!(r.exists(cx, ids::settings_host_lane("host-a")));
    assert!(!r.exists(cx, ids::settings_host_remove("host-a")));
    assert!(!r.exists(cx, ids::settings_host_lane("host-b")));
    assert!(r.exists(cx, ids::settings_host_accept("host-c")));
    assert!(r.exists(cx, ids::settings_host_remove("host-c")));
    assert!(r.exists(cx, ids::settings_host_add("host-d")));
    assert!(!r.exists(cx, ids::settings_host_add("this-machine")));
    for label in [ADD, NEW_LANE, ACCEPT, REMOVE] {
        assert!(r.says(cx, label), "{label}");
    }
}

#[gpui::test]
fn a_host_is_added_only_after_the_confirm_that_says_what_it_means(cx: &mut TestAppContext) {
    let r = open_section(cx);
    r.click(cx, ids::settings_host_add("host-d"));
    r.settle(cx);
    assert!(
        r.says(cx, ADD_HOST_WARNING),
        "the warning in {:?}",
        r.texts(cx)
    );
    assert!(!r.host("host-d").used, "nothing is added before the answer");
    r.click(cx, ids::CONFIRM_CANCEL);
    r.settle(cx);
    assert!(!r.host("host-d").used, "cancelled");

    r.click(cx, ids::settings_host_add("host-d"));
    r.settle(cx);
    r.click(cx, ids::CONFIRM_OK);
    r.settle(cx);
    let row = r.host("host-d");
    assert!(row.used && row.link == Some(HostLink::Connected));
    assert!(
        r.exists(cx, ids::settings_host_lane("host-d")),
        "the row follows"
    );
}

#[gpui::test]
fn a_changed_identity_is_taken_only_after_a_confirm_showing_both(cx: &mut TestAppContext) {
    let r = open_section(cx);
    let before = r.host("host-c");
    let old = before.host_id.clone().unwrap();
    let Some(HostLink::IdentityChanged { found: Some(found) }) = before.link.clone() else {
        panic!("{before:?}");
    };
    r.click(cx, ids::settings_host_accept("host-c"));
    r.settle(cx);
    assert!(r.says(cx, &old), "the kept identity in {:?}", r.texts(cx));
    assert!(r.says(cx, &found), "the new identity");
    assert_eq!(r.host("host-c").host_id, Some(old), "not taken yet");
    r.click(cx, ids::CONFIRM_OK);
    r.settle(cx);
    let after = r.host("host-c");
    assert_eq!(after.host_id, Some(found));
    assert_eq!(after.link, Some(HostLink::Connected));
}

#[gpui::test]
fn a_new_lane_asks_for_a_folder_and_an_agent_and_shows_in_the_hosts_group(cx: &mut TestAppContext) {
    let r = open_section(cx);
    r.click(cx, ids::settings_host_lane("host-a"));
    r.settle(cx);
    assert!(r.says(cx, "New lane on host-a"), "{:?}", r.texts(cx));
    assert!(r.says(cx, crate::dialog::remote_lane::LIMITS_NOTE));
    // What the folder and the agent have to be on the host is said before anything opens.
    assert!(r.says(cx, crate::dialog::remote_lane::FOLDER_HINT));
    assert!(r.says(cx, crate::dialog::remote_lane::AGENT_HINT));
    assert!(r.exists(cx, ids::remote_lane_agent("claude")));
    assert!(r.exists(cx, ids::remote_lane_agent("codex")));
    // No folder: nothing opens.
    r.click(cx, ids::REMOTE_LANE_OK);
    r.settle(cx);
    assert_eq!(r.host("host-a").lanes, 1);
    r.type_text(cx, "/home/me/other-proj");
    r.click(cx, ids::REMOTE_LANE_OK);
    r.settle(cx);
    assert_eq!(r.host("host-a").lanes, 2);
    assert!(!r.exists(cx, ids::REMOTE_LANE_OK), "the dialog closed");
    assert!(r.says(cx, "connected, 2 lanes"), "{:?}", r.texts(cx));
}

#[gpui::test]
fn a_hosts_group_says_how_the_host_stands(cx: &mut TestAppContext) {
    let r = open_hosts(cx);
    let paths: Vec<(String, String)> = cx.read(|cx| {
        let props = r.model.read(cx).store().props();
        (props.iter())
            .map(|p| (p.group.key.to_string(), p.path.clone()))
            .collect()
    });
    for (key, link) in [
        (GROUP, HostLink::Connected),
        ("@host-b", HostLink::Unreachable),
    ] {
        let want = (key.to_string(), host_subtitle(&link));
        assert!(paths.contains(&want), "{want:?} in {paths:?}");
    }
    // A project's group still shows its folder.
    assert!(paths
        .iter()
        .any(|(k, p)| k == "my-game" && p.contains("my-game")));
    // The lane of the host that does not answer is still there, as it was last seen.
    let group = |cx: &mut TestAppContext, key: &str| {
        cx.read(|cx| r.model.read(cx).store().group(key).cloned())
            .expect("the host's group")
    };
    let down = group(cx, "@host-b");
    assert_eq!(down.lanes.len(), 1);
    assert!(down.lanes[0].stale, "greyed");
    assert!(!group(cx, GROUP).lanes[0].stale);
}

#[gpui::test]
fn a_remote_lane_says_what_it_is_and_opens_no_diff(cx: &mut TestAppContext) {
    let r = open_hosts(cx);
    r.activate(cx);
    assert!(!r.exists(cx, ids::CRUMB_REMOTE), "a project's lane");
    let model = r.model.clone();
    r.act(cx, |_, cx| {
        model.update(cx, |m, cx| m.select_lane(GROUP, LANE, cx))
    });
    r.settle(cx);
    let target = cx.read(|cx| r.model.read(cx).store().focus_target());
    assert_eq!(target.project.as_deref(), Some(GROUP));
    assert_eq!(target.worktree.as_deref(), Some(LANE));
    assert!(r.exists(cx, ids::CRUMB_REMOTE));
    assert!(r.says(cx, REMOTE_LANE_NOTE));

    let shell = r.shell.clone();
    r.act(cx, |w, cx| {
        shell.update(cx, |s, cx| s.open_diff(GROUP, LANE, w, cx))
    });
    r.settle(cx);
    assert!(cx.read(|cx| r.shell.read(cx).diff().is_none()));
    assert!(!r.exists(cx, ids::DIFF_OVERLAY));
    assert_eq!(r.mock.diff_watchers(GROUP, LANE), 0, "nothing was read");
    let notice = r.notice(cx).expect("the line saying why");
    assert!(notice.body.contains("remote lane"), "{}", notice.body);
    assert!(notice.body.contains("host's disk"), "{}", notice.body);
}

#[gpui::test]
fn a_remote_lane_draws_no_folder_shell_or_diff_button(cx: &mut TestAppContext) {
    let r = open_hosts(cx);
    r.activate(cx);
    // A project's lane has all three.
    assert!(r.exists(cx, ids::lane_diff("my-game", "main")));
    for id in [
        ids::lane_folder(GROUP, LANE),
        ids::lane_shell(GROUP, LANE),
        ids::lane_diff(GROUP, LANE),
        ids::lane_diff("@host-b", LANE),
    ] {
        assert!(!r.exists(cx, id.clone()), "{id} is drawn");
    }
}

#[gpui::test]
fn a_lane_is_greyed_only_while_its_host_does_not_answer(cx: &mut TestAppContext) {
    use crate::group::last_seen_only;
    let r = open_hosts(cx);
    let lane = |cx: &mut TestAppContext, key: &str| {
        cx.read(|cx| r.model.read(cx).store().group(key).cloned())
            .expect("the group")
            .lanes[0]
            .clone()
    };
    let down = lane(cx, "@host-b");
    assert!(last_seen_only("@host-b", &down));
    assert!(!last_seen_only(GROUP, &lane(cx, GROUP)));
    // A project's stale lane keeps the look it always had.
    assert!(!last_seen_only("proj", &down));
}

#[gpui::test]
fn the_drawer_says_a_host_has_no_project_settings(cx: &mut TestAppContext) {
    use crate::settings::{HOST_PROJECT_NOTE, HOST_PROJECT_TITLE};
    let r = open_hosts(cx);
    r.activate(cx);
    r.open_settings(cx, SettingsSection::General);
    r.settle(cx);
    assert!(
        !r.exists(cx, ids::SETTINGS_HOST_PROJECT),
        "a project is active"
    );
    assert!(r.exists(cx, ids::SETTINGS_SAVE_PROJECT));
    let model = r.model.clone();
    r.act(cx, |_, cx| {
        model.update(cx, |m, cx| m.select_lane(GROUP, LANE, cx))
    });
    r.settle(cx);
    assert!(r.exists(cx, ids::SETTINGS_HOST_PROJECT));
    assert!(r.says(cx, HOST_PROJECT_NOTE), "{:?}", r.texts(cx));
    assert!(r.says(cx, HOST_PROJECT_TITLE));
    assert!(
        !r.exists(cx, ids::SETTINGS_SAVE_PROJECT),
        "no project's settings are offered for a host"
    );
}

#[gpui::test]
fn the_board_says_a_hosts_group_has_no_task_store_here(cx: &mut TestAppContext) {
    let r = open_hosts(cx);
    r.activate(cx);
    let shell = r.shell.clone();
    r.act(cx, |w, cx| {
        shell.update(cx, |s, cx| s.set_view(View::Board, w, cx))
    });
    r.settle(cx);
    assert!(r.exists(cx, ids::BOARD_REGION), "a project's board");
    assert!(!r.exists(cx, ids::BOARD_REMOTE));
    let model = r.model.clone();
    r.act(cx, |_, cx| {
        model.update(cx, |m, cx| m.select_lane(GROUP, LANE, cx))
    });
    r.act(cx, |w, cx| {
        shell.update(cx, |s, cx| s.set_view(View::Board, w, cx))
    });
    r.settle(cx);
    assert!(r.exists(cx, ids::BOARD_REMOTE), "{:?}", r.texts(cx));
    assert!(!r.exists(cx, ids::BOARD_REGION));
    let why = crate::focus::pane::remote_refusal(keitora_live::remote::Feature::TaskStore);
    assert!(r.says(cx, &why), "{why} in {:?}", r.texts(cx));
}

#[gpui::test]
fn the_section_presses_only_what_a_row_offers(cx: &mut TestAppContext) {
    use crate::settings::hosts::RowAction;
    let r = open_section(cx);
    let section = cx.read(|cx| {
        let drawer = r.shell.read(cx).settings_drawer().expect("the drawer");
        drawer.read(cx).hosts().clone()
    });
    let press = |cx: &mut TestAppContext, label: &'static str, action| {
        let section = section.clone();
        let mut out = Ok(());
        r.act(cx, |w, cx| {
            out = section.update(cx, |s, cx| s.press(label, action, w, cx));
        });
        r.settle(cx);
        out
    };
    // What the row does not offer is refused, and nothing opens.
    assert!(press(cx, "host-b", RowAction::NewLane).is_err());
    assert!(press(cx, "host-a", RowAction::Remove).is_err());
    assert!(press(cx, "host-z", RowAction::Add).is_err());
    assert!(!r.exists(cx, ids::CONFIRM_OK));
    // What it offers goes the button's way: the confirm first.
    assert_eq!(press(cx, "host-d", RowAction::Add), Ok(()));
    assert!(r.says(cx, ADD_HOST_WARNING));
    assert!(!r.host("host-d").used, "not before the confirm");
    r.click(cx, ids::CONFIRM_OK);
    r.settle(cx);
    assert!(r.host("host-d").used);
    assert!(cx.read(|cx| section.read(cx).rows().is_some_and(|rows| rows.len() >= 4)));
    assert!(cx.read(|cx| section.read(cx).error().is_none()));
}

#[gpui::test]
fn a_folder_the_host_does_not_have_is_said_in_the_dialog_and_opens_nothing(
    cx: &mut TestAppContext,
) {
    let r = open_section(cx);
    r.click(cx, ids::settings_host_lane("host-a"));
    r.settle(cx);
    r.type_text(cx, "/home/me/gone");
    r.click(cx, ids::REMOTE_LANE_OK);
    r.settle(cx);
    assert!(r.exists(cx, ids::REMOTE_LANE_ERROR), "{:?}", r.texts(cx));
    assert!(r.says(cx, "/home/me/gone does not exist on the host"));
    assert!(r.exists(cx, ids::REMOTE_LANE_OK), "the dialog stays open");
    assert_eq!(r.host("host-a").lanes, 1, "no lane was added");
}

// A host's group is no project: the drawer's Active project select does not offer it, a new
// task cannot be given to it, and its menu does not remove it as a project.
#[gpui::test]
fn a_hosts_group_is_offered_nowhere_a_project_is_picked(cx: &mut TestAppContext) {
    let r = open_section(cx);
    let rail: Vec<String> = cx.read(|cx| {
        let store = r.model.read(cx).store();
        store.keys().map(str::to_string).collect()
    });
    assert!(rail.iter().any(|k| k == GROUP), "{rail:?}");
    let drawer = r.drawer(cx).expect("the drawer is open");
    let offered = cx.read(|cx| drawer.read(cx).form().read(cx).active_choices());
    assert!(!offered.is_empty());
    assert!(offered.iter().all(|k| !k.starts_with('@')), "{offered:?}");
    assert_eq!(
        keitora_surfaces::rules::project_keys(rail.iter().map(String::as_str)),
        offered
    );
    assert_eq!(
        keitora_surfaces::rules::remove_project_refusal(GROUP, Some("my-game")).as_deref(),
        Some(keitora_surfaces::rules::REMOVE_HOST_GROUP)
    );
}
