//! What a lane on another machine reads as in the app's rows. The wrappers themselves run
//! against two servers in `tests/remote_surface_fake.rs`.

use super::*;

fn lane(folder: &str, status: Option<&str>, state: HostState, ended: bool) -> LaneView {
    LaneView {
        id: "r-0193a1b2-3fa9c2d4".into(),
        host_id: "host:00000000-0000-7000-8000-000000000001".into(),
        host_label: "host-a".into(),
        folder: folder.into(),
        agent: keitora_tasks::CliKind::Claude,
        pane: None,
        status: status.map(str::to_owned),
        last_seen: Some(1_700_000_000),
        host_state: state,
        ended,
        ended_why: ended.then_some(crate::remote::LANE_ENDED),
        unavailable: &Feature::ALL,
    }
}

#[test]
fn a_lane_is_named_after_its_folder_and_its_own_id() {
    let named = |folder: &str| lane_name(&lane(folder, None, HostState::Connected, false));
    assert_eq!(named("/home/me/proj"), "proj-3fa9");
    assert_eq!(named("/home/me/proj/"), "proj-3fa9");
    assert_eq!(named("C:\\Users\\x\\proj"), "proj-3fa9");
    assert_eq!(named("~"), "~-3fa9");
    assert_eq!(named("/"), "lane-3fa9");
    // The name is a lane address's last part: it holds no separator and no control.
    assert!(!named("/home/me/a\tb").contains('\t'));
    assert!(!named("/home/me/proj").contains('/'));
}

#[test]
fn a_lane_on_a_host_that_does_not_answer_keeps_its_last_status_and_is_not_ended() {
    let seen = lane(
        "/home/me/proj",
        Some("working"),
        HostState::Connected,
        false,
    );
    let row = session_row("@host-a", &seen);
    assert_eq!(row.state, SessionState::Busy);
    assert!(!row.stale);
    assert_eq!(row.agent, Some(AgentPresence::Present));
    assert!(!row.last_heartbeat.is_empty());

    for state in [
        HostState::Unreachable,
        HostState::Reconnecting,
        HostState::IdentityChanged { found: None },
    ] {
        let lost = lane("/home/me/proj", Some("blocked"), state, false);
        let row = session_row("@host-a", &lost);
        assert_eq!(row.state, SessionState::Waiting, "the last known status");
        assert!(row.stale);
        assert_eq!(row.agent, Some(AgentPresence::Present));
        assert!(!worktree_row(&lost).terminated);
    }

    // Only a host that answered says a lane ended.
    let ended = lane("/home/me/proj", Some("idle"), HostState::Connected, true);
    assert_eq!(session_row("@host-a", &ended).state, SessionState::Offline);
    assert!(worktree_row(&ended).terminated);
    assert!(!activity_row("@host-a", &ended).working);
}

#[test]
fn a_lanes_rows_show_the_hosts_folder_and_take_no_dispatch() {
    let l = lane(
        "/home/me/proj",
        Some("working"),
        HostState::Connected,
        false,
    );
    let row = worktree_row(&l);
    assert_eq!(row.path, "/home/me/proj");
    assert_eq!(row.name, "proj-3fa9");
    assert!(!row.dispatch);
    let a = activity_row("@host-a", &l);
    assert!(a.working && a.project == "@host-a" && a.worktree == "proj-3fa9");
}

#[test]
fn a_refusal_names_the_feature_and_the_hosts_disk() {
    for feature in Feature::ALL {
        let message = refusal(feature).message().to_string();
        assert!(message.contains("remote lane"), "{message}");
        assert!(message.contains("host's disk"), "{message}");
    }
    assert_ne!(refusal(Feature::Diff), refusal(Feature::Git));
}

#[test]
fn a_hosts_state_reads_the_same_in_the_rail() {
    assert_eq!(link(&HostState::Connected), HostLink::Connected);
    assert_eq!(link(&HostState::Unreachable), HostLink::Unreachable);
    assert_eq!(
        link(&HostState::IdentityChanged {
            found: Some("id-other".into())
        }),
        HostLink::IdentityChanged {
            found: Some("id-other".into())
        }
    );
}
