//! A lane on another machine, end to end, with no other machine: this machine's rex server
//! and the host's are two `keitora_rex::fake::FakeRex` in this process, the host's on the
//! loopback over TLS with a certificate of its own. Nothing here reaches a real rex server or
//! any address but the loopback.
//!
//! The agent on the "host" is this binary, which the host's shell finds under the name
//! `claude`. Started that way it runs its tests as the pane's program: all but the stand-in
//! agent then return at once.

mod rex_flow;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use keitora_live::remote::{
    store, Feature, HostState, LaneView, RemoteHosts, RemoteTuning, LANE_ENDED_SERVER_RESTARTED,
};
use keitora_live::sessions::{HostError, PaneIo, PaneKey, SessionHost};
use keitora_rex::fake::FakeRex;
use keitora_tasks::CliKind;
use keitora_term::stream::{Link, LinkMsg, PaneId, Size, StreamPort};
use rex_flow::{in_a_pane, stand_in_var, wait_for, Wiring};
use serde_json::json;

const FOLDER: &str = "/home/me/proj";

#[test]
fn stand_in_agent() {
    rex_flow::stand_in_agent();
}

/// A rex server standing for another machine's: on the loopback over TLS, with `claude` on
/// its "PATH".
fn machine(port: u16) -> FakeRex {
    let server = wait_for("the host's port", || FakeRex::start_tls(port).ok());
    let exe = std::env::current_exe().unwrap();
    let (name, value) = stand_in_var(Wiring::Pipes);
    server.set_command("claude", exe.to_str().unwrap(), &[], &[(&name, &value)]);
    server
}

/// Makes `local`'s host list name `host` as `label`.
fn list(local: &FakeRex, label: &str, host: &FakeRex) {
    local.set_hosts(vec![
        json!({"id": "host:00000000-0000-7000-8000-000000000001",
        "label": label, "endpoints": [host.address()]}),
    ]);
}

fn quick() -> RemoteTuning {
    RemoteTuning {
        call_wait: Duration::from_secs(20),
        probe_wait: Duration::from_millis(1500),
        reconnect_grace: Duration::from_millis(1500),
    }
}

fn open(home: &Path, local: &FakeRex) -> Arc<RemoteHosts> {
    Arc::new(RemoteHosts::open_with(home, local.endpoint().clone(), quick()).unwrap())
}

/// Looks until the home's only lane is as `ready` wants it.
fn lane_when(hosts: &RemoteHosts, what: &str, ready: impl Fn(&LaneView) -> bool) -> LaneView {
    wait_for(what, || {
        hosts.refresh();
        hosts.lanes().into_iter().next().filter(|lane| ready(lane))
    })
}

fn output_with(link: &dyn Link, seen: &mut String, text: &str) {
    while !seen.contains(text) {
        match link.recv() {
            Ok(LinkMsg::Bytes { bytes, .. }) => seen.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(LinkMsg::Ended(why)) => panic!("ended ({why:?}) before `{text}`: {seen:?}"),
            Ok(_) => {}
            Err(e) => panic!("{e:?} before `{text}`: {seen:?}"),
        }
    }
}

// A host is added by the user's own call, a lane is opened in a folder on it, its agent's
// status is seen, it is typed into and shown through the router, and closing it ends its
// session on the host. This machine's own server gets no session of it.
#[test]
fn a_remote_lane_is_launched_seen_typed_into_shown_and_closed() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let hosts = open(home.path(), &local);

    let shown = hosts.hosts().unwrap();
    assert_eq!(shown.len(), 2);
    assert!(shown[0].local && shown[0].host_id == Some(local.host_id()));
    assert_eq!(shown[1].label, "host-a");
    assert!(!shown[1].used && shown[1].state.is_none());
    assert_eq!(shown[1].endpoint, Some(host.address()));
    // Nothing was asked of the host yet: listing a host connects to nothing.
    assert_eq!(host.clients(), 0);

    let added = hosts.add_host("HOST-A").unwrap();
    assert_eq!(added.host_id, Some(host.host_id()));
    assert_eq!(added.state, Some(HostState::Connected));
    assert!(hosts.add_host("host-a").is_err(), "added twice");

    let made = hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    assert_eq!(made.folder, FOLDER);
    assert_eq!(made.host_label, "host-a");
    assert_eq!(made.unavailable, &Feature::ALL);
    let labels = host.labels();
    assert_eq!(labels.len(), 1);
    assert!(
        labels[0].starts_with("keitora/r") && labels[0].ends_with("/proj"),
        "{labels:?}"
    );
    assert!(local.labels().is_empty());

    let lane = lane_when(&hosts, "the agent at work", |l| {
        l.status.as_deref() == Some("working")
    });
    assert_eq!(lane.host_state, HostState::Connected);
    assert!(lane.last_seen.is_some() && !lane.ended);
    let pane = lane.pane.clone().unwrap();
    assert!(pane
        .pane_id
        .starts_with(&format!("{}|session:", host.host_id())));

    let router = hosts.router(None);
    let link = router
        .open(&PaneId(pane.terminal_id.clone()), Size::new(100, 30), 500)
        .unwrap();
    let mut seen = String::new();
    router.send_text(&pane, "hello").unwrap();
    router.send_keys(&pane, PaneKey::Enter).unwrap();
    output_with(&*link, &mut seen, "got <hello>");
    lane_when(&hosts, "the agent waiting", |l| {
        l.status.as_deref() == Some("idle")
    });
    assert!(router.read(&pane, 50).unwrap().contains("got <hello>"));
    let agents = router.agents().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].pane_id, pane.pane_id);
    assert_eq!(agents[0].agent.as_deref(), Some("claude"));
    assert_eq!(router.list().unwrap(), std::slice::from_ref(&pane));
    // A path of this machine's is never run on the host.
    let run = router.run_agent(&pane, Path::new("/usr/bin/claude"), Default::default());
    assert!(matches!(run, Err(HostError::Refused(_))), "{run:?}");

    // The host cannot be dropped while its lane runs.
    assert!(hosts.remove_host(&host.host_id()).is_err());
    hosts.close_lane(&lane.id).unwrap();
    assert!(host.labels().is_empty());
    assert!(hosts.lanes().is_empty());
    hosts.remove_host(&host.host_id()).unwrap();
    let kept = store::load(&home.path().join(store::STORE_FILE)).unwrap();
    assert!(kept.hosts.is_empty() && kept.lanes.is_empty());
}

// A network that drops does not end a lane or make a second one, and the next run of the app
// finds the lane again from the home's file and goes on with it.
#[test]
fn a_lane_outlives_dropped_connections_and_the_apps_restart() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let hosts = open(home.path(), &local);
    hosts.add_host("host-a").unwrap();
    let made = hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    lane_when(&hosts, "the agent at work", |l| {
        l.status.as_deref() == Some("working")
    });

    host.drop_links();
    let lane = lane_when(&hosts, "the host again", |l| {
        l.host_state == HostState::Connected
    });
    assert!(!lane.ended);
    assert_eq!(host.labels().len(), 1);
    let pane = lane.pane.clone().unwrap();
    let router = hosts.router(None);
    router.send_text(&pane, "one").unwrap();
    router.send_keys(&pane, PaneKey::Enter).unwrap();
    lane_when(&hosts, "the agent waiting", |l| {
        l.status.as_deref() == Some("idle")
    });
    drop(router);
    drop(hosts);

    // The next run: nothing is connected until it looks, and the lane is as it was left.
    let hosts = open(home.path(), &local);
    let before = hosts.lanes();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].id, made.id);
    assert_eq!(before[0].pane, Some(pane.clone()));
    assert_eq!(before[0].status.as_deref(), Some("idle"));
    let lane = lane_when(&hosts, "the host on the next run", |l| {
        l.host_state == HostState::Connected
    });
    assert!(!lane.ended);
    let router = hosts.router(None);
    assert_eq!(
        router.adopt(std::slice::from_ref(&pane)).unwrap(),
        std::slice::from_ref(&pane)
    );
    router.send_text(&pane, "work").unwrap();
    router.send_keys(&pane, PaneKey::Enter).unwrap();
    lane_when(&hosts, "the agent at work again", |l| {
        l.status.as_deref() == Some("working")
    });
    assert_eq!(host.labels().len(), 1);
    hosts.close_lane(&lane.id).unwrap();
}

// A host that stops answering is reconnecting, then unreachable, and its lane stays in the
// list with the status it last had: it is never called ended, because nobody said so.
#[test]
fn a_host_that_stops_answering_keeps_its_lane_and_its_last_status() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    // A long grace: only a refusal brings "unreachable" before it has passed.
    let tuning = RemoteTuning {
        reconnect_grace: Duration::from_secs(60),
        ..quick()
    };
    let hosts =
        Arc::new(RemoteHosts::open_with(home.path(), local.endpoint().clone(), tuning).unwrap());
    hosts.add_host("host-a").unwrap();
    let host_id = host.host_id();
    hosts
        .create_lane(&host_id, FOLDER, CliKind::Claude)
        .unwrap();
    let seen = lane_when(&hosts, "the agent at work", |l| {
        l.status.as_deref() == Some("working")
    });
    let pane = seen.pane.clone().unwrap();

    // Its server gone, the machine refuses the connection: nothing to wait for, so it is
    // out of reach well inside the time a silent host is given.
    drop(host);
    let gone = Instant::now();
    let lane = lane_when(&hosts, "the host out of reach", |l| {
        l.host_state == HostState::Unreachable
    });
    // Windows takes a couple of seconds to refuse a loopback connection, once per address.
    assert!(
        gone.elapsed() < Duration::from_secs(15),
        "{:?}",
        gone.elapsed()
    );
    assert!(!lane.ended);
    assert_eq!(lane.status.as_deref(), Some("working"));
    assert_eq!(lane.last_seen, seen.last_seen.max(lane.last_seen));
    assert!(lane.last_seen.is_some());
    let router = hosts.router(None);
    assert_eq!(router.list().unwrap(), std::slice::from_ref(&pane));
    let agents = router.agents().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].agent_status, "working");
    assert_eq!(router.adopt(&[pane]).unwrap().len(), 1);
    // It cannot be ended from here, and is not forgotten for the trying.
    assert!(hosts.close_lane(&lane.id).is_err());
    assert!(hosts
        .create_lane(&host_id, FOLDER, CliKind::Claude)
        .is_err());
    assert_eq!(hosts.lanes().len(), 1);
    let shown = hosts.hosts().unwrap();
    assert_eq!(shown[1].state, Some(HostState::Unreachable));
}

// A host whose network swallows everything reads as reconnecting within the wait of one
// question, though its connection is still open, and as unreachable only once the time a
// dropped connection takes to come back has passed. Its lane is kept throughout, and the
// host is connected again when the network is.
#[test]
fn a_silent_host_reads_as_reconnecting_and_then_as_unreachable() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let tuning = RemoteTuning {
        call_wait: Duration::from_secs(20),
        probe_wait: Duration::from_millis(500),
        reconnect_grace: Duration::from_secs(3),
    };
    let hosts =
        Arc::new(RemoteHosts::open_with(home.path(), local.endpoint().clone(), tuning).unwrap());
    hosts.add_host("host-a").unwrap();
    hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    lane_when(&hosts, "the agent at work", |l| {
        l.host_state == HostState::Connected && l.status.as_deref() == Some("working")
    });

    host.set_silent(true);
    let silent = Instant::now();
    hosts.refresh();
    let lane = hosts.lanes().remove(0);
    assert_eq!(lane.host_state, HostState::Reconnecting);
    assert!(
        silent.elapsed() < Duration::from_secs(2),
        "{:?}",
        silent.elapsed()
    );
    assert!(!lane.ended);
    assert_eq!(lane.status.as_deref(), Some("working"));

    let lane = lane_when(&hosts, "the host out of reach", |l| {
        l.host_state == HostState::Unreachable
    });
    assert!(
        silent.elapsed() >= tuning.reconnect_grace,
        "{:?}",
        silent.elapsed()
    );
    assert!(!lane.ended);

    host.set_silent(false);
    let lane = lane_when(&hosts, "the host back", |l| {
        l.host_state == HostState::Connected
    });
    assert!(!lane.ended);
    assert_eq!(host.labels().len(), 1);
}

// Another machine at the host's address is found on the next connection and asked nothing
// more. Only the user's own call accepts it; after that the lane the new machine does not
// have shows as ended.
#[test]
fn another_machine_at_the_hosts_address_is_not_talked_to_until_accepted() {
    if in_a_pane() {
        return;
    }
    let (local, first, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &first);
    let hosts = open(home.path(), &local);
    hosts.add_host("host-a").unwrap();
    let old_id = first.host_id();
    hosts.create_lane(&old_id, FOLDER, CliKind::Claude).unwrap();
    lane_when(&hosts, "the agent at work", |l| {
        l.status.as_deref() == Some("working")
    });
    let keitora_rex::Endpoint::Tls { port, .. } = first.endpoint().clone() else {
        panic!("not over TLS");
    };
    drop(first);

    let second = machine(port);
    let new_id = second.host_id();
    assert_ne!(new_id, old_id);
    let lane = lane_when(&hosts, "the changed identity", |l| {
        matches!(l.host_state, HostState::IdentityChanged { .. })
    });
    assert_eq!(
        lane.host_state,
        HostState::IdentityChanged {
            found: Some(new_id.clone())
        }
    );
    assert!(!lane.ended);
    let refused = hosts.create_lane(&old_id, FOLDER, CliKind::Claude);
    assert!(matches!(refused, Err(HostError::Down(_))), "{refused:?}");
    let router = hosts.router(None);
    let pane = lane.pane.clone().unwrap();
    assert!(router.send_text(&pane, "secret").is_err());
    assert!(router
        .open(&PaneId(pane.terminal_id.clone()), Size::new(80, 24), 0)
        .is_err());
    assert!(second.labels().is_empty());
    // Still not accepted by anything but the call.
    hosts.refresh();
    assert!(matches!(
        hosts.lanes()[0].host_state,
        HostState::IdentityChanged { .. }
    ));

    assert_eq!(hosts.accept_identity(&old_id).unwrap(), new_id);
    let lane = lane_when(&hosts, "the accepted host", |l| {
        l.host_state == HostState::Connected
    });
    assert_eq!(lane.host_id, new_id);
    assert!(lane.ended, "the new machine has no such terminal");
    assert_eq!(
        lane.ended_why,
        Some(keitora_live::remote::LANE_ENDED_HOST_CHANGED)
    );
    assert!(second.labels().is_empty(), "nothing was started on it");
    let kept = store::load(&home.path().join(store::STORE_FILE)).unwrap();
    assert_eq!(kept.hosts[0].host_id, new_id);
    assert!(hosts.accept_identity(&new_id).is_err());
    hosts.close_lane(&lane.id).unwrap();
    assert!(hosts.lanes().is_empty());
}

// What is refused when a host is added, and that two homes on one host never touch each
// other's lanes.
#[test]
fn adding_is_checked_and_two_homes_share_a_host_without_meeting() {
    if in_a_pane() {
        return;
    }
    let (local, host) = (FakeRex::start(), machine(0));
    let (home_a, home_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let hosts = open(home_a.path(), &local);
    assert!(hosts.add_host("host-a").is_err(), "not listed");
    local.set_hosts(vec![
        json!({"label": "plain", "endpoints": ["http://host-b.example.com:7000"]}),
        json!({"label": "by-ssh", "endpoints": ["ssh://host-b"]}),
        json!({"label": "recorded", "endpoints": [host.address()], "host_id": "someone-else"}),
        json!({"label": "itself", "endpoints": [local.address()]}),
        json!({"label": "host-a", "endpoints": ["ssh://host-a", host.address()]}),
    ]);
    let why = hosts.add_host("plain").unwrap_err();
    assert!(why.contains("plain http"), "{why}");
    assert!(hosts.add_host("by-ssh").is_err());
    assert!(hosts
        .add_host("recorded")
        .unwrap_err()
        .contains("rex recorded"));
    assert!(hosts
        .add_host("itself")
        .unwrap_err()
        .contains("this machine"));
    assert!(host.labels().is_empty());
    assert!(store::load(&home_a.path().join(store::STORE_FILE))
        .unwrap()
        .hosts
        .is_empty());

    hosts.add_host("host-a").unwrap();
    let host_id = host.host_id();
    hosts
        .create_lane(&host_id, FOLDER, CliKind::Claude)
        .unwrap();
    let mine = lane_when(&hosts, "the first home's agent", |l| l.status.is_some());

    let others = open(home_b.path(), &local);
    others.add_host("host-a").unwrap();
    others.refresh();
    assert!(others.lanes().is_empty());
    let router = others.router(None);
    assert!(router.list().unwrap().is_empty());
    assert!(router.agents().unwrap().is_empty());
    let pane = mine.pane.clone().unwrap();
    assert!(matches!(router.close(&pane), Err(HostError::Refused(_))));
    assert!(matches!(
        router.send_text(&pane, "x"),
        Err(HostError::Refused(_))
    ));
    assert_eq!(host.labels().len(), 1);
    others
        .create_lane(&host_id, "C:/repos/proj", CliKind::Claude)
        .unwrap();
    assert_eq!(host.labels().len(), 2);
    assert_ne!(host.labels()[0], host.labels()[1]);
    let theirs = others.lanes().remove(0);
    others.close_lane(&theirs.id).unwrap();
    assert_eq!(host.labels().len(), 1);
    hosts.close_lane(&mine.id).unwrap();
    assert!(host.labels().is_empty());
}

// A folder the host does not have starts nothing there: the terminal the server opened in
// its own default folder is closed again, and the refusal names the folder. A host that
// cannot say whether the folder is there is given the benefit of the doubt.
#[test]
fn a_folder_the_host_does_not_have_starts_no_lane() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let hosts = open(home.path(), &local);
    hosts.add_host("host-a").unwrap();
    host.set_missing_folder("/home/me/gone");

    let refused = hosts.create_lane(&host.host_id(), "/home/me/gone", CliKind::Claude);
    let Err(HostError::Refused(why)) = &refused else {
        panic!("{refused:?}");
    };
    assert!(
        why.contains("/home/me/gone") && why.contains("does not exist"),
        "{why}"
    );
    assert!(host.labels().is_empty(), "no terminal is left on the host");
    assert!(hosts.lanes().is_empty(), "and no lane is kept");

    // Another folder on the same host still opens.
    hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    assert_eq!(host.labels().len(), 1);

    // A server that cannot answer keeps the terminal, wherever it started.
    host.without_list_dir();
    hosts
        .create_lane(&host.host_id(), "/home/me/gone", CliKind::Claude)
        .unwrap();
    assert_eq!(host.labels().len(), 2);
}

// This machine's own server is never held to an identity: it is reached through this
// user's own socket, which no other machine can answer at, and its `host_id` is asked
// afresh each time and kept nowhere. A reinstall that gives it another id locks nothing:
// the hosts, their lanes and new lanes all go on, in this run and after a restart.
#[test]
fn this_machines_server_changing_its_identity_locks_nothing() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let hosts = open(home.path(), &local);
    hosts.add_host("host-a").unwrap();
    let host_id = host.host_id();
    hosts
        .create_lane(&host_id, FOLDER, CliKind::Claude)
        .unwrap();
    let before = local.host_id();

    local.set_host_id("f00d0000-0000-4000-8000-00000000beef");
    let after = local.host_id();
    assert_ne!(before, after);
    for hosts in [Arc::clone(&hosts), open(home.path(), &local)] {
        let shown = hosts.hosts().unwrap();
        assert!(shown[0].local && shown[0].host_id.as_deref() == Some(after.as_str()));
        assert_eq!(
            shown[0].state,
            Some(HostState::Connected),
            "this machine is never shown as another"
        );
        assert!(shown[1].used && shown[1].host_id.as_deref() == Some(host_id.as_str()));
        hosts.refresh();
        assert_eq!(hosts.hosts().unwrap()[1].state, Some(HostState::Connected));
        assert!(!hosts.lanes().is_empty());
        hosts
            .create_lane(&host_id, "/home/me/other-proj", CliKind::Claude)
            .unwrap();
    }
    assert_eq!(host.labels().len(), 3);
    let stored = store::load(&home.path().join(store::STORE_FILE)).unwrap();
    let text = format!("{stored:?}");
    assert!(!text.contains(&before) && !text.contains(&after), "{text}");
}

// What a real rex server does when it starts again, on a host: the lane's terminal is back
// under its id as an empty shell. The home closes it without typing into it, starts no agent
// there, and the lane ends saying the server restarted. A lane made afterwards is a new one.
#[test]
fn a_hosts_server_that_started_again_ends_its_lanes_and_keeps_no_shell() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let hosts = open(home.path(), &local);
    hosts.add_host("host-a").unwrap();
    let made = hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    let running = lane_when(&hosts, "the agent at work", |l| {
        l.status.as_deref() == Some("working")
    });
    assert_eq!(running.ended_why, None);
    // Another home's session on the same host is not this home's to end.
    let other_home = tempfile::tempdir().unwrap();
    let others = open(other_home.path(), &local);
    others.add_host("host-a").unwrap();
    let theirs = others
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    assert_eq!(host.labels().len(), 2);
    drop(others);

    host.start_again();
    assert_eq!(
        host.labels().len(),
        2,
        "the server brought both sessions back"
    );

    let ended = lane_when(&hosts, "the lane ended by the restart", |l| l.ended);
    assert_eq!(ended.id, made.id);
    assert_eq!(ended.ended_why, Some(LANE_ENDED_SERVER_RESTARTED));
    assert_eq!(ended.host_state, HostState::Connected);
    // Only this home's restored shell is gone, and nothing was started in its place.
    assert_eq!(host.labels().len(), 1);
    let router = hosts.router(None);
    let pane = running.pane.clone().unwrap();
    assert!(router.send_text(&pane, "echo no").is_err());
    drop(router);

    // The next run reads the same from the file, and the run is not taken for new again.
    drop(hosts);
    let hosts = open(home.path(), &local);
    let after = lane_when(&hosts, "the host on the next run", |l| {
        l.host_state == HostState::Connected
    });
    assert!(after.ended);
    assert_eq!(after.ended_why, Some(LANE_ENDED_SERVER_RESTARTED));
    hosts.close_lane(&after.id).unwrap();
    let fresh = hosts
        .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
        .unwrap();
    let fresh = lane_when(&hosts, "a new lane at work", |l| {
        l.id == fresh.id && l.status.as_deref() == Some("working")
    });
    assert!(!fresh.ended);
    hosts.refresh();
    assert!(!hosts.lanes()[0].ended, "the same run ends nothing");
    hosts.close_lane(&fresh.id).unwrap();

    // The other home meets the restart on its own next look.
    let others = open(other_home.path(), &local);
    let theirs_now = wait_for("the other home's lane ended", || {
        others.refresh();
        (others.lanes().into_iter()).find(|l| l.id == theirs.id && l.ended)
    });
    assert_eq!(theirs_now.ended_why, Some(LANE_ENDED_SERVER_RESTARTED));
    assert_eq!(host.labels(), Vec::<String>::new());
}

// The limit of the note: a host kept in a file from before the note existed has no run to
// compare on its first look. A server that started again before that look is not seen as
// such, because an empty shell at a prompt is also what a lane whose agent left by itself
// looks like, and that one is the user's to keep. The shell is left as it is, nothing is
// typed into it and no agent is started; from that look on the run is noted.
#[test]
fn a_restart_before_the_first_look_of_an_older_file_is_not_taken_for_one() {
    if in_a_pane() {
        return;
    }
    let (local, host, home) = (FakeRex::start(), machine(0), tempfile::tempdir().unwrap());
    list(&local, "host-a", &host);
    let file = home.path().join(store::STORE_FILE);
    let made = {
        let hosts = open(home.path(), &local);
        hosts.add_host("host-a").unwrap();
        let made = hosts
            .create_lane(&host.host_id(), FOLDER, CliKind::Claude)
            .unwrap();
        lane_when(&hosts, "the agent at work", |l| {
            l.status.as_deref() == Some("working")
        });
        made
    };
    // The file as an earlier version wrote it: the host with no run noted.
    let mut older: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for used in older["hosts"].as_array_mut().unwrap() {
        assert!(used.as_object_mut().unwrap().remove("server_run").is_some());
    }
    std::fs::write(&file, serde_json::to_vec(&older).unwrap()).unwrap();

    host.start_again();
    let hosts = open(home.path(), &local);
    let seen = lane_when(&hosts, "the host on the next run", |l| {
        l.id == made.id && l.host_state == HostState::Connected
    });
    hosts.refresh();
    assert!(!seen.ended && seen.ended_why.is_none());
    assert!(!hosts.lanes()[0].ended);
    assert_eq!(host.labels().len(), 1, "the restored shell is left alone");
    let stored = store::load(&file).unwrap();
    assert!(stored.hosts[0].server_run.is_some(), "the run is noted now");

    // The next restart is seen.
    host.start_again();
    let ended = lane_when(&hosts, "the lane ended by the restart", |l| l.ended);
    assert_eq!(ended.ended_why, Some(LANE_ENDED_SERVER_RESTARTED));
    assert_eq!(host.labels(), Vec::<String>::new());
}
