//! A board dispatch and a CLI dispatch request type the task into a running session, through
//! the whole backend, on a rex server in this process (`keitora_rex::fake::FakeRex`) over a
//! Test home. The lane's agent is this binary under the name `claude` (`rex_flow`'s stand-in),
//! which says what it was typed; its hook row is written as an agent's hook writes it.
//!
//! Nothing here reaches a rex server that runs on the machine, and no real agent CLI runs.
//! Started in a pane with no arguments, this binary runs its tests as the pane's program:
//! all but the stand-in agent then return at once.

mod rex_flow;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use futures::executor::block_on;
use keitora_live::rex_host::{RexHost, RexSpec};
use keitora_live::sessions::{HostPane, PaneIo as _, PaneKey, SessionHost as _};
use keitora_live::{
    agent_tuning, quick_tuning, Home, HostParts, Live, RecordingOpener, SwitchHeadroom,
};
use keitora_rex::fake::FakeRex;
use keitora_surfaces::contract::World;
use keitora_surfaces::tasks::Priority;
use keitora_surfaces::SessionState;
use keitora_test_home::{FakeSource, TestHome};
use rex_flow::{screen_with, stand_in_var, wait_for, Wiring};

/// The active project (resolved), its registry key, and its main worktree.
const PROJECT: &str = "proj-core";
const KEY: &str = "proj";
const MAIN: &str = "proj";
/// The lane a CLI dispatch request goes to.
const OTHER: &str = "alpha";

/// The built-in line a dispatch of task `id`, titled `title` with no description, types.
fn line(id: i64, title: &str) -> String {
    format!(
        "Please pick up Keitora task #{id}. Run `./keitora task claim {id}` to claim it, then \
         implement it: {title}. . When your work is ready for review, commit it on a branch, \
         push the branch to origin and open a pull request (unless the task says otherwise), \
         then run `./keitora task review {id} --pr <PR URL>` and stop. Don't run `task done` unless a human has told you to; they usually do it after review."
    )
}

/// Ends the home's sessions when the test ends, however it ends.
struct StopOnDrop(Arc<RexHost>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Err(e) = self.0.stop() {
            eprintln!("the test home's sessions were not ended: {e}");
        }
    }
}

#[test]
fn stand_in_agent() {
    rex_flow::stand_in_agent();
}

/// Whether this process is a pane's program: started with the stand-in's variable, or under
/// an agent CLI's name, which only a pane's copy of this binary has.
fn in_a_pane() -> bool {
    let named_claude = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s == "claude"))
        .unwrap_or(false);
    rex_flow::in_a_pane() || named_claude
}

/// The lane's pane once its session is bound.
fn pane_of(b: &Live, wt: &str) -> HostPane {
    let bound = b
        .session_map()
        .and_then(|m| m.get(KEY, wt))
        .expect("the session is bound");
    bound.pane()
}

/// How many times the pane's agent said it got `text`.
fn got(host: &RexHost, pane: &HostPane, text: &str) -> usize {
    // The screen wraps a long line: compare without the line breaks.
    let screen: String = host
        .read(pane, 2000)
        .unwrap_or_default()
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n'))
        .collect();
    screen.matches(&format!("got <{text}>")).count()
}

/// Launch `wt`'s session and leave its agent waiting: typed one line, it reports idle to the
/// server, and its hook row says idle.
fn launch_idle(b: &Live, host: &RexHost, sb: &TestHome, wt: &str) -> HostPane {
    let k = b.keitora(Arc::new(keitora_surfaces::UpdatesOff::new("0.0.0")));
    block_on(k.sessions.session_launch(PROJECT, wt, false)).expect("the session launches");
    let pane = pane_of(b, wt);
    screen_with(host, &pane, "stand-in ready pane=");
    host.send_text(&pane, "hello").unwrap();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    wait_for("the agent's answer", || {
        (got(host, &pane, "hello") == 1).then_some(())
    });
    wait_for("the agent waiting", || {
        let all = host.agents().ok()?;
        all.iter()
            .any(|a| a.pane_id == pane.pane_id && a.agent_status == "idle")
            .then_some(())
    });
    sb.write_hook(KEY, wt, SessionState::Idle).unwrap();
    pane
}

#[test]
fn a_board_dispatch_and_a_cli_request_type_into_the_agent_on_the_fake_server() {
    if in_a_pane() {
        return;
    }
    let _env = keitora_tasks::test_env::EnvOverride::isolated();
    let sb = TestHome::temp(&World::standard().with_tasks());
    // The lanes' agent: this binary, which is the stand-in when its pane says so.
    sb.install_fake_agents(FakeSource::Exe(std::env::current_exe().unwrap()))
        .unwrap();

    let fake = FakeRex::start();
    let settings = sb.run_settings().expect("the Test home's Run settings");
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
        tag: format!("ktest-{}-dispatch", std::process::id()),
        earlier_tags: Vec::new(),
        server_mark: None,
        // A server in this process runs no shell: off Windows, where the panes' shell is the
        // user's own, any the rules take will do.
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
    let host = Arc::new(RexHost::new(fake.endpoint().clone(), spec).unwrap());
    let _stop = StopOnDrop(Arc::clone(&host));
    let switch = Arc::new(SwitchHeadroom::default());
    let tuning = agent_tuning(sb.root(), &home, quick_tuning(switch));
    let b = Live::with_tuned_sessions(
        home,
        Arc::new(RecordingOpener::default()),
        Some(HostParts::of(Arc::clone(&host))),
        tuning,
    );
    block_on(b.wait_for_sessions()).expect("the sessions start on the fake server");
    let k = b.keitora(Arc::new(keitora_surfaces::UpdatesOff::new("0.0.0")));

    // The world's card sent to the main checkout and never claimed, and the other lane's
    // active task, would hold those lanes.
    block_on(k.tasks.task_release(6)).unwrap();
    block_on(k.tasks.task_done(3, OTHER)).unwrap();
    let pane = launch_idle(&b, &host, &sb, MAIN);

    // A board dispatch: the line and its Enter reach the agent's input.
    let out = block_on(k.tasks.dispatch_apply(MAIN, 1)).expect("the dispatch answers");
    assert!(out.dispatched, "{out:?}");
    assert_eq!(out.reason, None);
    let first = line(1, "Write the parser");
    wait_for("the dispatch at the agent", || {
        (got(&host, &pane, &first) == 1).then_some(())
    });

    // The board shows it sent, and a re-apply types nothing more.
    let board = block_on(k.tasks.board_snapshot()).unwrap();
    assert!(
        board
            .reservations
            .iter()
            .any(|r| r.task_id == 1 && r.worktree == MAIN),
        "{:?}",
        board.reservations
    );
    let again = block_on(k.tasks.dispatch_apply(MAIN, 1)).unwrap();
    assert!(again.dispatched, "{again:?}");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(got(&host, &pane, &first), 1, "typed once");

    // A CLI dispatch request, written as `keitora task dispatch` writes it, for a task to the
    // other lane: the poll serves it, types it into that lane's agent, and answers the row
    // `applied`.
    let task = block_on(
        k.tasks
            .task_new("Ship the change", "", Priority::Normal, vec![]),
    )
    .unwrap();
    let other = launch_idle(&b, &host, &sb, OTHER);
    let req = sb
        .file_dispatch_request(KEY, task.id, OTHER, "bravo")
        .unwrap();
    b.poll_sessions_once();
    let store =
        keitora_tasks::LocalStore::open_read_only(&sb.task_db(KEY).to_string_lossy()).unwrap();
    let row = store.dispatch_request_get(req).unwrap().unwrap();
    assert_eq!(
        (row.status.as_str(), row.reason.as_str()),
        ("applied", ""),
        "{row:?}"
    );
    let second = line(task.id, "Ship the change");
    wait_for("the request at the other agent", || {
        (got(&host, &other, &second) == 1).then_some(())
    });
    // Each lane got only its own task.
    assert_eq!(got(&host, &pane, &second), 0);
    assert_eq!(got(&host, &other, &first), 0);
    drop(b);
}
