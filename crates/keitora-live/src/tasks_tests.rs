//! The dispatch decisions and the task store's write opening on their own, and a dispatch on
//! a Test home whose sessions run on the fake host: what is typed into which pane, what is
//! answered, and what the audit trail records.

use super::*;

/// A session row as the rail shows it: `state` written by a present agent, confirmed.
fn row(state: &str) -> WorktreeSession {
    WorktreeSession {
        project: "proj-core".into(),
        worktree: "alpha".into(),
        state: state.into(),
        current_task_id: None,
        pid: None,
        last_heartbeat: "2026-01-01 00:00:00".into(),
        agent: Some("present".into()),
        herdr_status: None,
        stale: false,
    }
}

/// The gate reads a hook row as the rail shows it: a starting agent waits, a busy one is
/// not idle, an idle one goes.
#[test]
fn the_gate_reads_a_hook_row_as_the_rail_shows_it() {
    let gate = |r: &WorktreeSession| {
        let shown: Option<keitora_surfaces::WorktreeSession> = map_one(r);
        dispatch_gate(shown.as_ref(), true, true, false)
    };
    assert_eq!(gate(&row("idle")), Gate::Go);
    assert_eq!(gate(&row("busy")), Gate::NotIdle("busy".into()));
    let mut starting = row("idle");
    starting.agent = Some("starting".into());
    assert_eq!(gate(&starting), Gate::Starting);
}

/// Only a lane whose gate says go reads idle to the lane rules; anything else holds it.
#[test]
fn the_lane_rules_read_only_a_go_gate_as_idle() {
    assert_eq!(gate_state(&Gate::Go), "idle");
    assert_eq!(gate_state(&Gate::Offline), "offline");
    assert_eq!(gate_state(&Gate::NotIdle("waiting".into())), "waiting");
    for gate in [Gate::Starting, Gate::SendSettling, Gate::NoAgent] {
        assert_ne!(gate_state(&gate), "idle", "{gate:?}");
        assert_ne!(gate_state(&gate), "offline", "{gate:?}");
    }
}

/// A pending card's reason names what its tasks hold the lane on first, then the gate's
/// own reason, then its place in the queue.
#[test]
fn a_pending_card_says_what_it_waits_on() {
    let busy = Gate::NotIdle("busy".into());
    assert_eq!(
        pending_outcome_reason("alpha", Some(&LaneHold::Working(6)), &busy, false, 0),
        "pending: @alpha is working on #6"
    );
    assert_eq!(
        pending_outcome_reason(
            "alpha",
            Some(&LaneHold::AwaitingClaim(3)),
            &Gate::Go,
            false,
            1
        ),
        "pending: @alpha was sent #3 and has not claimed it yet, behind 1 card"
    );
    assert_eq!(
        pending_outcome_reason(
            "alpha",
            Some(&LaneHold::Busy("busy".into())),
            &busy,
            false,
            0
        ),
        "alpha busy — reserved"
    );
    assert_eq!(
        pending_outcome_reason("alpha", Some(&LaneHold::Offline), &Gate::Offline, true, 2),
        "alpha is terminated — reserved, behind 2 cards"
    );
    assert_eq!(
        pending_outcome_reason("alpha", None, &Gate::NoAgent, false, 0),
        "no agent runs in alpha — reserved"
    );
    assert_eq!(
        pending_outcome_reason("alpha", None, &Gate::Go, false, 1),
        "pending: behind 1 card on @alpha"
    );
}

/// The pump skips a card whose send failed until its session reports again; another card
/// or a fresh heartbeat is tried.
#[test]
fn a_failed_send_waits_for_the_session_to_report_again() {
    let misses = SendMisses::default();
    assert!(!misses.skip("proj", "alpha", 5, "hb1"));
    misses.record("proj", "alpha", 5, "hb1");
    assert!(misses.skip("proj", "alpha", 5, "hb1"));
    assert!(!misses.skip("proj", "alpha", 5, "hb2"), "a fresh heartbeat");
    assert!(!misses.skip("proj", "alpha", 6, "hb1"), "another card");
    assert!(!misses.skip("proj", "bravo", 5, "hb1"), "another lane");
    misses.clear("proj", "alpha");
    assert!(!misses.skip("proj", "alpha", 5, "hb1"));
}

/// A task DB on this build's schema whose `session_flags` table is dropped: an older schema.
fn older_db(dir: &Path) -> PathBuf {
    let db = dir.join("tasks.db");
    #[allow(clippy::disallowed_methods)] // the test's own temp DB
    drop(SqliteBackend::open(&db.to_string_lossy()).unwrap());
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE session_flags")
        .unwrap();
    db
}

/// Whether the DB at `db` reads as this build's schema.
fn current(db: &Path) -> bool {
    let c = rusqlite::Connection::open(db).unwrap();
    keitora_tasks::existing::task_schema_version(&c).unwrap()
        == keitora_tasks::existing::expected_task_schema_version()
}

#[test]
fn a_write_creates_a_missing_db_and_opens_a_current_one() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = tmp.path().join("new").join("tasks.db");
    assert_eq!(write_open(&db, false).unwrap(), WriteOpen::Create);
    let store = task_store_at(&db, false).unwrap();
    block_on(store.create("me", "t", "", "normal", &[], None)).unwrap();
    drop(store);
    assert!(current(&db));
    assert_eq!(write_open(&db, false).unwrap(), WriteOpen::Current);
    request_store_at(&db, false).unwrap();
}

#[test]
fn an_older_task_schema_is_migrated_when_this_build_owns_the_cli() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = older_db(tmp.path());
    assert_eq!(write_open(&db, true).unwrap(), WriteOpen::Migrate);
    let store = task_store_at(&db, true).unwrap();
    block_on(store.create("me", "t", "", "normal", &[], None)).unwrap();
    drop(store);
    assert!(current(&db), "migrated in place");
    let tmp = tempfile::TempDir::new().unwrap();
    let db = older_db(tmp.path());
    request_store_at(&db, true).unwrap();
    assert!(current(&db), "the request rows' opener migrates it too");
}

#[test]
fn an_older_task_schema_is_refused_when_another_cli_may_read_it() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = older_db(tmp.path());
    let before = std::fs::read(&db).unwrap();
    for e in [
        task_store_at(&db, false).map(drop).unwrap_err(),
        request_store_at(&db, false).map(drop).unwrap_err(),
    ] {
        match e {
            BackendError::Unavailable(m) => assert!(
                m.contains("until the keitora CLI and Keitora run the same version"),
                "{m}"
            ),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(std::fs::read(&db).unwrap(), before, "left as it was");
    assert!(!current(&db));
}

/// A board dispatch that queues on a real project's bare shell says no agent runs there:
/// never "busy", which reads as a running agent.
#[test]
fn a_bare_shell_queues_with_its_own_reason() {
    assert_eq!(
        queue_reason(&Gate::NoAgent, "alpha", false),
        "no agent runs in alpha — reserved"
    );
    assert_eq!(
        queue_reason(&Gate::NoAgent, "alpha", true),
        "alpha is terminated — reserved"
    );
    assert_eq!(
        queue_reason(&Gate::NotIdle("busy".into()), "alpha", false),
        "alpha busy — reserved"
    );
    assert_eq!(
        queue_reason(&Gate::Offline, "alpha", false),
        "alpha busy — reserved"
    );
}

#[test]
fn only_fresh_requests_for_a_lane_running_an_agent_or_an_auto_pick_are_taken() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-03-01T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert!(takes_request(true, false, "2026-03-01 11:59:00", now));
    assert!(
        !takes_request(false, false, "2026-03-01 11:59:00", now),
        "a bare shell, or no shell of the app's"
    );
    assert!(
        takes_request(false, true, "2026-03-01 11:59:00", now),
        "an auto-pick names no lane"
    );
    assert!(
        !takes_request(true, false, "2026-03-01 11:40:00", now),
        "too old"
    );
    assert!(
        !takes_request(false, true, "2026-03-01 11:40:00", now),
        "too old"
    );
    assert!(
        !takes_request(true, false, "2026-03-01 12:05:00", now),
        "from the future"
    );
    assert!(!takes_request(true, false, "yesterday", now), "unreadable");
}

#[test]
fn a_delivered_dispatch_holds_its_lane_until_the_agent_writes_again() {
    let holds = SendHolds::default();
    let t0 = Instant::now();
    let idle = row("idle");
    assert!(
        !holds.settling("proj-core", "alpha", &idle, t0),
        "no hold yet"
    );
    holds.mark("proj-core", "alpha", &idle, t0);
    assert!(holds.settling("proj-core", "alpha", &idle, t0));
    assert!(
        !holds.settling("proj-core", "bravo", &idle, t0),
        "only that lane"
    );
    assert!(
        !holds.settling("other-proj", "alpha", &idle, t0),
        "only that project"
    );
    // The agent's hook writes busy: the hold ends, and is forgotten.
    assert!(!holds.settling("proj-core", "alpha", &row("busy"), t0));
    assert!(
        !holds.settling("proj-core", "alpha", &idle, t0),
        "forgotten"
    );
}

#[test]
fn a_hold_ends_on_a_fresh_heartbeat_or_after_the_settle_timeout() {
    let t0 = Instant::now();
    let idle = row("idle");
    let sent = Sent {
        at: t0,
        state: "idle".into(),
        heartbeat: idle.last_heartbeat.clone(),
    };
    assert!(held(&sent, &idle, t0 + Duration::from_secs(29)));
    assert!(!held(&sent, &idle, t0 + SEND_SETTLE));
    let mut again = idle.clone();
    again.last_heartbeat = "2026-01-01 00:00:05".into();
    assert!(!held(&sent, &again, t0), "the agent wrote idle again");
}

#[test]
fn the_detail_names_a_terminated_lane_else_the_refusal() {
    let refused = Err(PaneError::Refused(
        "the agent in @alpha isn't running".into(),
    ));
    assert_eq!(injection_detail(&refused, true), TERMINATED_DETAIL);
    assert_eq!(
        injection_detail(&refused, false),
        "the agent in @alpha isn't running"
    );
    assert_eq!(injection_detail(&Ok(()), true), "");
}

// ── On a Test home with its fake agents launched, over the fake host ──────────────────

// It launches agents, which start on Windows only for now.
mod launched {
    use keitora_surfaces::{Projects as _, Sessions as _, Tasks as _};
    use std::sync::Arc;

    use futures::executor::block_on;
    use keitora_surfaces::contract::World;
    use keitora_surfaces::tasks::{Priority, ALREADY_DISPATCHED};
    use keitora_surfaces::BackendError;
    use keitora_surfaces::SessionState;
    use keitora_tasks::{SqliteBackend, TaskBackend};
    use keitora_test_home::{FakeSource, TempHome, TestHome};

    use crate::opener::RecordingOpener;
    use crate::real::{Home, Live};
    use crate::sessions::fake::FakeHost;
    use crate::sessions::HostParts;

    /// The active project, its registry key, and its main worktree.
    const P: &str = "proj-core";
    const KEY: &str = "proj";
    const MAIN: &str = "proj";

    /// The built-in line a dispatch of task 1 ("Write the parser", no description) types.
    const LINE_1: &str = "Please pick up Keitora task #1. Run `./keitora task claim 1` to claim \
                          it, then implement it: Write the parser. . When your work is ready \
                          for review, commit it on a branch, push the branch to origin and \
                          open a pull request (unless the task says otherwise), then run \
                          `./keitora task review 1 --pr <PR URL>` and stop. Don't run `task done` unless a human has told you to; they usually do it after review.";

    struct Rig {
        b: Live,
        host: Arc<FakeHost>,
        sb: TempHome,
    }

    impl Rig {
        /// The project's task store, for reading what a dispatch recorded.
        fn store(&self) -> SqliteBackend {
            SqliteBackend::open_read_only(&self.sb.task_db(KEY)).unwrap()
        }

        /// `(decision, rationale)` of the newest audit row for task `id` on `wt`.
        fn last_log(&self, id: i64, wt: &str) -> Option<(String, String)> {
            block_on(self.store().dispatch_log_latest_for(id, wt))
                .unwrap()
                .map(|e| (e.decision, e.rationale))
        }

        fn assigned(&self, id: i64) -> Option<String> {
            block_on(self.store().get(id))
                .unwrap()
                .unwrap()
                .task
                .assigned_to
        }

        /// Launch `wt`'s session, then write its agent's hook row as `state`.
        fn running(&self, wt: &str, state: Option<SessionState>) {
            block_on(self.b.session_launch(P, wt, false)).unwrap();
            if let Some(state) = state {
                self.sb.write_hook(KEY, wt, state).unwrap();
            }
            self.host.clear();
        }

        /// The text typed into panes, and the keys pressed, in order.
        fn typed(&self) -> Vec<String> {
            self.host
                .io_calls()
                .into_iter()
                .filter(|c| c.starts_with("send-"))
                .collect()
        }
    }

    /// A Test home of the standard world with tasks and its fake agent CLIs (inert
    /// placeholders), and its home's backend launching them as the production launcher
    /// does, its sessions on the fake host (started).
    fn rig() -> Rig {
        let sb = TestHome::temp(&World::standard().with_tasks());
        sb.install_fake_agents(FakeSource::Placeholder).unwrap();
        let home = Home::new(&sb.run_settings().unwrap()).unwrap();
        let tuning = crate::real::tests::agent_tuning(
            sb.root(),
            &home,
            crate::sessions::fake::quick_tuning(Arc::default()),
        );
        let host = Arc::new(FakeHost::default());
        let b = crate::real::tests::quiet_sessions_tuned(
            home,
            Arc::new(RecordingOpener::default()),
            Some(HostParts::of(host.clone())),
            tuning,
        );
        block_on(b.wait_for_sessions()).unwrap();
        // The world's card sent to MAIN and never claimed would hold its lane.
        block_on(b.task_release(6)).unwrap();
        Rig { b, host, sb }
    }

    /// Keep `text` as MAIN's resume text, and owe it to MAIN's running session as a
    /// recovery resume does.
    fn owe_resume_text(r: &Rig, text: &str) {
        let s = r.b.state();
        let registry = s.registry_for_write().unwrap();
        #[allow(clippy::disallowed_methods)] // the registry from State::registry_for_write
        keitora_tasks::UserConfig::try_update_at(registry, |u| {
            u.set_resume_text(KEY, MAIN, Some(text))
        })
        .unwrap()
        .unwrap();
        let gen = s.session_gen(KEY, MAIN).expect("a running session");
        s.resume_texts.owe(P, MAIN, gen, std::time::Instant::now());
    }

    fn type_resume_texts(r: &Rig) {
        let s = r.b.state();
        crate::resume_text::type_owed(s, &s.load().unwrap());
    }

    #[test]
    fn a_resumed_lane_gets_its_resume_text_once_when_its_agent_is_idle() {
        let r = rig();
        // Its agent is still in a turn: nothing is typed, and the line stays owed.
        r.running(MAIN, Some(SessionState::Busy));
        owe_resume_text(&r, "/workflow resume");
        type_resume_texts(&r);
        assert_eq!(r.typed(), Vec::<String>::new());
        assert!(r.b.state().resume_texts.owed(P, MAIN).is_some());
        // Idle: typed, once.
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        type_resume_texts(&r);
        let pane = &r.host.panes()[0].pane_id;
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {pane} /workflow resume"),
                format!("send-keys {pane} Enter"),
            ]
        );
        assert_eq!(r.b.state().resume_texts.owed(P, MAIN), None);
        r.host.clear();
        type_resume_texts(&r);
        assert_eq!(r.typed(), Vec::<String>::new());
        // A task for the lane waits for that turn, as for another task's.
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched, "{out:?}");
        assert_eq!(r.typed(), Vec::<String>::new());
    }

    #[test]
    fn a_session_the_user_started_again_is_not_typed_into() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        owe_resume_text(&r, "/workflow resume");
        block_on(r.b.session_restart(P, MAIN, false)).unwrap();
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.host.clear();
        type_resume_texts(&r);
        assert_eq!(r.typed(), Vec::<String>::new());
        assert_eq!(r.b.state().resume_texts.owed(P, MAIN), None);
    }

    #[test]
    fn a_worktree_with_no_resume_text_is_owed_nothing() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        let s = r.b.state();
        let gen = s.session_gen(KEY, MAIN).unwrap();
        s.resume_texts.owe(P, MAIN, gen, std::time::Instant::now());
        type_resume_texts(&r);
        assert_eq!(r.typed(), Vec::<String>::new());
        assert_eq!(s.resume_texts.owed(P, MAIN), None);
    }

    /// A file dispatch's delivery note in the project's store, asked for by `asker`.
    fn file_note(r: &Rig, asker: &str) -> (i64, keitora_tasks::TaskSource) {
        let source = keitora_tasks::TaskSource {
            file: "work/dispatches/d-7.md".into(),
            commit: "0123abcd".into(),
            dispatch_id: "d-7".into(),
        };
        #[allow(clippy::disallowed_methods)] // the Test home's own temp DB
        let store = SqliteBackend::open(&r.sb.task_db(KEY).to_string_lossy()).unwrap();
        let note = block_on(store.create(asker, "Dispatch d-7", "", "normal", &[], None)).unwrap();
        block_on(store.set_source(note.id, asker, &source)).unwrap();
        (note.id, source)
    }

    fn status_of(r: &Rig, id: i64) -> String {
        block_on(r.store().get(id)).unwrap().unwrap().task.status
    }

    #[test]
    fn a_file_dispatch_types_a_pointer_closes_when_the_turn_ends_and_tells_the_asker() {
        use keitora_tasks::dispatch::{collapse, file_finished_line, file_line};
        const ASKER: &str = "alpha";
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        r.running(ASKER, Some(SessionState::Busy));
        let (note, source) = file_note(&r, ASKER);
        // The lane is told where the file is, and nothing about claiming a task.
        let out = block_on(r.b.dispatch_apply(MAIN, note)).unwrap();
        assert!(out.dispatched, "{out:?}");
        let main = r.b.session_map().unwrap().get(KEY, MAIN).unwrap().pane();
        let line = collapse(&file_line(&source));
        assert!(line.contains("work/dispatches/d-7.md") && line.contains("0123abcd"));
        assert!(!line.contains("task claim"));
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {} {line}", main.pane_id),
                format!("send-keys {} Enter", main.pane_id),
            ]
        );
        r.host.clear();
        // Until the agent's hook writes again the turn has not been seen: the note stays.
        r.b.poll_sessions_once();
        assert_eq!(status_of(&r, note), "open");
        // Its turn: still open while it works.
        r.sb.write_hook(KEY, MAIN, SessionState::Busy).unwrap();
        r.b.poll_sessions_once();
        assert_eq!(status_of(&r, note), "open");
        assert!(r.b.state().lane_notices.owed(P, ASKER).is_empty());
        // The turn ends: the note closes by itself and the asker is owed one line, which
        // waits for the asker to be idle.
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        assert_eq!(status_of(&r, note), "done");
        let told = collapse(&file_finished_line(&source, MAIN));
        assert_eq!(r.b.state().lane_notices.owed(P, ASKER), vec![told.clone()]);
        assert!(r.typed().is_empty(), "the asker is busy: {:?}", r.typed());
        r.sb.write_hook(KEY, ASKER, SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        let asker = r.b.session_map().unwrap().get(KEY, ASKER).unwrap().pane();
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {} {told}", asker.pane_id),
                format!("send-keys {} Enter", asker.pane_id),
            ]
        );
        assert!(r.b.state().lane_notices.owed(P, ASKER).is_empty());
        // Once: nothing more is typed anywhere.
        r.host.clear();
        r.b.poll_sessions_once();
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    #[test]
    fn a_file_dispatch_frees_its_lane_for_the_next_card_and_tells_no_one_who_is_not_a_lane() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        // Asked for by someone who is no worktree of the project.
        let (note, _) = file_note(&r, "someone");
        assert!(block_on(r.b.dispatch_apply(MAIN, note)).unwrap().dispatched);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(
            !out.dispatched,
            "it waits behind the file dispatch: {out:?}"
        );
        r.host.clear();
        r.sb.write_hook(KEY, MAIN, SessionState::Busy).unwrap();
        r.b.poll_sessions_once();
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        assert_eq!(status_of(&r, note), "done");
        // The same pass sent the card that waited.
        assert_eq!(
            r.last_log(1, MAIN),
            Some(("dispatched".into(), String::new()))
        );
        let pane = r.b.session_map().unwrap().get(KEY, MAIN).unwrap().pane();
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {} {LINE_1}", pane.pane_id),
                format!("send-keys {} Enter", pane.pane_id),
            ]
        );
    }

    #[test]
    fn an_idle_running_lane_gets_the_task_typed_in() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        assert_eq!(out.reason, None);
        let pane = &r.host.panes()[0].pane_id;
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {pane} {LINE_1}"),
                format!("send-keys {pane} Enter"),
            ]
        );
        assert_eq!(
            r.last_log(1, MAIN),
            Some(("dispatched".into(), String::new()))
        );
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
        // The board shows it sent.
        let board = block_on(r.b.board_snapshot()).unwrap();
        assert!(
            board
                .reservations
                .iter()
                .any(|s| s.task_id == 1 && s.worktree == MAIN),
            "{:?}",
            board.reservations
        );
        // A re-apply types nothing more.
        r.host.clear();
        let again = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(again.dispatched);
        assert_eq!(again.reason.as_deref(), Some(ALREADY_DISPATCHED));
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    #[test]
    fn configured_steps_are_typed_one_submitted_line_each() {
        let r = rig();
        let toml = r.sb.root().join("repos").join(KEY).join("keitora.toml");
        let mut text = std::fs::read_to_string(&toml).unwrap();
        assert!(!text.contains("[dispatch]"), "{text}");
        text.push_str("\n[dispatch]\nclaude_steps = [\"/clear\", \"  \", \"/go {task_number}: {task_title}\"]\n");
        std::fs::write(&toml, text).unwrap();
        r.running(MAIN, Some(SessionState::Idle));
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        let pane = &r.host.panes()[0].pane_id;
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {pane} /clear"),
                format!("send-keys {pane} Enter"),
                format!("send-text {pane} /go 0001: Write the parser"),
                format!("send-keys {pane} Enter"),
            ]
        );
    }

    #[test]
    fn a_lane_that_cannot_take_it_now_gets_it_queued() {
        // Busy, and its agent works on #3: the task waits there, pending.
        let r = rig();
        r.running("alpha", Some(SessionState::Busy));
        let out = block_on(r.b.dispatch_apply("alpha", 1)).unwrap();
        assert!(!out.dispatched);
        assert_eq!(
            out.reason.as_deref(),
            Some("pending: @alpha is working on #3")
        );
        assert_eq!(out.worktree.as_deref(), Some("alpha"));
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        assert_eq!(
            r.last_log(1, "alpha"),
            Some(("queued".into(), String::new()))
        );
        assert_eq!(r.assigned(1).as_deref(), Some("alpha"));

        // Starting: the pane runs but its agent hasn't written.
        let r = rig();
        r.running(MAIN, None);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert_eq!(
            (out.dispatched, out.reason.as_deref()),
            (false, Some("proj busy — reserved"))
        );
        assert!(r.typed().is_empty(), "{:?}", r.typed());

        // No running session: the hook row says idle, but nothing this backend bound runs.
        let r = rig();
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert_eq!(
            (out.dispatched, out.reason.as_deref()),
            (false, Some("proj busy — reserved"))
        );
        assert!(r.host.io_calls().is_empty(), "{:?}", r.host.io_calls());
    }

    #[test]
    fn a_terminated_lane_is_named_in_the_queued_reason() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        block_on(r.b.session_terminate(P, MAIN)).unwrap();
        r.host.clear();
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched);
        assert_eq!(out.reason.as_deref(), Some("proj is terminated — reserved"));
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        assert_eq!(r.last_log(1, MAIN), Some(("queued".into(), String::new())));
    }

    #[test]
    fn a_write_the_panes_refuse_leaves_it_pending_and_logs_the_failed_send() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        // The pane takes the line but not its Enter.
        refuse_enter(&r.host);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched);
        let reason = out.reason.unwrap();
        let why = reason
            .strip_prefix("could not send to @proj (")
            .and_then(|r| r.strip_suffix("); it stays pending"))
            .unwrap_or_else(|| panic!("{reason}"));
        assert_eq!(r.last_log(1, MAIN), Some(("failed".into(), why.into())));
        assert_eq!(
            r.assigned(1).as_deref(),
            Some(MAIN),
            "it stays pending there"
        );
        // The board shows the failed send on the card.
        let board = block_on(r.b.board_snapshot()).unwrap();
        assert_eq!(
            board
                .failures
                .iter()
                .map(|f| (f.task_id, f.worktree.as_str(), f.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, MAIN, why)]
        );
        // The pump doesn't retry it until the session reports again.
        r.host.clear();
        r.b.poll_sessions_once();
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    #[test]
    fn a_pending_card_goes_out_by_itself_once_the_card_ahead_is_claimed_and_done() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        let two = block_on(r.b.task_new("Another", "", Priority::Normal, vec![])).unwrap();
        let three = block_on(r.b.task_new("Yet another", "", Priority::Normal, vec![])).unwrap();
        assert!(block_on(r.b.dispatch_apply(MAIN, 1)).unwrap().dispatched);
        r.host.clear();
        // Sent and not claimed yet: the next ones wait on the lane, in order.
        let out = block_on(r.b.dispatch_apply(MAIN, two.id)).unwrap();
        assert_eq!(
            (out.dispatched, out.reason.as_deref()),
            (
                false,
                Some("pending: @proj was sent #1 and has not claimed it yet")
            )
        );
        let out = block_on(r.b.dispatch_apply(MAIN, three.id)).unwrap();
        assert_eq!(
            out.reason.as_deref(),
            Some("pending: @proj was sent #1 and has not claimed it yet, behind 1 card")
        );
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // The agent's turn: it claims #1 (busy), works, finishes it and goes idle.
        r.sb.write_hook(KEY, MAIN, SessionState::Busy).unwrap();
        block_on(r.b.task_claim(1, MAIN)).unwrap();
        r.b.poll_sessions_once();
        assert!(r.typed().is_empty(), "working: {:?}", r.typed());
        block_on(r.b.task_done(1, MAIN)).unwrap();
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        // The pump sent the lane's front card, and only it.
        assert_eq!(
            r.typed().len(),
            2,
            "one line and its Enter: {:?}",
            r.typed()
        );
        assert_eq!(
            r.last_log(two.id, MAIN),
            Some(("dispatched".into(), String::new()))
        );
        assert_eq!(
            r.last_log(three.id, MAIN),
            Some(("queued".into(), String::new()))
        );
    }

    #[test]
    fn a_lane_outside_the_pool_takes_nothing_and_a_one_click_dispatch_picks_a_pool_lane() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        block_on(r.b.set_worktree_dispatch(KEY, MAIN, false)).unwrap();
        match block_on(r.b.dispatch_apply(MAIN, 1)) {
            Err(BackendError::Invalid(m)) => assert_eq!(
                m,
                "@proj is not in the dispatch pool, so it takes no tasks; add it from its \
                 worktree menu"
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(r.assigned(1), None);
        let pool = block_on(r.b.board_snapshot()).unwrap().pool.unwrap();
        assert!(!pool.contains(&MAIN.to_string()), "{pool:?}");
        // Back in: the idle lane is the one picked, and the task goes out.
        block_on(r.b.set_worktree_dispatch(KEY, MAIN, true)).unwrap();
        let out = block_on(r.b.dispatch_apply("", 1)).unwrap();
        assert_eq!(out.worktree.as_deref(), Some(MAIN), "{out:?}");
        assert!(out.dispatched, "{out:?}");
    }

    #[test]
    fn a_lane_put_back_in_the_pool_sends_its_front_card_at_once() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Busy));
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched, "busy: {out:?}");
        // Out of the pool while it goes idle: nothing is sent.
        block_on(r.b.set_worktree_dispatch(KEY, MAIN, false)).unwrap();
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // Back in: the pending card goes out with the toggle, not on a later tick.
        block_on(r.b.set_worktree_dispatch(KEY, MAIN, true)).unwrap();
        assert_eq!(
            r.typed().len(),
            2,
            "one line and its Enter: {:?}",
            r.typed()
        );
        assert_eq!(
            r.last_log(1, MAIN),
            Some(("dispatched".into(), String::new()))
        );
    }

    #[test]
    fn refusals_come_before_anything_is_reserved_or_typed() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        assert!(matches!(
            block_on(r.b.dispatch_apply("ghost", 1)),
            Err(BackendError::Invalid(_))
        ));
        assert!(
            matches!(
                block_on(r.b.dispatch_apply(MAIN, 2)),
                Err(BackendError::Invalid(_))
            ),
            "blocked"
        );
        {
            let state = r.b.state();
            let _transfer = state.transfers.begin(P, MAIN).unwrap();
            assert_eq!(
                block_on(r.b.dispatch_apply(MAIN, 1)).unwrap_err(),
                BackendError::Invalid(
                    "a transfer or switch is in progress for worktree `proj`; try again when it \
                     finishes"
                        .into()
                )
            );
        }
        assert_eq!(r.assigned(1), None);
        assert_eq!(r.last_log(1, MAIN), None);
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    // ── CLI dispatch requests ──────────────────────────────────────────────────

    impl Rig {
        /// File a request as `keitora task dispatch` does, then run one poll tick.
        fn request(&self, id: i64, wt: &str) -> i64 {
            let req = self.sb.file_dispatch_request(KEY, id, wt, "bravo").unwrap();
            self.b.poll_sessions_once();
            req
        }

        /// `(status, reason)` of request `req`.
        fn request_row(&self, req: i64) -> (String, String) {
            let db = self.sb.task_db(KEY);
            let r = keitora_tasks::LocalStore::open_read_only(&db.to_string_lossy())
                .unwrap()
                .dispatch_request_get(req)
                .unwrap()
                .unwrap();
            (r.status, r.reason)
        }
    }

    fn applied() -> (String, String) {
        ("applied".into(), String::new())
    }

    fn refused(why: &str) -> (String, String) {
        ("refused".into(), why.into())
    }

    /// The pane refuses every Enter (a line typed is cleared again): a write the panes
    /// refuse once the gate let it through.
    fn refuse_enter(host: &FakeHost) {
        *keitora_core::locks::lock(&host.fail_key) = Some(crate::sessions::PaneKey::Enter);
    }

    /// `(status, reason)` as `refused` with a reason starting `head` and ending `tail`.
    fn refused_like(row: (String, String), head: &str, tail: &str) {
        assert_eq!(row.0, "refused", "{row:?}");
        assert!(row.1.starts_with(head) && row.1.ends_with(tail), "{row:?}");
    }

    #[test]
    fn a_request_to_an_idle_running_lane_is_typed_and_applied() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        let req = r.request(1, MAIN);
        assert_eq!(r.request_row(req), applied());
        let pane = &r.host.panes()[0].pane_id;
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {pane} {LINE_1}"),
                format!("send-keys {pane} Enter"),
            ]
        );
        assert_eq!(
            r.last_log(1, MAIN),
            Some(("dispatched".into(), String::new()))
        );
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
        // Taken once: a later tick leaves the resolved row alone.
        r.host.clear();
        r.b.poll_sessions_once();
        assert_eq!(r.request_row(req), applied());
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // Asked again, whatever the session does: it is already there, idempotently.
        let again = r.request(1, MAIN);
        assert_eq!(
            r.request_row(again),
            ("applied".into(), ALREADY_DISPATCHED.into())
        );
        r.sb.write_hook(KEY, MAIN, SessionState::Busy).unwrap();
        let busy = r.request(1, MAIN);
        assert_eq!(
            r.request_row(busy),
            ("applied".into(), ALREADY_DISPATCHED.into())
        );
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN), "still reserved there");
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    #[test]
    fn a_request_a_lane_cannot_take_now_assigns_it_pending() {
        let r = rig();
        r.running("alpha", Some(SessionState::Busy));
        let req = r.request(1, "alpha");
        assert_eq!(
            r.request_row(req),
            ("applied".into(), "pending: @alpha is working on #3".into())
        );
        assert_eq!(r.assigned(1).as_deref(), Some("alpha"));
        assert_eq!(
            r.last_log(1, "alpha"),
            Some(("queued".into(), String::new()))
        );
        // Not running at all, or no such worktree: no agent runs there, so it is left as
        // filed (for an app that runs one, until it expires).
        for wt in [MAIN, "ghost"] {
            let req = r.request(1, wt);
            assert_eq!(
                r.request_row(req),
                ("pending".into(), String::new()),
                "{wt}"
            );
        }
        // A blocked task, and one held on another lane.
        let req = r.request(2, "alpha");
        assert_eq!(r.request_row(req), refused("task #2 is blocked by #1"));
        assert!(r.typed().is_empty(), "{:?}", r.typed());

        // Starting: the pane runs but its agent hasn't written: assigned, pending.
        let r = rig();
        r.running(MAIN, None);
        let req = r.request(1, MAIN);
        assert_eq!(
            r.request_row(req),
            ("applied".into(), "proj busy — reserved".into())
        );
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // A request for a lane outside the pool is refused.
        block_on(r.b.set_worktree_dispatch(KEY, MAIN, false)).unwrap();
        let req = r.request(1, MAIN);
        refused_like(
            r.request_row(req),
            "@proj is not in the dispatch pool",
            "menu",
        );
    }

    #[test]
    fn a_request_whose_send_misses_leaves_it_pending_and_logs_the_failed_send() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        refuse_enter(&r.host);
        let req = r.request(1, MAIN);
        let (status, reason) = r.request_row(req);
        assert_eq!(status, "applied", "{reason}");
        assert!(
            reason.starts_with("could not send to @proj (")
                && reason.ends_with("); it stays pending"),
            "{reason}"
        );
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
        assert_eq!(r.last_log(1, MAIN).unwrap().0, "failed");
    }

    #[test]
    fn an_auto_pick_request_names_the_lane_it_went_to() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        let req = r.request(1, "");
        assert_eq!(r.request_row(req), applied());
        let row = keitora_tasks::LocalStore::open_read_only(&r.sb.task_db(KEY).to_string_lossy())
            .unwrap()
            .dispatch_request_get(req)
            .unwrap()
            .unwrap();
        assert_eq!(row.worktree, MAIN, "the idle pool lane");
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
        assert_eq!(r.typed().len(), 2, "{:?}", r.typed());
    }

    #[test]
    fn an_old_request_expires_unprocessed() {
        let r = rig();
        // Filed and aged before the lane runs its agent, so no pass can take it before then
        // (one that sees it aged refuses it the same way).
        let req = r.sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        rusqlite::Connection::open(r.sb.task_db(KEY))
            .unwrap()
            .execute(
                "UPDATE dispatch_requests SET created_at = datetime('now', '-11 minutes') \
                 WHERE id = ?1",
                [req],
            )
            .unwrap();
        r.running(MAIN, Some(SessionState::Idle));
        r.b.poll_sessions_once();
        assert_eq!(
            r.request_row(req),
            refused("expired: no running Keitora app picked it up in time")
        );
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        assert_eq!(r.assigned(1), None);
    }

    // ── The fork's dispatch workflow off: upstream's dispatch ─────────────────────

    /// The line upstream's dispatch types for task 1: it finishes with `task done`.
    const UPSTREAM_LINE_1: &str = "Please pick up Keitora task #1. Run `./keitora task claim \
                                   1` to claim it, then implement it: Write the parser. . When \
                                   finished, run `./keitora task done 1`.";

    fn workflow_off(r: &Rig) {
        use keitora_surfaces::Settings as _;
        block_on(r.b.set_dispatch_workflow(false)).unwrap();
        r.host.clear();
    }

    #[test]
    fn with_the_workflow_off_a_drop_types_upstreams_line_into_an_idle_lane() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        workflow_off(&r);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        let pane = &r.host.panes()[0].pane_id;
        assert_eq!(
            r.typed(),
            vec![
                format!("send-text {pane} {UPSTREAM_LINE_1}"),
                format!("send-keys {pane} Enter"),
            ]
        );
        // No pool, and the board knows the workflow is off.
        let board = block_on(r.b.board_snapshot()).unwrap();
        assert!(board.dispatch_workflow_off && board.pool.is_none());
        let wts = block_on(r.b.worktrees()).unwrap();
        assert!(wts.dispatch_workflow_off);
        // One-click Dispatch is refused.
        match block_on(r.b.dispatch_apply("", 1)) {
            Err(BackendError::Invalid(m)) => {
                assert_eq!(m, keitora_surfaces::rules::WORKFLOW_OFF_AUTO)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn with_the_workflow_off_a_busy_lane_queues_it_and_never_sends_it_by_itself() {
        let r = rig();
        r.running("alpha", Some(SessionState::Busy));
        // Out of the pool counts for nothing without the workflow.
        block_on(r.b.set_worktree_dispatch(KEY, "alpha", false)).unwrap();
        workflow_off(&r);
        let out = block_on(r.b.dispatch_apply("alpha", 1)).unwrap();
        assert!(!out.dispatched, "{out:?}");
        assert_eq!(out.reason.as_deref(), Some("alpha busy — reserved"));
        assert_eq!(r.assigned(1).as_deref(), Some("alpha"));
        assert_eq!(
            r.last_log(1, "alpha"),
            Some(("queued".into(), String::new()))
        );
        // The lane goes idle: no pump sends it.
        block_on(r.b.task_done(3, "alpha")).unwrap();
        r.sb.write_hook(KEY, "alpha", SessionState::Idle).unwrap();
        r.b.poll_sessions_once();
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // Dispatched again by hand, it goes out.
        assert!(block_on(r.b.dispatch_apply("alpha", 1)).unwrap().dispatched);
    }

    #[test]
    fn with_the_workflow_off_a_request_is_refused_unless_the_session_is_idle() {
        let r = rig();
        r.running("alpha", Some(SessionState::Busy));
        workflow_off(&r);
        let req = r.request(1, "alpha");
        refused_like(
            r.request_row(req),
            "@alpha is busy",
            "(queue it on the board instead)",
        );
        assert_eq!(r.assigned(1), None, "nothing reserved");
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        // An idle lane takes it.
        r.running(MAIN, Some(SessionState::Idle));
        let req = r.request(1, MAIN);
        assert_eq!(r.request_row(req), applied());
        assert_eq!(r.typed().len(), 2, "{:?}", r.typed());
        assert_eq!(r.assigned(1).as_deref(), Some(MAIN));
    }

    #[test]
    fn with_the_workflow_off_a_request_whose_send_misses_leaves_nothing_reserved() {
        let r = rig();
        r.running(MAIN, Some(SessionState::Idle));
        workflow_off(&r);
        refuse_enter(&r.host);
        let req = r.request(1, MAIN);
        refused_like(
            r.request_row(req),
            "could not send to @proj",
            "; nothing is left reserved",
        );
        assert_eq!(r.assigned(1), None);
        assert_eq!(
            r.last_log(1, MAIN),
            Some(("released".into(), "nothing was sent".into()))
        );
    }

    /// A backend with no sessions runs no agent, so it takes no request: only the one
    /// backend over the Test home, so no other poll races it.
    #[test]
    fn without_sessions_requests_are_left_alone() {
        let sb = TestHome::temp(&World::standard().with_tasks());
        sb.install_fake_agents(FakeSource::Placeholder).unwrap();
        let req = sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        let b = crate::real::tests::quiet(
            Home::new(&sb.run_settings().unwrap()).unwrap(),
            Arc::new(RecordingOpener::default()),
        );
        b.poll_sessions_once();
        let row = keitora_tasks::LocalStore::open_read_only(&sb.task_db(KEY).to_string_lossy())
            .unwrap()
            .dispatch_request_get(req)
            .unwrap()
            .unwrap();
        assert_eq!((row.status, row.reason), ("pending".into(), String::new()));
    }
}

// ── On real projects (a Test home), over the fake host ─────────────────────────────────

// It launches agents, which start on Windows only for now.
mod real_projects {
    use keitora_surfaces::{Sessions as _, Tasks as _};
    use std::sync::Arc;

    use futures::executor::block_on;
    use keitora_surfaces::contract::World;
    use keitora_surfaces::tasks::Priority;
    use keitora_surfaces::SessionState;
    use keitora_tasks::{SqliteBackend, TaskBackend};

    use keitora_test_home::{TempHome, TestHome};

    use crate::opener::RecordingOpener;
    use crate::real::{Home, Live};
    use crate::sessions::fake::{FakeHost, Procs, BARE_SHELL};
    use crate::sessions::pane_io::PaneProcesses;
    use crate::sessions::HostParts;

    const P: &str = "proj-core";
    const KEY: &str = "proj";
    const MAIN: &str = "proj";
    /// The pid a scripted agent runs as in a pane.
    const AGENT: u32 = 7001;
    /// Where a user's own agent CLI might be installed.
    const CLAUDE: &str = if cfg!(unix) {
        "/Users/x/.local/bin/claude"
    } else {
        r"C:\Users\x\.local\bin\claude.exe"
    };
    /// A program that is no agent.
    const NODE: &str = if cfg!(unix) {
        "/opt/homebrew/bin/node"
    } else {
        r"C:\Program Files\nodejs\node.exe"
    };

    struct Rig {
        b: Live,
        host: Arc<FakeHost>,
        sb: TempHome,
    }

    impl Rig {
        fn store(&self) -> SqliteBackend {
            SqliteBackend::open_read_only(&self.sb.task_db(KEY)).unwrap()
        }

        /// The `status.db` this home reads (missing unless a test writes it: no other
        /// Keitora app holds it).
        fn status_db(&self) -> std::path::PathBuf {
            self.sb.home().join("status.db")
        }

        fn typed(&self) -> Vec<String> {
            self.host
                .io_calls()
                .into_iter()
                .filter(|c| c.starts_with("send-"))
                .collect()
        }

        /// The app's shell in `wt`, and its agent's hook row as `state`.
        fn shell(&self, wt: &str, state: SessionState) {
            block_on(self.b.session_launch(P, wt, false)).unwrap();
            self.sb.write_hook(KEY, wt, state).unwrap();
            self.host.clear();
        }

        /// The pane's foreground process is the program at `image` (besides its shell).
        fn runs(&self, image: &str) {
            *keitora_core::locks::lock(&self.host.procs) = Procs::Fixed(Ok(PaneProcesses {
                shell_pid: Some(BARE_SHELL),
                pids: vec![AGENT],
            }));
            keitora_core::locks::lock(&self.host.images).insert(AGENT, image.to_string());
        }

        fn request_row(&self, req: i64) -> (String, String) {
            let r =
                keitora_tasks::LocalStore::open_read_only(&self.sb.task_db(KEY).to_string_lossy())
                    .unwrap()
                    .dispatch_request_get(req)
                    .unwrap()
                    .unwrap();
            (r.status, r.reason)
        }
    }

    /// A Test home of the standard world with tasks, and its home's backend with `shape`
    /// shaping it (permissions), on the fake host (sessions started) with the `tuning` made
    /// for that home, if any.
    fn rig_with(
        shape: impl FnOnce(Home) -> Home,
        tuning: impl FnOnce(&TestHome) -> Option<crate::sessions::SessionTuning>,
    ) -> Rig {
        let sb = TestHome::temp(&World::standard().with_tasks());
        let tuning = tuning(&sb);
        let home = shape(Home::new(&sb.run_settings().unwrap()).unwrap());
        let host = Arc::new(FakeHost::default());
        let parts = Some(HostParts::of(host.clone()));
        let opener = Arc::new(RecordingOpener::default());
        let b = match tuning {
            Some(t) => crate::real::tests::quiet_sessions_tuned(home, opener, parts, t),
            None => crate::real::tests::quiet_sessions(home, opener, parts),
        };
        block_on(b.wait_for_sessions()).unwrap();
        // The world's card sent to MAIN and never claimed would hold its lane.
        block_on(b.task_release(6)).unwrap();
        Rig { b, host, sb }
    }

    /// Real projects on a Test home: plain shells in every worktree (no agent launched),
    /// its sessions on the fake host.
    fn rig() -> Rig {
        rig_with(|h| h, |_| None)
    }

    // ── An agent the app launched through a shim ─────────────────────────────────

    /// Real projects on a Test home (its `status.db` missing), with agents on live lanes
    /// launched through `.cmd` shims (as npm installs a CLI; empty, never-run files) and a
    /// launch's hooks naming a temp `keitora`; its shells on the fake host.
    fn shim_rig() -> Rig {
        let r = rig_with(
            |h| h,
            |th| {
                let bin = th
                    .root()
                    .join("hook-bin")
                    .join(keitora_test_home::exe_name("keitora"));
                std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
                keitora_core::hooks::claude::write_executable(&bin, "");
                let bin = bin.display().to_string();
                // On Unix an npm shim is a script.
                let shims = th.root().join("live-bin");
                std::fs::create_dir_all(&shims).unwrap();
                #[cfg(unix)]
                keitora_core::hooks::claude::write_executable(
                    &shims.join("claude"),
                    "#!/usr/bin/env node\n",
                );
                Some(crate::sessions::SessionTuning {
                    live_launcher: Arc::new(
                        crate::sessions::launcher::FakeLauncher::with_cmd_shims(shims),
                    ),
                    hook_live: Arc::new(move || crate::hooks::LivePaths {
                        on_path: Some(bin.clone()),
                        ..Default::default()
                    }),
                    ..crate::sessions::fake::quick_tuning(Arc::default())
                })
            },
        );
        r
    }

    /// The pid of `MAIN`'s shell in a shim rig's pane (the fake host's first pane).
    const SHIM_SHELL: u32 = BARE_SHELL;

    /// `MAIN`'s lane launched with its agent through a shim, idle; its pane's foreground
    /// is then `node.exe` (the CLI's interpreter) beside the shell.
    fn shim_lane(r: &Rig) {
        block_on(r.b.session_launch(P, MAIN, false)).unwrap();
        let b = r.b.session_map().unwrap().get(KEY, MAIN).unwrap();
        assert!(b.via_shim, "{b:?}");
        r.sb.write_hook(KEY, MAIN, SessionState::Idle).unwrap();
        r.node_runs();
        r.host.clear();
    }

    impl Rig {
        /// The pane's foreground: its shell and `node.exe`.
        fn node_runs(&self) {
            *keitora_core::locks::lock(&self.host.procs) = Procs::Fixed(Ok(PaneProcesses {
                shell_pid: Some(SHIM_SHELL),
                pids: vec![SHIM_SHELL, AGENT],
            }));
            keitora_core::locks::lock(&self.host.images).insert(AGENT, NODE.to_string());
        }

        /// The pane's foreground: its shell alone.
        fn shell_only(&self) {
            *keitora_core::locks::lock(&self.host.procs) = Procs::Fixed(Ok(PaneProcesses {
                shell_pid: Some(SHIM_SHELL),
                pids: vec![SHIM_SHELL],
            }));
        }
    }

    /// A lane the app launched through a shim runs its agent while a process besides
    /// its shell runs (the CLI under `node.exe`), and not once the shell is alone.
    #[test]
    fn a_shim_launched_lane_runs_its_agent_through_its_interpreter() {
        let r = shim_rig();
        shim_lane(&r);
        assert!(r.b.state().pane_runs_agent(KEY, MAIN));
        assert!(r.b.state().runs_agent_lane(P, MAIN));
        r.shell_only();
        assert!(!r.b.state().pane_runs_agent(KEY, MAIN));
        assert!(!r.b.state().runs_agent_lane(P, MAIN));
    }

    /// A lane whose launch is still under way is not running to any reader outside the
    /// launch, whatever its binding says; it is again once the launch settles.
    #[test]
    fn a_lane_whose_launch_is_under_way_reads_as_not_running() {
        use keitora_core::transfer::{PaneControl, PaneError};

        let r = shim_rig();
        shim_lane(&r);
        let state = r.b.state();
        let sessions = r.b.sessions.as_ref().unwrap().0.clone();
        let panes = crate::sessions::pane_io::SessionPanes {
            sessions: sessions.clone(),
            state: Arc::downgrade(state),
        };
        let handoff = crate::sessions::pane_io::HandoffPanes::new(sessions, Arc::downgrade(state));
        let key = keitora_core::session::SessionKey {
            project: P.into(),
            worktree: MAIN.into(),
        };
        let map = r.b.session_map().unwrap();
        let listed = |r: &Rig| {
            let user = r.b.state().load().unwrap();
            let se = &r.b.sessions.as_ref().unwrap().0;
            let overlay = se.overlay(&r.b.state().view, &user);
            overlay.apply(P, &[], Vec::new()).len()
        };
        let gen = map.get(KEY, MAIN).unwrap().gen;
        assert!(state.pane_runs_agent(KEY, MAIN));
        assert!(state.runs_agent_lane(P, MAIN));
        assert_eq!(state.session_gen(KEY, MAIN), Some(gen));
        assert!(panes.is_live(&key));
        assert_eq!(panes.live_gen(&key), Ok(Some(gen)));
        assert_eq!(state.live_sessions(keitora_tasks::CliKind::Claude).len(), 1);
        assert_eq!(listed(&r), 1);

        map.set_pending(KEY, MAIN, true);
        let refused = PaneError::Refused("the agent in @proj isn't running".into());
        assert!(!state.pane_runs_agent(KEY, MAIN));
        assert!(!state.runs_agent_lane(P, MAIN));
        assert_eq!(state.session_gen(KEY, MAIN), None);
        assert!(!panes.is_live(&key));
        assert_eq!(panes.live_gen(&key), Ok(None));
        assert_eq!(panes.write_line(&key, "go", 0), Err(refused.clone()));
        assert_eq!(handoff.write_line(&key, "go", 0), Err(refused));
        assert_eq!(panes.kill(&key, gen), Ok(()));
        assert!(map.get_raw(KEY, MAIN).is_some(), "a kill closes nothing");
        assert!(state
            .live_sessions(keitora_tasks::CliKind::Claude)
            .is_empty());
        assert_eq!(listed(&r), 0);

        map.set_pending(KEY, MAIN, false);
        assert!(state.pane_runs_agent(KEY, MAIN));
        assert!(state.runs_agent_lane(P, MAIN));
        assert_eq!(state.session_gen(KEY, MAIN), Some(gen));
        assert!(panes.is_live(&key));
        assert_eq!(panes.live_gen(&key), Ok(Some(gen)));
        assert_eq!(state.live_sessions(keitora_tasks::CliKind::Claude).len(), 1);
        assert_eq!(listed(&r), 1);
    }

    /// An idle agent the app launched through a shim takes a dispatch.
    #[test]
    fn a_shim_launched_idle_agent_gets_the_task_typed_in() {
        let r = shim_rig();
        shim_lane(&r);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        let typed = r.typed();
        assert_eq!(typed.len(), 2, "{typed:?}");
        assert!(typed[0].contains("Keitora task #1"), "{typed:?}");
    }

    // ── Real projects with a status file ──────────────────────────────────────────────

    /// Real projects on a Test home, its `status.db` missing unless a test writes one, its
    /// shells on the fake host; and where that `status.db` is.
    fn status_rig() -> (Rig, std::path::PathBuf) {
        let r = rig();
        let status = r.status_db();
        (r, status)
    }

    /// Keitora's Claude hooks in `MAIN`'s worktree, as the hook writer installs them.
    fn install_hooks(r: &Rig) {
        let dir = r.sb.root().join("repos").join(MAIN).join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        let v = keitora_core::hooks::claude::merged_hooks_settings(
            serde_json::json!({}),
            r"C:\Users\x\bin\keitora.exe",
        );
        std::fs::write(dir.join("settings.local.json"), v.to_string()).unwrap();
    }

    /// A lane whose shell runs the user's agent, idle, with the hooks installed.
    fn agent_lane(r: &Rig) {
        r.shell(MAIN, SessionState::Idle);
        r.runs(CLAUDE);
        install_hooks(r);
    }

    // ── The installed Keitora writes the user's status.db ─────────────────────────────

    /// Only the installed Keitora's own build publishes the user's `status.db` on real
    /// projects it serves: it takes the free lease, writes each project's presence (open
    /// with a lane), and its own lease doesn't stop its serving, while another app's does.
    #[test]
    fn the_installed_keitora_publishes_the_user_s_status_db_and_serves_under_its_lease() {
        let r = rig();
        let state = std::sync::Arc::clone(r.b.state());
        let home = state.home();
        let Some(target) = home.status_target() else {
            panic!("the installed Keitora publishes on real projects it serves");
        };
        let link = crate::status::StatusLink::start(target);
        let status = r.status_db();
        let reader = keitora_tasks::StatusReader::open(&status).unwrap().unwrap();
        let writer = reader.writer().unwrap().unwrap();
        assert_eq!(writer.instance_id, link.instance_id());
        // The writer row carries the app's version, as the Run settings give it.
        let versioned = home.clone().with_host(crate::real::HostEnv {
            app_version: "9.8.7",
            ..crate::real::HostEnv::for_tests()
        });
        assert_eq!(versioned.status_target().unwrap().version, "9.8.7");
        // Before the link names itself, its own fresh lease reads as another app's.
        assert!(!home.live_requests_open());
        home.set_status_owner(link.instance_id());
        assert!(home.live_requests_open(), "its own lease is no other app");
        link.pass(&state, keitora_tasks::now_ms(), None);
        // Rows are by project name: the registry key's project.
        let name = state
            .configs_by_key(&state.load().unwrap())
            .into_iter()
            .find(|(k, _)| k == KEY)
            .map(|(_, pc)| pc.project.name)
            .unwrap();
        let row = reader.app_project(&name).unwrap().unwrap();
        assert!(row.open, "a project with a lane is open");
        assert_eq!(row.watcher_state, "running");
        // It gives the file up; another app takes it: serving stops.
        drop(link);
        assert_eq!(reader.writer().unwrap(), None);
        assert!(
            reader.app_project(&name).unwrap().is_none(),
            "its rows go with it"
        );
        let _app = app_holds(&status);
        assert!(!home.live_requests_open());
    }

    /// The installed Keitora recreates a `status.db` it can't use when no live writer holds
    /// it: the damaged file is replaced by its own, whose lease it takes.
    #[test]
    fn an_unusable_status_db_with_no_live_writer_is_recreated() {
        let r = rig();
        let status = r.status_db();
        std::fs::write(&status, b"not a status database").unwrap();
        let target = r.b.state().home().status_target().unwrap();
        let link = crate::status::StatusLink::start(target);
        assert_eq!(
            keitora_core::health::FindingSink::lease(&link),
            keitora_core::status::publisher::LeaseState::Owned
        );
        let reader = keitora_tasks::StatusReader::open(&status).unwrap().unwrap();
        let writer = reader.writer().unwrap().unwrap();
        assert_eq!(writer.instance_id, link.instance_id());
        drop(link);
    }

    /// A Keitora app holding the user's `status.db` (just acquired: not ready yet).
    fn app_holds(status: &std::path::Path) -> keitora_tasks::StatusWriter {
        app_held_at(status, keitora_tasks::now_ms())
    }

    /// A Keitora app that took the user's `status.db` at `at_ms` and wrote nothing since.
    fn app_held_at(status: &std::path::Path, at_ms: i64) -> keitora_tasks::StatusWriter {
        let mut w = keitora_tasks::StatusWriter::open(status).unwrap();
        let me = keitora_tasks::WriterIdentity {
            instance_id: "app".into(),
            pid: 42,
            version: "0.0.0-test".into(),
            started_at: at_ms,
        };
        w.try_acquire(&me, at_ms).unwrap();
        w
    }

    // ── Lane views (the installed Keitora's, under its status lease) ──────────────────

    /// A status lease the tests hold or lose at will.
    struct Lease {
        owned: std::cell::Cell<bool>,
        generation: std::cell::Cell<u64>,
    }

    impl Lease {
        fn held() -> Lease {
            Lease {
                owned: std::cell::Cell::new(true),
                generation: std::cell::Cell::new(1),
            }
        }
    }

    impl crate::flows::lane_views::ViewLease for Lease {
        fn owned(&self) -> bool {
            self.owned.get()
        }
        fn generation(&self) -> u64 {
            self.generation.get()
        }
    }

    /// The agent list the fake server answers: `MAIN`'s pane `p1` running Claude.
    fn agent_says(r: &Rig, status: &str, scs: u64, cs: Option<u64>) {
        *keitora_core::locks::lock(&r.host.agent_list) =
            Some(vec![crate::sessions::fake::fake_agent(
                "p1", "t1", "claude", status, scs, cs,
            )]);
    }

    /// Passes of `engine` at `at` seconds after `t0`.
    fn lease_pass(
        r: &Rig,
        engine: &crate::flows::lane_views::LaneViews,
        lease: &Lease,
        t0: std::time::Instant,
        at: f64,
    ) {
        let at = std::time::Duration::from_secs_f64(at);
        let ms = i64::try_from(at.as_millis()).unwrap();
        engine.pass(r.b.state(), lease, t0 + at, 1_800_000_000_000 + ms);
    }

    // ── The installed Keitora publishes its session views ─────────────────────────────────

    /// The installed build's link with the lane views as on its poll: its lease, the
    /// views' pass, then the link's.
    fn views_pass(
        r: &Rig,
        engine: &crate::flows::lane_views::LaneViews,
        link: &crate::status::StatusLink,
        now: i64,
    ) {
        engine.pass(r.b.state(), link, std::time::Instant::now(), now);
        link.pass(r.b.state(), now, Some(engine));
        link.beat(now);
    }

    /// With the lease and a read of the agents, the lane's view reads fresh for the CLI, the
    /// link reads up with the snapshot; a failed read sets the link down and the lane stale,
    /// so the CLI reads the hook rows; a lease lost forgets the views; dropping the link
    /// deletes its rows.
    #[test]
    fn the_installed_keitora_publishes_its_session_views() {
        let (r, status) = status_rig();
        agent_lane(&r);
        agent_says(&r, "idle", 41, Some(7));
        let state = std::sync::Arc::clone(r.b.state());
        let target = state.home().status_target().unwrap();
        let link = crate::status::StatusLink::start(target);
        state.home().set_status_owner(link.instance_id());
        let engine = crate::flows::lane_views::LaneViews::new();
        let now = keitora_tasks::now_ms();
        views_pass(&r, &engine, &link, now);
        let reader = keitora_tasks::StatusReader::open(&status).unwrap().unwrap();
        let read = reader.project_status(P, now).engine_read(MAIN);
        assert!(
            matches!(&read, keitora_tasks::EngineRead::Fresh { view: Some(v), .. }
                if v.agent == "present"),
            "{read:?}"
        );
        let facts = link.link_facts().unwrap();
        assert_eq!(facts.link, keitora_core::status::ServerLink::Up);
        assert!(facts.last_snapshot_at.is_some());
        let since = facts.since_ms;
        // A second pass keeps the link's `since`: it changes only with the link.
        views_pass(&r, &engine, &link, now + 2_500);
        assert_eq!(link.link_facts().unwrap().since_ms, since);
        // The server stops answering: link down, the lane stale (the hooks' to read).
        *keitora_core::locks::lock(&r.host.fail_agents) = Some(crate::sessions::HostError::Failed(
            "the server isn't answering".into(),
        ));
        views_pass(&r, &engine, &link, now + 5_000);
        assert_eq!(
            link.link_facts().unwrap().link,
            keitora_core::status::ServerLink::Down
        );
        let read = reader.project_status(P, now + 5_000).engine_read(MAIN);
        assert!(
            matches!(read, keitora_tasks::EngineRead::NotReady { .. }),
            "{read:?}"
        );
        // Gone with the link.
        drop(link);
        assert!(
            reader.sessions(P).unwrap().is_empty(),
            "its rows go with it"
        );
    }

    /// A read that answered too long ago (a pass that returned early) is a failed one.
    #[test]
    fn an_old_read_publishes_the_views_stale() {
        let (r, status) = status_rig();
        agent_lane(&r);
        agent_says(&r, "idle", 41, Some(7));
        let state = std::sync::Arc::clone(r.b.state());
        let link = crate::status::StatusLink::start(state.home().status_target().unwrap());
        let engine = crate::flows::lane_views::LaneViews::new();
        let now = keitora_tasks::now_ms();
        engine.pass(&state, &link, std::time::Instant::now(), now);
        // No engine pass since: its read is 30 s old by the link's pass.
        let later = now + 30_000;
        link.pass(&state, later, Some(&engine));
        link.beat(later);
        assert_eq!(
            link.link_facts().unwrap().link,
            keitora_core::status::ServerLink::Down
        );
        let reader = keitora_tasks::StatusReader::open(&status).unwrap().unwrap();
        assert!(matches!(
            reader.project_status(P, later).engine_read(MAIN),
            keitora_tasks::EngineRead::NotReady { .. }
        ));
    }

    /// The health checks read a lane as stale exactly when the status file publishes its row
    /// stale (one pass, both read): a fresh view of a present agent whose hooks are silent
    /// raises `hooks_vs_herdr`; a failed read publishes the row stale and the check stays
    /// silent.
    #[test]
    fn the_health_checks_read_a_lane_as_stale_as_the_status_file_publishes_it() {
        let (r, status) = status_rig();
        agent_lane(&r);
        agent_says(&r, "idle", 41, Some(7));
        let state = std::sync::Arc::clone(r.b.state());
        let link = crate::status::StatusLink::start(state.home().status_target().unwrap());
        state.home().set_status_owner(link.instance_id());
        let engine = crate::flows::lane_views::LaneViews::new();
        let reader = keitora_tasks::StatusReader::open(&status).unwrap().unwrap();
        // Its hook row says offline the whole time.
        #[allow(clippy::disallowed_methods)] // the Test home's own store
        let store = keitora_tasks::LocalStore::open(&r.sb.task_db(KEY).to_string_lossy()).unwrap();
        store.session_upsert(MAIN, "offline", None, None).unwrap();
        // Both read at `now`: whether the row is published stale, and whether the check fired.
        let both_read = |now: i64| {
            views_pass(&r, &engine, &link, now);
            let row = reader
                .sessions(P)
                .unwrap()
                .into_iter()
                .find(|s| s.worktree == MAIN)
                .expect("a row for the lane");
            let mut m = quiet_monitor();
            let feeds = crate::health::Feeds {
                launches: &|_: &keitora_core::session::SessionKey| None,
                views: Some(&engine),
                link: link.link_facts(),
            };
            m.evaluate(&state, std::time::Instant::now(), now, feeds);
            let fired = monitor_finding(&m, keitora_core::health::HOOKS_VS_HERDR).is_some();
            (row.stale, fired)
        };
        let t0 = keitora_tasks::now_ms();
        both_read(t0);
        assert_eq!(
            both_read(t0 + 31_000),
            (false, true),
            "fresh, and its hooks silent"
        );
        *keitora_core::locks::lock(&r.host.fail_agents) = Some(crate::sessions::HostError::Failed(
            "the server isn't answering".into(),
        ));
        assert_eq!(both_read(t0 + 33_000), (true, false), "a failed read");
        *keitora_core::locks::lock(&r.host.fail_agents) = None;
        assert_eq!(both_read(t0 + 35_000), (false, true), "read again");
        drop(link);
    }

    // ── The health checks over the lane views ─────────────────────────────────────────

    /// A health monitor evaluated only when asked.
    fn quiet_monitor() -> crate::health::HealthMonitor {
        crate::health::HealthMonitor::new(crate::health::HealthParts::for_tests(), None)
    }

    /// `MAIN`'s `check` finding in `list`, if any.
    fn main_finding(
        list: &[keitora_surfaces::HealthFinding],
        check: &str,
    ) -> Option<keitora_surfaces::HealthFinding> {
        list.iter()
            .find(|f| f.project == P && f.worktree == MAIN && f.check_id == check)
            .cloned()
    }

    fn monitor_finding(
        m: &crate::health::HealthMonitor,
        check: &str,
    ) -> Option<keitora_surfaces::HealthFinding> {
        main_finding(&keitora_core::locks::lock(&m.list()), check)
    }

    /// One poll tick derives the lane views before the health monitor's turn, so the monitor
    /// judges the tick's own read: an agent seen half a minute ago whose hooks stay silent
    /// is reported, which a read as old as that sighting would keep silent.
    #[test]
    fn one_poll_tick_derives_the_views_before_the_health_checks_read_them() {
        let (r, _status) = status_rig();
        agent_lane(&r);
        agent_says(&r, "idle", 41, Some(7));
        let state = Arc::clone(r.b.state());
        let target = state.home().status_target().unwrap();
        let link = Arc::new(crate::status::StatusLink::start(target));
        assert!(crate::flows::lane_views::ViewLease::owned(&*link));
        #[allow(clippy::disallowed_methods)] // the Test home's own store
        let store = keitora_tasks::LocalStore::open(&r.sb.task_db(KEY).to_string_lossy()).unwrap();
        store.session_upsert(MAIN, "offline", None, None).unwrap();
        let engine = Arc::new(crate::flows::lane_views::LaneViews::new());
        // The views' first sight of the agent, too long ago to be a fresh read now.
        let earlier = std::time::Instant::now() - std::time::Duration::from_secs(31);
        engine.pass(&state, &*link, earlier, keitora_tasks::now_ms() - 31_000);
        let poller = crate::poll::Poller::new();
        poller.publish_status(Arc::downgrade(&link));
        poller.track_views(Arc::clone(&engine));
        poller.watch_health(quiet_monitor());
        poller.run_once(&state);
        assert_eq!(poller.panics(), 0);
        let f = main_finding(&poller.health_list(), keitora_core::health::HOOKS_VS_HERDR)
            .expect("judged on the tick's own read");
        assert_eq!(f.severity, keitora_surfaces::Severity::Warn);
        drop(link);
    }

    /// Without the lease nothing is read and no view is kept; a lease lost forgets the
    /// views it had.
    #[test]
    fn without_the_lease_no_view_is_derived_and_memory_is_forgotten() {
        let (r, _status) = status_rig();
        agent_lane(&r);
        agent_says(&r, "idle", 41, Some(7));
        let engine = crate::flows::lane_views::LaneViews::new();
        let lease = Lease::held();
        let t0 = std::time::Instant::now();
        lease_pass(&r, &engine, &lease, t0, 0.0);
        assert_eq!(engine.views().0.len(), 1, "a view under the lease");
        lease.owned.set(false);
        lease_pass(&r, &engine, &lease, t0, 1.0);
        assert!(engine.views().0.is_empty(), "no lease, no views");
    }

    #[test]
    fn task_changes_land_in_the_home_s_task_db() {
        let r = rig();
        let t = block_on(r.b.task_new("Live one", "", Priority::High, vec![])).unwrap();
        block_on(r.b.task_claim(t.id, MAIN)).unwrap();
        let got = block_on(r.store().get(t.id)).unwrap().unwrap();
        assert_eq!(got.task.assigned_to.as_deref(), Some(MAIN));
        block_on(r.b.task_done(t.id, MAIN)).unwrap();
        block_on(r.b.task_delete(t.id)).unwrap();
        assert!(block_on(r.store().get(t.id)).unwrap().is_none());
    }

    #[test]
    fn a_task_db_is_created_when_a_write_finds_none() {
        let r = rig();
        let db = r.sb.task_db(KEY);
        r.b.settle_background_reads();
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", db.display()));
        }
        assert!(!db.exists(), "the test's own delete took");
        let t = block_on(r.b.task_new("x", "", Priority::Normal, vec![])).unwrap();
        assert!(db.is_file(), "the write made the DB");
        assert_eq!(
            block_on(r.store().get(t.id)).unwrap().unwrap().task.title,
            "x"
        );
    }

    /// A dispatch types only into a pane that runs the worktree's agent: a bare shell, or a
    /// shell running another program, gets it reserved and queued there with nothing typed;
    /// once the agent runs in it, the dispatch goes in.
    #[test]
    fn a_dispatch_types_only_into_a_pane_that_runs_the_agent() {
        let r = rig();
        r.shell(MAIN, SessionState::Idle);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched, "{out:?}");
        r.runs(NODE);
        assert!(!block_on(r.b.dispatch_apply(MAIN, 1)).unwrap().dispatched);
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        r.runs(CLAUDE);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        assert_eq!(r.typed().len(), 2, "{:?}", r.typed());
    }

    /// The app's shell with no agent in it is never typed into: the task is reserved
    /// and queued there. Nor is one running another program.
    #[test]
    fn a_bare_shell_queues_the_dispatch() {
        let r = rig();
        r.shell(MAIN, SessionState::Idle);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched, "{out:?}");
        assert_eq!(
            out.reason.as_deref(),
            Some("no agent runs in proj — reserved"),
            "queued, never claimed running"
        );
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        let t = block_on(r.store().get(1)).unwrap().unwrap();
        assert_eq!(t.task.assigned_to.as_deref(), Some(MAIN), "reserved");
        let others = match cfg!(unix) {
            true => [
                "/bin/zsh",
                "/Users/x/bin/claude-helper",
                "/Users/x/bin/codex",
            ],
            false => [
                r"C:\Windows\System32\cmd.exe",
                r"C:\Users\x\bin\claude-helper.exe",
                r"C:\Users\x\bin\codex.exe",
            ],
        };
        for image in [NODE].into_iter().chain(others) {
            r.runs(image);
            let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
            assert!(!out.dispatched, "{image}: {out:?}");
        }
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    /// An idle agent the user started in the app's shell takes the dispatch.
    #[test]
    fn an_idle_agent_in_the_app_s_shell_gets_the_task_typed_in() {
        let r = rig();
        r.shell(MAIN, SessionState::Idle);
        r.runs(CLAUDE);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(out.dispatched, "{out:?}");
        let typed = r.typed();
        assert_eq!(typed.len(), 2, "{typed:?}");
        assert!(typed[0].contains("Keitora task #1"), "{typed:?}");
        assert!(typed[1].ends_with(" Enter"), "{typed:?}");
    }

    #[test]
    fn a_busy_agent_queues_the_dispatch() {
        let r = rig();
        r.shell(MAIN, SessionState::Busy);
        r.runs(CLAUDE);
        let out = block_on(r.b.dispatch_apply(MAIN, 1)).unwrap();
        assert!(!out.dispatched, "{out:?}");
        assert!(r.typed().is_empty(), "{:?}", r.typed());
    }

    /// Real projects open a shell in every worktree: a CLI request is taken only for the
    /// lane whose pane runs an agent. The bare shells' rows (one in the same project, one in
    /// another) stay exactly as filed (not claimed, not answered), with no reservation and
    /// no audit row for their tasks.
    #[test]
    fn a_dispatch_request_for_a_bare_shell_lane_is_left_as_filed() {
        use crate::sessions::SessionHost as _;
        const OTHER: &str = "shared-tools";
        let r = rig();
        // Shells in three worktrees, every hook row idle.
        for (project, key, wt) in [(P, KEY, MAIN), (P, KEY, "alpha"), (OTHER, OTHER, "bravo")] {
            block_on(r.b.session_launch(project, wt, false)).unwrap();
            r.sb.write_hook(key, wt, SessionState::Idle).unwrap();
        }
        // The user starts an agent in the main worktree's shell only.
        let main = r.b.session_map().unwrap().get(KEY, MAIN).unwrap().pane();
        r.host
            .run_agent(
                &main,
                std::path::Path::new(CLAUDE),
                crate::sessions::AgentArgs::none(),
            )
            .unwrap();
        let alpha_task = block_on(r.b.task_new("For alpha", "", Priority::Normal, vec![]))
            .unwrap()
            .id;
        #[allow(clippy::disallowed_methods)] // the Test home's own temp DB
        let other_store = SqliteBackend::open(&r.sb.task_db(OTHER).to_string_lossy()).unwrap();
        let bravo_task = block_on(other_store.create("me", "For bravo", "", "normal", &[], None))
            .unwrap()
            .id;
        drop(other_store);
        let ours = r.sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        let to_alpha =
            r.sb.file_dispatch_request(KEY, alpha_task, "alpha", "proj")
                .unwrap();
        let to_bravo =
            r.sb.file_dispatch_request(OTHER, bravo_task, "bravo", "proj")
                .unwrap();
        let row = |key: &str, id: i64| {
            keitora_tasks::LocalStore::open_read_only(&r.sb.task_db(key).to_string_lossy())
                .unwrap()
                .dispatch_request_get(id)
                .unwrap()
                .unwrap()
        };
        let (alpha_before, bravo_before) = (row(KEY, to_alpha), row(OTHER, to_bravo));
        r.host.clear();
        r.b.poll_sessions_once();
        assert_eq!(r.request_row(ours), ("applied".into(), String::new()));
        assert_eq!(
            row(KEY, to_alpha),
            alpha_before,
            "a bare shell's row, as filed"
        );
        assert_eq!(
            row(OTHER, to_bravo),
            bravo_before,
            "a bare shell's row, as filed"
        );
        for (key, task, wt) in [(KEY, alpha_task, "alpha"), (OTHER, bravo_task, "bravo")] {
            let store = SqliteBackend::open_read_only(&r.sb.task_db(key)).unwrap();
            let t = block_on(store.get(task)).unwrap().unwrap();
            assert_eq!(t.task.assigned_to, None, "{wt}: nothing reserved");
            let log = block_on(store.dispatch_log_for(task)).unwrap();
            assert!(log.is_empty(), "{wt}: no audit row: {log:?}");
        }
        let typed = r.typed();
        assert_eq!(typed.len(), 2, "{typed:?}");
        assert!(
            typed.iter().all(|c| c.contains(main.pane_id.as_str())),
            "typed only into the agent's pane: {typed:?}"
        );
    }

    /// CLI requests are served for a lane whose pane runs an agent; a request for another
    /// worktree stays pending, as filed.
    #[test]
    fn requests_are_served_for_lanes_running_an_agent_only() {
        let r = rig();
        r.shell(MAIN, SessionState::Idle);
        r.runs(CLAUDE);
        let other =
            r.sb.file_dispatch_request(KEY, 2, "alpha", "bravo")
                .unwrap();
        let ours = r.sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        r.b.poll_sessions_once();
        assert_eq!(r.request_row(ours), ("applied".into(), String::new()));
        assert_eq!(
            r.request_row(other),
            ("pending".into(), String::new()),
            "no agent runs there: left as filed"
        );
        assert_eq!(r.typed().len(), 2, "{:?}", r.typed());
    }

    /// A rig whose `MAIN` shell runs the agent, idle, and the request filed for it (task 1),
    /// with the host's record cleared.
    fn agent_lane_with_request() -> (Rig, i64) {
        let r = rig();
        r.shell(MAIN, SessionState::Idle);
        r.runs(CLAUDE);
        let req = r.sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        r.host.clear();
        (r, req)
    }

    /// A dispatch request left exactly as filed (nothing typed, nothing reserved).
    fn left_as_filed(r: &Rig, req: i64) {
        assert_eq!(r.request_row(req), ("pending".into(), String::new()));
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        let t = block_on(r.store().get(1)).unwrap().unwrap();
        assert_eq!(t.task.assigned_to, None, "nothing reserved");
    }

    /// While a Keitora app holds the user's `status.db`, the requests are its to serve: even
    /// the app's own agent lane's stays as filed.
    #[test]
    fn requests_wait_while_a_keitora_app_holds_the_status_file() {
        let (r, req) = agent_lane_with_request();
        let w = app_holds(&r.status_db());
        r.b.poll_sessions_once();
        left_as_filed(&r, req);
        drop(w);
    }

    /// A `status.db` the gate can't read keeps it shut (it fails closed).
    #[test]
    fn an_unreadable_status_file_keeps_requests_waiting() {
        let (r, req) = agent_lane_with_request();
        std::fs::write(r.status_db(), b"not a database").unwrap();
        r.b.poll_sessions_once();
        left_as_filed(&r, req);
    }

    /// A request older than its age is refused as expired, unprocessed: nothing typed or
    /// reserved, even for a lane whose agent could take it.
    #[test]
    fn an_expired_dispatch_request_is_refused_unprocessed() {
        let r = rig();
        // Filed and aged while the lane's shell is bare, so no pass can take it before then.
        r.shell(MAIN, SessionState::Idle);
        let req = r.sb.file_dispatch_request(KEY, 1, MAIN, "bravo").unwrap();
        rusqlite::Connection::open(r.sb.task_db(KEY))
            .unwrap()
            .execute(
                "UPDATE dispatch_requests SET created_at = datetime('now', '-11 minutes') \
                 WHERE id = ?1",
                [req],
            )
            .unwrap();
        r.runs(CLAUDE);
        r.host.clear();
        r.b.poll_sessions_once();
        assert_eq!(
            r.request_row(req),
            (
                "refused".into(),
                "expired: no running Keitora app picked it up in time".into()
            )
        );
        assert!(r.typed().is_empty(), "{:?}", r.typed());
        let t = block_on(r.store().get(1)).unwrap().unwrap();
        assert_eq!(t.task.assigned_to, None, "nothing reserved");
    }

    /// An app that went away (its heartbeat long stale) no longer holds the requests back.
    #[test]
    fn an_app_that_exited_lets_this_one_serve_again() {
        let (r, req) = agent_lane_with_request();
        let gone = keitora_tasks::now_ms() - 10 * keitora_tasks::STATUS_FRESH_MS;
        drop(app_held_at(&r.status_db(), gone));
        r.b.poll_sessions_once();
        assert_eq!(r.request_row(req), ("applied".into(), String::new()));
    }
}
