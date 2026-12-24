//! The rex host on a rex server in this process (`keitora_rex::fake::FakeRex`): a lane's whole
//! life on the rex backend, on a machine with no rex installed. Nothing here reaches a rex
//! server that runs on the machine: each test's server listens on an endpoint of its own.
//!
//! The first tests are the ones `rex_host_live` runs on the real server (`rex_flow`), so the
//! fake is held to what the real one does. Started in a pane with no arguments, this binary
//! runs its tests as the pane's program: all but the stand-in agent then return at once.

mod rex_flow;

use std::time::Duration;

use keitora_live::sessions::{AgentArgs, HostError, HostStart, PaneIo, PaneKey, SessionHost};
use keitora_rex::fake::FakeRex;
use keitora_term::stream::{ClientMsg, Link, LinkMsg, Size, WireEndReason};
use rex_flow::{pane_vars, wait_for, world, Home, Server, Wiring};

fn on(fake: &FakeRex) -> Server {
    Server {
        endpoint: fake.endpoint().clone(),
        wiring: Wiring::Pipes,
    }
}

#[test]
fn stand_in_agent() {
    rex_flow::stand_in_agent();
}

#[test]
fn a_pane_runs_an_agent_that_is_read_typed_to_and_closed() {
    rex_flow::a_pane_runs_an_agent_that_is_read_typed_to_and_closed(&on(&FakeRex::start()));
}

#[test]
fn a_pane_whose_agent_ends_leaves_the_list() {
    rex_flow::a_pane_whose_agent_ends_leaves_the_list(&on(&FakeRex::start()));
}

#[test]
fn a_second_host_adopts_and_a_stop_ends_only_its_own_homes_sessions() {
    let fake = FakeRex::start();
    rex_flow::a_second_host_adopts_and_a_stop_ends_only_its_own_homes_sessions(&on(&fake));
}

#[test]
fn a_report_shows_in_the_agent_list_without_waiting_for_a_look() {
    rex_flow::a_report_shows_in_the_agent_list_without_waiting_for_a_look(&on(&FakeRex::start()));
}

/// Receives until the link's output holds `text`.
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

fn ended(link: &dyn Link) -> WireEndReason {
    wait_for("the stream's end", || match link.recv() {
        Ok(LinkMsg::Ended(why)) => Some(why),
        Ok(_) => None,
        Err(e) => panic!("{e:?}"),
    })
}

// The run the app's session smoke makes, on the host and the pane's stream alone: a lane is
// launched and shown, typed into through its stream, terminated, launched again, adopted by
// the next run of the app, and stopped with the home.
#[test]
fn a_lane_is_launched_shown_typed_into_terminated_and_launched_again() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = world();
    let host = Home::new(&server, &w, "smoke");
    assert_eq!(host.start().unwrap().how, HostStart::Started);
    let port = host.stream_port().unwrap();

    let launch = || {
        let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
        host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
        let id = keitora_term::stream::PaneId(pane.terminal_id.clone());
        let link = port.open(&id, Size::new(120, 40), 1000).unwrap();
        let Ok(LinkMsg::Snapshot(first)) = link.recv() else {
            panic!("a Snapshot comes first");
        };
        assert_eq!((first.cols, first.rows), (120, 40));
        // The agent's first words are in the Snapshot or follow it.
        let mut seen = String::from_utf8_lossy(first.ansi()).into_owned();
        output_with(&*link, &mut seen, "stand-in ready pane=1");
        (pane, link, seen)
    };
    let (first, link, mut seen) = launch();
    assert_eq!(fake.labels().len(), 1);
    assert!(fake.labels()[0].ends_with("/alpha"), "{:?}", fake.labels());
    link.send(ClientMsg::Input(b"echo e2e-1\r".to_vec()))
        .unwrap();
    output_with(&*link, &mut seen, "got <echo e2e-1>");
    wait_for("the agent waiting", || {
        let all = host.agents().unwrap();
        (all[0].agent.as_deref() == Some("claude") && all[0].agent_status == "idle").then_some(())
    });

    // Terminate: the pane ends, and its stream with it.
    host.close(&first).unwrap();
    assert_eq!(ended(&*link), WireEndReason::PaneNotFound);
    assert_eq!(host.list().unwrap(), []);
    assert_eq!(fake.labels(), [""; 0]);
    let gone = keitora_term::stream::PaneId(first.terminal_id.clone());
    assert!(port.open(&gone, Size::new(120, 40), 1000).is_err());

    // Launched again, the lane has a new pane; the next run of the app finds it running.
    let (second, link, mut seen) = launch();
    assert_ne!(second.pane_id, first.pane_id);
    let next_run = Home::new(&server, &w, "smoke");
    assert_eq!(next_run.start().unwrap().how, HostStart::Adopted);
    let saved = [first.clone(), second.clone()];
    assert_eq!(
        next_run.adopt(&saved).unwrap(),
        std::slice::from_ref(&second)
    );
    link.send(ClientMsg::Input(b"echo e2e-2\r".to_vec()))
        .unwrap();
    output_with(&*link, &mut seen, "got <echo e2e-2>");

    // The agent told to end takes its pane with it.
    link.send(ClientMsg::Input(b"quit\r".to_vec())).unwrap();
    assert_eq!(ended(&*link), WireEndReason::PaneExited);
    wait_for("the pane's end", || {
        next_run.list().unwrap().is_empty().then_some(())
    });

    // Stop all: nothing of the home is left on the server.
    let (third, _link, _) = launch();
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&third));
    host.stop().unwrap();
    assert_eq!(next_run.list().unwrap(), []);
    assert_eq!(fake.labels(), [""; 0]);
}

// A network that drops every connection without a word: the server kept the host's client and
// the pane's stream, so the lane goes on. The output continues on the same link, the agent's
// status still arrives, and what is typed through the link afterwards reaches the agent.
#[test]
fn a_lane_outlives_dropped_connections() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = world();
    let host = Home::new(&server, &w, "drop");
    host.start().unwrap();
    let port = host.stream_port().unwrap();
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
    let id = keitora_term::stream::PaneId(pane.terminal_id.clone());
    let link = port.open(&id, Size::new(120, 40), 1000).unwrap();
    let Ok(LinkMsg::Snapshot(first)) = link.recv() else {
        panic!("a Snapshot comes first");
    };
    let mut seen = String::from_utf8_lossy(first.ansi()).into_owned();
    output_with(&*link, &mut seen, "stand-in ready pane=1");
    let status = |want: &str| {
        wait_for(want, || {
            let all = host.agents().ok()?;
            (all.first()?.agent_status == want).then_some(())
        });
    };
    link.send(ClientMsg::Input(b"work\r".to_vec())).unwrap();
    output_with(&*link, &mut seen, "got <work>");
    status("working");

    fake.drop_links();
    // A call caught by the drop fails; the next one finds the client continued.
    wait_for("the host typing again", || {
        host.send_text(&pane, "rest1").ok()
    });
    wait_for("the host pressing Enter", || {
        host.send_keys(&pane, PaneKey::Enter).ok()
    });
    output_with(&*link, &mut seen, "got <rest1>");
    status("idle");
    link.send(ClientMsg::Input(b"work\r".to_vec())).unwrap();
    status("working");
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&pane));
    assert_eq!(fake.labels().len(), 1);
}

// A create whose answer is lost on the way does not leave a second session behind.
#[test]
fn a_create_whose_answer_is_lost_makes_one_session() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = world();
    let host = Home::new(&server, &w, "lost");
    host.start().unwrap();
    fake.lose_reply_to("session.create");
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    assert_eq!(fake.labels().len(), 1, "{:?}", fake.labels());
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&pane));
    host.send_text(&pane, "echo kept").unwrap();
}

// A server that goes away: the host says so, a call fails as down, and the next start finds
// no server.
#[test]
fn a_server_that_goes_away_is_down() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = world();
    let host = Home::new(&server, &w, "down");
    host.start().unwrap();
    host.create(&w.lane, &pane_vars(), None).unwrap();
    drop(fake);
    wait_for("the host noticing", || host.gone());
    assert!(matches!(host.list(), Err(HostError::Down(_))));
    let Err(HostError::Down(why)) = host.start() else {
        panic!("no server is there to start on");
    };
    assert!(why.contains("rex server start"), "{why}");
}

// No server at the address at all, as on a machine without rex: the start fails at once and
// says how to get one, and nothing hangs.
#[test]
fn no_server_at_the_endpoint_is_down_at_once() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    drop(fake);
    let w = world();
    let host = Home::new(&server, &w, "none");
    let asked = std::time::Instant::now();
    let Err(HostError::Down(why)) = host.start() else {
        panic!("no server is there to start on");
    };
    assert!(why.contains("rex server start"), "{why}");
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "{:?}",
        asked.elapsed()
    );
    assert!(matches!(host.list(), Err(HostError::Down(_))));
}

// What rex 1.0.1 does when its server stops and starts again, and what the host makes of it:
// the session is back under its id as an empty shell, and the home ends it and reads the
// server as new, so the lane's agent is started once more in a pane of its own.
#[test]
fn a_server_that_started_again_has_no_agent_and_its_restored_session_is_ended() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = rex_flow::world();
    let mark = w.lane.parent().unwrap().join("rex-server");
    let pane = {
        let first = rex_flow::Home::noting(&server, &w, "again", Some(mark.clone()));
        assert_eq!(first.start().unwrap().how, HostStart::Started);
        let pane = first.create(&w.lane, &rex_flow::pane_vars(), None).unwrap();
        first.send_text(&pane, "echo before").unwrap();
        first.send_keys(&pane, PaneKey::Enter).unwrap();
        rex_flow::screen_with(&first, &pane, "before");
        // The app goes without ending its sessions, as a quit that keeps them does.
        std::mem::forget(first);
        pane
    };
    assert_eq!(fake.labels().len(), 1);

    fake.start_again();
    // The server has the session back, with nothing of the old screen.
    assert_eq!(fake.labels().len(), 1);

    let second = rex_flow::Home::noting(&server, &w, "again", Some(mark));
    assert_eq!(second.start().unwrap().how, HostStart::Started);
    assert_eq!(fake.labels(), Vec::<String>::new());
    assert_eq!(second.adopt(std::slice::from_ref(&pane)).unwrap(), []);
    let fresh = second
        .create(&w.lane, &rex_flow::pane_vars(), None)
        .unwrap();
    assert_ne!(fresh, pane);
    assert_eq!(fake.labels().len(), 1);
}

// The same restart with the app running: the host tells its sessions the server started again,
// and the start that follows ends the restored session, so the lane is resumed once.
#[test]
fn a_server_that_starts_again_under_a_running_host_is_told_as_gone() {
    if rex_flow::in_a_pane() {
        return;
    }
    let fake = FakeRex::start();
    let server = on(&fake);
    let w = rex_flow::world();
    let mark = w.lane.parent().unwrap().join("rex-server-running");
    let host = rex_flow::Home::noting(&server, &w, "live", Some(mark));
    assert_eq!(host.start().unwrap().how, HostStart::Started);
    let pane = host.create(&w.lane, &rex_flow::pane_vars(), None).unwrap();
    let told = host.exited().expect("the host tells of its server");
    assert!(told.recv_timeout(Duration::from_secs(3)).is_err());

    fake.start_again();
    let why = told
        .recv_timeout(Duration::from_secs(20))
        .expect("the restart is told");
    assert!(why.contains("started again"), "{why}");
    assert_eq!(fake.labels().len(), 1);

    assert_eq!(host.start().unwrap().how, HostStart::Started);
    assert_eq!(fake.labels(), Vec::<String>::new());
    assert_eq!(host.adopt(std::slice::from_ref(&pane)).unwrap(), []);
    // The run is noted now: the same server is not told as another again.
    let told = host.exited().expect("the host tells of its server");
    assert!(told.recv_timeout(Duration::from_secs(3)).is_err());
}
