//! A lane on another machine through the app's Surfaces, end to end, with no other machine:
//! the whole backend over a Test home, this machine's rex server and the host's both
//! `keitora_rex::fake::FakeRex` in this process, the host's on the loopback over TLS. Nothing
//! here reaches a real rex server or any address but the loopback.
//!
//! The agent on the "host" is this binary, which the host's shell finds under the name
//! `claude` (`rex_flow`'s stand-in). Started that way it runs its tests as the pane's
//! program: all but the stand-in agent then return at once.

mod rex_flow;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::executor::block_on;
use keitora_live::remote::surface::{self, RemoteWorld};
use keitora_live::remote::{Feature, RemoteHosts, RemoteTuning};
use keitora_live::rex_host::{RexHost, RexSpec};
use keitora_live::sessions::{PaneIo as _, PaneKey, SessionHost as _};
use keitora_live::{
    agent_tuning, quick_tuning, Home, HostParts, Live, RecordingOpener, SwitchHeadroom,
};
use keitora_rex::fake::FakeRex;
use keitora_surfaces::contract::World;
use keitora_surfaces::diff::FileDiffQuery;
use keitora_surfaces::tasks::Priority;
use keitora_surfaces::{
    BackendError, CliKind, Event, HostLink, Keitora, ManualTimer, SessionState, UpdatesOff,
};
use keitora_term::stream::{Link, LinkMsg, PaneId, Size, StreamPort as _};
use keitora_terminal::source::{PaneSize, TerminalSource as _};
use keitora_test_home::{FakeSource, TestHome};
use rex_flow::{in_a_pane, stand_in_var, wait_for, Wiring};
use serde_json::json;

const FOLDER: &str = "/home/me/proj";
const GROUP: &str = "@host-a";

#[test]
fn stand_in_agent() {
    rex_flow::stand_in_agent();
}

/// Ends the home's own sessions when the test ends, however it ends.
struct StopOnDrop(Arc<RexHost>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.stop();
    }
}

/// A rex server standing for another machine's: on the loopback over TLS, with `claude` on
/// its "PATH".
fn machine() -> FakeRex {
    let server = wait_for("the host's port", || FakeRex::start_tls(0).ok());
    let exe = std::env::current_exe().unwrap();
    let (name, value) = stand_in_var(Wiring::Pipes);
    server.set_command("claude", exe.to_str().unwrap(), &[], &[(&name, &value)]);
    server
}

fn quick() -> RemoteTuning {
    RemoteTuning {
        call_wait: Duration::from_secs(20),
        probe_wait: Duration::from_millis(1500),
        reconnect_grace: Duration::from_millis(1500),
    }
}

fn hosts_of(data_dir: &Path, local: &FakeRex) -> Arc<RemoteHosts> {
    Arc::new(RemoteHosts::open_with(data_dir, local.endpoint().clone(), quick()).unwrap())
}

/// The backend over the Test home, its own sessions on `local`.
fn backend(sb: &TestHome, local: &FakeRex) -> (Live, Arc<RexHost>, PathBuf) {
    let settings = sb.run_settings().expect("the Test home's Run settings");
    let data_dir = settings.homes.as_ref().unwrap().data_dir.clone();
    let home = Home::new(&settings).expect("the Test home's home");
    let lanes = home.server_lanes().expect("the home's lanes");
    let rules = keitora_live::sessions::rules::platform::current();
    let vars = settings.spawn_env.pairs();
    let mut base_env: Vec<(String, String)> = vars
        .iter()
        .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned())))
        .collect();
    base_env.push(stand_in_var(Wiring::Pipes));
    let spec = RexSpec {
        rules,
        tag: format!("ktest-{}-remote-surface", std::process::id()),
        earlier_tags: Vec::new(),
        server_mark: None,
        shell: match cfg!(windows) {
            true => rules.shell(vars).unwrap(),
            false => PathBuf::from("/bin/bash"),
        },
        utf8: true,
        allowed: lanes.lanes.iter().map(|l| l.dir.clone()).collect(),
        update_home: None,
        forbidden: Vec::new(),
        base_env,
        pane_vars: lanes
            .pane_vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
            .collect(),
        cli_dir: None,
    };
    let host = Arc::new(RexHost::new(local.endpoint().clone(), spec).unwrap());
    let switch = Arc::new(SwitchHeadroom::default());
    let tuning = agent_tuning(sb.root(), &home, quick_tuning(switch));
    let b = Live::with_tuned_sessions(
        home,
        Arc::new(RecordingOpener::default()),
        Some(HostParts::of(Arc::clone(&host))),
        tuning,
    );
    block_on(b.wait_for_sessions()).expect("the sessions start on the fake server");
    (b, host, data_dir)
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

fn drained(rx: &mut keitora_surfaces::EventReceiver) -> Vec<Event> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

/// The host group's one lane as the overview shows it, once `ready` holds.
fn lane_when(
    k: &Keitora,
    world: &RemoteWorld,
    what: &str,
    ready: impl Fn(&keitora_surfaces::WorktreeSession) -> bool,
) -> keitora_surfaces::WorktreeSession {
    wait_for(what, || {
        world.poll();
        let overview = block_on(k.projects.projects_overview()).ok()?;
        let group = overview.into_iter().find(|o| o.key == GROUP)?;
        group.sessions.into_iter().next().filter(|s| ready(s))
    })
}

fn unavailable(e: &BackendError, feature: Feature) -> bool {
    *e == surface::refusal(feature)
}

// The whole path the app takes: the user adds a host and opens a lane on it; the rail's reads
// show the host as a group with the lane and its status; the pane source opens the lane's
// terminal on the host and what is typed reaches the agent; everything that needs the host's
// disk is refused with its one line and touches nothing here; after a restart the lane is
// back; and when the host stops answering, the lane stays as last seen and is not ended.
#[test]
fn a_remote_lane_runs_through_the_surfaces_and_survives_a_restart_and_a_lost_host() {
    if in_a_pane() {
        return;
    }
    let _env = keitora_tasks::test_env::EnvOverride::isolated();
    let sb = TestHome::temp(&World::standard().with_tasks());
    sb.install_fake_agents(FakeSource::Exe(std::env::current_exe().unwrap()))
        .unwrap();
    let (local, host) = (FakeRex::start(), machine());
    local.set_hosts(vec![
        json!({"id": "host:00000000-0000-7000-8000-000000000001",
        "label": "host-a", "endpoints": [host.address()]}),
    ]);
    let (b, rex, data_dir) = backend(&sb, &local);
    let _stop = StopOnDrop(Arc::clone(&rex));
    let hosts = hosts_of(&data_dir, &local);
    let home_k = b.keitora(Arc::new(UpdatesOff::new("0.0.0")));
    let events = Arc::new(std::sync::Mutex::new(Vec::<Event>::new()));
    let told = Arc::clone(&events);
    let world = RemoteWorld::new(Arc::clone(&hosts), move |e| told.lock().unwrap().push(e));
    let k = surface::keitora(home_k.clone(), &world);
    let mut home_events = k.subscribe();

    // Before any host is used the home reads as it did: no group is added.
    let before = block_on(k.projects.list_projects()).unwrap();
    assert_eq!(before, block_on(home_k.projects.list_projects()).unwrap());
    let rows = block_on(k.hosts.hosts_list()).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0].local && !rows[1].used && rows[1].link.is_none());
    assert_eq!(host.clients(), 0, "listing connects to nothing");

    // The user adds the host, then opens a lane in a folder on it.
    let added = block_on(k.hosts.host_add("host-a")).unwrap();
    assert_eq!(added.host_id, Some(host.host_id()));
    assert_eq!(added.link, Some(HostLink::Connected));
    assert!(events.lock().unwrap().contains(&Event::HostsChanged));
    let made = block_on(
        k.hosts
            .remote_lane_create(&host.host_id(), FOLDER, CliKind::Claude),
    )
    .unwrap();
    assert_eq!(made.key, GROUP);
    assert!(made.name.starts_with("proj-"), "{}", made.name);
    assert!(local.labels().is_empty(), "nothing opens on this machine");
    assert_eq!(host.labels().len(), 1);

    // The rail's reads: the host is a group after the projects, with the lane in it.
    let listed = block_on(k.projects.list_projects()).unwrap();
    assert_eq!(listed.len(), before.len() + 1);
    let group = listed.last().unwrap();
    assert_eq!(group.name, GROUP);
    assert_eq!(group.host, Some(HostLink::Connected));
    assert_eq!(group.worktrees, std::slice::from_ref(&made.name));
    assert!(listed[..before.len()].iter().all(|p| p.host.is_none()));
    let working = lane_when(&k, &world, "the agent at work", |s| {
        s.state == SessionState::Busy
    });
    assert_eq!(working.worktree, made.name);
    assert!(!working.stale && !working.last_heartbeat.is_empty());
    let hints = block_on(k.sessions.daemon_list_sessions()).unwrap();
    assert!(hints.iter().any(|h| h.project == GROUP), "{hints:?}");
    let activity = block_on(k.sessions.worktree_activity()).unwrap();
    assert!(activity
        .iter()
        .any(|a| a.project == GROUP && a.worktree == made.name && a.working));

    // The pane: the feed binds the lane to its terminal on the host, the pane source opens
    // it through the router, and what is typed reaches the agent there.
    let router = Arc::new(hosts.router(Some(HostParts::of(Arc::clone(&rex)))));
    let map = b.session_map().expect("the home has sessions");
    let feed = surface::feed(Arc::new(map), &world);
    let bound = feed.binding(GROUP, &made.name).expect("the lane is bound");
    assert!(bound
        .terminal_id
        .starts_with(&format!("{}|", host.host_id())));
    assert_eq!(bound.cwd, PathBuf::new(), "no folder of this machine");
    let source = b
        .remote_pane_source(&world, router.clone(), Arc::new(ManualTimer::new()))
        .expect("a pane source");
    let lane = format!("{GROUP}/{}", made.name);
    let opened = block_on(source.open(&lane, PaneSize::new(100, 30)));
    assert!(opened.is_ok(), "{:?}", opened.err());
    drop(opened);
    let link = router
        .open(&PaneId(bound.terminal_id.clone()), Size::new(100, 30), 500)
        .unwrap();
    let pane = hosts.lanes().remove(0).pane.unwrap();
    let mut seen = String::new();
    router.send_text(&pane, "hello").unwrap();
    router.send_keys(&pane, PaneKey::Enter).unwrap();
    output_with(&*link, &mut seen, "got <hello>");
    lane_when(&k, &world, "the agent waiting", |s| {
        s.state == SessionState::Idle
    });
    drop(link);

    // Showing the host's group: the active project is the group, its lanes the worktrees,
    // the board is empty and takes nothing.
    block_on(k.projects.set_active_project(GROUP)).unwrap();
    let current = block_on(k.projects.current_project()).unwrap().unwrap();
    assert_eq!(current.name, GROUP);
    assert!(current.active);
    let shown = block_on(k.projects.worktrees()).unwrap();
    assert_eq!(shown.project.as_deref(), Some(GROUP));
    assert_eq!(shown.worktrees[0].path, FOLDER);
    assert!(!shown.worktrees[0].dispatch && shown.dispatch_workflow_off);
    let sessions = block_on(k.sessions.sessions_list()).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].project, GROUP);
    let board = block_on(k.tasks.board_snapshot()).unwrap();
    assert!(board.tasks.is_empty() && board.project == GROUP);
    let new_task = block_on(k.tasks.task_new("t", "", Priority::Normal, vec![]));
    assert!(unavailable(&new_task.unwrap_err(), Feature::TaskStore));
    let sent = block_on(k.tasks.dispatch_apply(&made.name, 1));
    assert!(unavailable(&sent.unwrap_err(), Feature::TaskStore));

    // Everything that needs the host's disk says so in one line, whichever group shows.
    let n = &made.name;
    let query = FileDiffQuery {
        path: "src/main.rs".into(),
        old_path: None,
        ignore_ws: false,
        untracked: false,
    };
    let diff = block_on(k.diff.diff_summary(GROUP, n, false));
    assert!(unavailable(&diff.unwrap_err(), Feature::Diff));
    let file = block_on(k.diff.file_diff(GROUP, n, &query));
    assert!(unavailable(&file.unwrap_err(), Feature::Diff));
    let folder = block_on(k.projects.open_worktree_folder(GROUP, n));
    assert!(unavailable(&folder.unwrap_err(), Feature::Worktrees));
    let shell = block_on(k.projects.open_worktree_shell(GROUP, n));
    assert!(unavailable(&shell.unwrap_err(), Feature::Worktrees));
    let created = block_on(k.projects.create_worktree(GROUP, "alpha"));
    assert!(unavailable(&created.unwrap_err(), Feature::Worktrees));
    let restarted = block_on(k.sessions.session_restart(GROUP, n, false));
    assert!(unavailable(&restarted.unwrap_err(), Feature::Resume));
    let preview = block_on(k.sessions.transfer_preview(GROUP, n));
    assert!(unavailable(&preview.unwrap_err(), Feature::Resume));
    assert!(block_on(k.projects.remove_project(GROUP)).is_err());
    assert_eq!(block_on(k.projects.sticky_note(GROUP, n)).unwrap(), None);
    // A launch of a lane that runs is the lane itself; nothing is started twice.
    assert_eq!(
        block_on(k.sessions.session_launch(GROUP, n, false)).unwrap(),
        1
    );
    assert_eq!(host.labels().len(), 1);
    // None of it reached the home's own project or this machine's server.
    assert!(local.labels().is_empty());

    // Back on a project the home reads as before.
    let project = before[0].name.clone();
    block_on(k.projects.set_active_project(&project)).unwrap();
    let current = block_on(k.projects.current_project()).unwrap().unwrap();
    assert_eq!(current.name, project);
    assert!(block_on(k.tasks.board_snapshot()).unwrap().project != GROUP);
    drained(&mut home_events);

    // The app restarts: the hosts are read from the home's file and the lane is back, with
    // the same terminal on the host.
    drop((source, feed, router, k, world));
    drop(hosts);
    let hosts = hosts_of(&data_dir, &local);
    let world = RemoteWorld::new(Arc::clone(&hosts), |_| {});
    let k = surface::keitora(home_k.clone(), &world);
    let back = lane_when(&k, &world, "the lane after a restart", |s| {
        s.state == SessionState::Idle && !s.stale
    });
    assert_eq!(back.worktree, made.name);
    let map = b.session_map().unwrap();
    let again = surface::feed(Arc::new(map), &world)
        .binding(GROUP, &made.name)
        .expect("the lane is bound again");
    assert_eq!(again.terminal_id, bound.terminal_id);
    assert_eq!(host.labels().len(), 1, "no second session");

    // The host stops answering: its group says so and the lane stays as last seen.
    drop(host);
    let lost = lane_when(&k, &world, "the host out of reach", |s| s.stale);
    assert_eq!(lost.state, SessionState::Idle, "the last known status");
    assert!(!lost.last_heartbeat.is_empty(), "when it was last seen");
    let listed = block_on(k.projects.list_projects()).unwrap();
    let group = listed.iter().find(|p| p.name == GROUP).unwrap();
    assert_ne!(group.host, Some(HostLink::Connected));
    assert_eq!(
        group.worktrees,
        std::slice::from_ref(&made.name),
        "never ended"
    );
    let shown = block_on(k.projects.projects_overview()).unwrap();
    let lane = &shown.iter().find(|o| o.key == GROUP).unwrap().worktrees[0];
    assert!(!lane.terminated);
    // It is not closed while its host cannot be asked, and no lane opens there.
    assert!(block_on(k.sessions.session_terminate(GROUP, &made.name)).is_err());
    let more = block_on(
        k.hosts
            .remote_lane_create(&hosts.used()[0].0, FOLDER, CliKind::Claude),
    );
    assert!(more.is_err());
}
