//! The fake server through this crate's own client and port, with a real program in its
//! terminal: this test binary, started again as [`stand_in`].
#![allow(clippy::disallowed_methods)] // the stand-in program is a process of its own

use std::io::{BufRead as _, Write as _};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use keitora_term::stream::{ClientMsg, Link, LinkMsg, Size, StreamPort, WireEndReason};

use super::*;
use crate::{ClientEvent, ControlError, LinkPolicy, RexClient, RexPane, RexPort};

const CALL: Duration = Duration::from_secs(20);
const PATIENCE: Duration = Duration::from_secs(30);
/// Set only for the program a test starts in a fake terminal.
const STAND_IN: &str = "KEITORA_TEST_FAKE_REX_PROGRAM";

/// The program a test terminal runs: says it works, answers each line with what it got and
/// that it waits, and ends on `quit`. Only when started as that program.
#[test]
fn stand_in() {
    if std::env::var_os(STAND_IN).is_none() {
        return;
    }
    let mut out = std::io::stdout();
    let mut say = |text: String| {
        out.write_all(text.as_bytes()).unwrap();
        out.flush().unwrap();
    };
    let block = std::env::var("REX_BLOCK").unwrap_or_default();
    say(format!(
        "\nstand-in ready in {block}\n\x1b]7501;state=working:app=claude\x1b\\"
    ));
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        if line == "quit" {
            std::process::exit(3);
        }
        say(format!("got <{line}>\n\x1b]7501;state=idle:app=claude\x07"));
    }
}

fn call(client: &RexClient, method: &str, payload: Value) -> Result<Value, ControlError> {
    client.call(method, payload, CALL)
}

fn code(result: Result<Value, ControlError>) -> String {
    match result {
        Err(ControlError::Api(e)) => e.code,
        other => panic!("not a refusal: {other:?}"),
    }
}

/// A session with a terminal whose programs are stand-ins: its ids.
fn session(client: &RexClient, label: &str) -> RexPane {
    let options = json!({"shell": "/bin/fake-shell", "env": {STAND_IN: "1"}});
    let layout = json!({"block": {"flavor": SHELL_FLAVOR, "options": options}});
    let payload = json!({"label": label, "initial_windows": [{"layout": layout}]});
    let reply = call(client, "session.create", payload).unwrap();
    let session = reply["session_id"].as_str().unwrap();
    let block = reply["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap();
    RexPane::new(session, block).unwrap()
}

/// The line that runs this test binary as the stand-in, the way this system's session host
/// types it.
fn run_line() -> String {
    let exe = std::env::current_exe().unwrap();
    let test = "--exact fake::tests::stand_in";
    match cfg!(windows) {
        true => format!("\"{}\" {test} & exit\r", exe.display()),
        false => format!("exec '{}' {test}\r", exe.display()),
    }
}

fn screen(client: &RexClient, pane: &RexPane) -> String {
    let args = json!({"format": "text", "trim": true});
    let reply = client.call_terminal(pane, "format", args, CALL).unwrap();
    reply["content"].as_str().unwrap().to_owned()
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "never saw {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The names of the terminal events heard until one is `last`.
fn events_to(heard: &std_mpsc::Receiver<ClientEvent>, last: &str) -> Vec<String> {
    let mut names = Vec::new();
    loop {
        let event = match heard.recv_timeout(PATIENCE) {
            Ok(ClientEvent::Event(event)) => event,
            Ok(_) => continue,
            Err(_) => panic!("never heard {last}: {names:?}"),
        };
        let inner = &event.payload["event"];
        let name = match inner["type"].as_str() {
            Some("block_event") => inner["payload"]["name"].as_str().unwrap().to_owned(),
            Some(other) => other.to_owned(),
            None => event.kind.clone(),
        };
        names.push(name);
        if names.last().is_some_and(|n| n == last) {
            return names;
        }
    }
}

/// Receives until the link's output holds `text`; what came after it is kept too.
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

#[test]
fn a_typed_line_is_read_as_the_fake_shell_reads_it() {
    let run = |path: &str, words: &[&str], replaces| Line::Run {
        path: path.to_owned(),
        words: words.iter().map(|w| (*w).to_owned()).collect(),
        replaces,
    };
    for (typed, want) in [
        ("", Line::Empty),
        ("  ", Line::Empty),
        ("exit", Line::Exit),
        ("echo a  b", Line::Echo("a  b".into())),
        (
            r#""C:\Users\x\bin\claude.exe" & exit"#,
            run(r"C:\Users\x\bin\claude.exe", &[], false),
        ),
        (
            r#""C:\Program Files\x\codex.exe" resume --last & exit"#,
            run(
                r"C:\Program Files\x\codex.exe",
                &["resume", "--last"],
                false,
            ),
        ),
        (
            "exec '/Users/me/bin/claude'",
            run("/Users/me/bin/claude", &[], true),
        ),
        (
            "exec '/Users/me/bin/claude' --continue",
            run("/Users/me/bin/claude", &["--continue"], true),
        ),
        (r#""C:\x\claude.exe""#, Line::Unknown),
        (r#""C:\x\claude.exe"--continue & exit"#, Line::Unknown),
        (r#""" & exit"#, Line::Unknown),
        ("exec /Users/me/bin/claude", Line::Unknown),
        ("ls", Line::Unknown),
    ] {
        assert_eq!(parse_line(typed), want, "{typed}");
    }
}

#[test]
fn reports_are_found_whatever_chunks_they_come_in() {
    let stream = b"a\x1b[31mb\x1b]7501;state=working:app=codex\x1b\\c\x1b]0;title\x07\
        \x1b]7501;state=blocked:kind=permission\x07\x1b\x1b]7501;state=clear\x1b\\";
    let whole = Reports::default().feed(stream);
    assert_eq!(
        whole,
        [
            "state=working:app=codex",
            "state=blocked:kind=permission",
            "state=clear"
        ]
    );
    for cut in 1..stream.len() {
        let mut reports = Reports::default();
        let mut found = reports.feed(&stream[..cut]);
        found.extend(reports.feed(&stream[cut..]));
        assert_eq!(found, whole, "cut at {cut}");
    }
    // One that never ends is given up on, and the next is still found.
    let mut reports = Reports::default();
    assert_eq!(reports.feed(b"\x1b]7501;"), [""; 0]);
    assert_eq!(reports.feed(&[b'x'; 5000]), [""; 0]);
    assert_eq!(reports.feed(b"\x1b]7501;state=done\x07"), ["state=done"]);
}

#[test]
fn a_report_makes_the_programs_record() {
    assert_eq!(
        record_of("state=working:app=claude:title=aGk="),
        Some(Some(
            json!({"id": null, "state": "working", "app": "claude", "title": "hi"})
        ))
    );
    assert_eq!(
        record_of("state=blocked:kind=permission:later=1"),
        Some(Some(
            json!({"id": null, "state": "blocked", "kind": "permission"})
        ))
    );
    assert_eq!(record_of("state=clear"), Some(None));
    for unknown in ["state=napping", "app=claude", "state", ""] {
        assert_eq!(record_of(unknown), None, "{unknown}");
    }
}

#[test]
fn the_plain_screen_leaves_the_escape_sequences_out() {
    let shown =
        b"$ ech\x08cho hi  \r\n\x1b[1mhi\x1b[0m\x1b]0;t\x07 \x1b_rex1;1;{}\x1b\\there\t!\r\n\r\n$ ";
    assert_eq!(plain(shown, false), "$ eccho hi  \nhi there\t!\n\n$ ");
    assert_eq!(plain(shown, true), "$ eccho hi\nhi there\t!\n\n$");
    assert_eq!(plain(b"", true), "");
}

// What a call on the wrong thing is answered with, by the codes the real server uses.
#[test]
fn calls_are_refused_by_rexs_codes() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    assert_eq!(client.connect(CALL).unwrap(), REVISION);
    let status = call(&client, "server.status", json!({})).unwrap();
    assert_eq!(status["pid"], std::process::id());
    let pane = session(&client, "proj");
    let other = "session:00000000-0000-7000-8000-0000000000ff";
    let at = |session: &str| json!({"session_id": session, "block_id": pane.block()});

    let attach = |session: &str| call(&client, "session.attach", json!({"session_id": session}));
    assert_eq!(code(attach(other)), "session_not_found");
    // Nothing of a session is served before the connection is attached to it.
    for method in ["session.list_blocks", "session.destroy", "block.close"] {
        assert_eq!(code(call(&client, method, at(pane.session()))), "conflict");
    }
    let process = |pane: &RexPane| client.call_terminal(pane, "process", json!({}), CALL);
    assert_eq!(code(process(&pane)), "conflict");
    assert!(attach(pane.session()).unwrap()["client_id"].is_string());

    let elsewhere = RexPane::new(pane.session(), "block:00000000-0000-7000-8000-0000000000ff");
    assert_eq!(code(process(&elsewhere.unwrap())), "not_found");
    assert_eq!(
        code(client.call_terminal(&pane, "later", json!({}), CALL)),
        "method_not_found"
    );
    assert_eq!(
        code(call(&client, "session.later", at(pane.session()))),
        "method_not_found"
    );
    assert_eq!(
        code(client.call_terminal(&pane, "write", json!({}), CALL)),
        "bad_request"
    );
    let flavor = json!({"block": {"flavor": "com.example.other"}});
    let payload = json!({"initial_windows": [{"layout": flavor}]});
    assert_eq!(code(call(&client, "session.create", payload)), "not_found");
    assert_eq!(server.labels(), ["proj"]);
}

// The fake shell alone: it echoes, runs its few lines, and its `exit` takes the block away
// while the session stays.
#[test]
fn the_fake_shell_echoes_runs_its_lines_and_ends() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "proj");
    let heard = client.events();
    let attached = json!({"session_id": pane.session()});
    call(&client, "session.attach", attached.clone()).unwrap();
    assert_eq!(screen(&client, &pane), "$");

    let write = |data: &str| {
        let wrote = client.call_terminal(&pane, "write", json!({"data": data}), CALL);
        assert_eq!(wrote.unwrap()["bytes_written"], data.len());
    };
    write("echo hix\x7f there\rlost\x03\rnonsense\r");
    assert_eq!(
        screen(&client, &pane),
        "$ echo hi there\nhi there\n$ lost^C\n$\n$ nonsense\nfake shell: not a line it knows\n$"
    );
    let process = client
        .call_terminal(&pane, "process", json!({}), CALL)
        .unwrap();
    assert_eq!(process["child"], process["foreground"]);
    assert_eq!(process["child"]["name"], "fake-shell");
    let status = client.call_terminal(&pane, "program_status", json!({}), CALL);
    assert_eq!(status.unwrap(), json!({"records": []}));

    // A rendering longer than one answer is read on in parts.
    let args = json!({"format": "text", "max_bytes": 10});
    let first = client.call_terminal(&pane, "format", args, CALL).unwrap();
    let (id, total) = (
        first["id"].as_u64().unwrap(),
        first["total"].as_u64().unwrap(),
    );
    let mut text = first["content"].as_str().unwrap().to_owned();
    assert_eq!((text.len(), first.get("eof")), (10, None));
    loop {
        let args = json!({"id": id, "offset": text.len(), "max_bytes": 7});
        let part = client
            .call_terminal(&pane, "blob_read", args, CALL)
            .unwrap();
        text += part["data"].as_str().unwrap();
        if part["eof"] == true {
            break;
        }
    }
    assert_eq!(text.len() as u64, total);
    assert!(text.ends_with("not a line it knows\n$ "), "{text:?}");

    write("exit\r");
    assert_eq!(
        events_to(&heard, "block_closed"),
        ["child_exited", "block_closed"]
    );
    assert_eq!(
        code(client.call_terminal(&pane, "process", json!({}), CALL)),
        "not_found"
    );
    let blocks = call(&client, "session.list_blocks", attached.clone()).unwrap();
    assert_eq!(blocks, json!({"blocks": []}));
    assert_eq!(server.labels(), ["proj"]);
    call(&client, "session.destroy", attached.clone()).unwrap();
    assert_eq!(
        events_to(&heard, "session_destroyed"),
        ["session_destroyed"]
    );
    assert_eq!(
        code(call(&client, "session.attach", attached)),
        "session_not_found"
    );
    assert_eq!(server.labels(), [""; 0]);
}

// A whole session through the port and the blocking client: a program is started by the line
// a host types, shown through the port, typed to through it, seen in the terminal's process
// and status, and its end ends the stream and the block.
#[test]
fn a_program_runs_in_a_terminal_and_its_end_ends_the_stream() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "keitora/h0/alpha");
    let heard = client.events();
    call(
        &client,
        "session.attach",
        json!({"session_id": pane.session()}),
    )
    .unwrap();

    let port = RexPort::new(server.endpoint().clone());
    let link = port.open(&pane.pane_id(), Size::new(100, 30), 500).unwrap();
    let Ok(LinkMsg::Snapshot(first)) = link.recv() else {
        panic!("a Snapshot comes first");
    };
    assert_eq!((first.cols, first.rows), (100, 30));
    assert!(String::from_utf8_lossy(first.ansi()).contains(PROMPT));

    let mut seen = String::new();
    link.send(ClientMsg::Input(run_line().into_bytes()))
        .unwrap();
    let ready = format!("stand-in ready in {}\r\n", pane.block());
    output_with(&*link, &mut seen, &ready);
    assert_eq!(
        events_to(&heard, "program_status_changed"),
        ["process_changed", "program_status_changed"]
    );
    let process = client
        .call_terminal(&pane, "process", json!({}), CALL)
        .unwrap();
    let exe = std::env::current_exe().unwrap();
    assert_eq!(process["foreground"]["path"], exe.to_str().unwrap());
    assert_ne!(process["foreground"]["pid"], std::process::id());
    assert_eq!(process["foreground"]["argv"][2], "fake::tests::stand_in");
    // A program a Unix host starts takes its shell's place; a Windows one runs under it.
    let under_shell = process["child"]["pid"] == std::process::id();
    assert_eq!(under_shell, cfg!(windows), "{process}");
    let state = || {
        let status = client.call_terminal(&pane, "program_status", json!({}), CALL);
        status.unwrap()["records"][0]["state"]
            .as_str()
            .map(str::to_owned)
    };
    assert_eq!(state().as_deref(), Some("working"));

    link.send(ClientMsg::Input(b"hello there\r".to_vec()))
        .unwrap();
    output_with(&*link, &mut seen, "got <hello there>\r\n");
    wait_for("the program waiting", || {
        (state().as_deref() == Some("idle")).then_some(())
    });
    assert!(screen(&client, &pane).ends_with("got <hello there>"));

    // A second stream starts from the screen as it is now.
    let again = port.open(&pane.pane_id(), Size::new(100, 30), 500).unwrap();
    let Ok(LinkMsg::Snapshot(later)) = again.recv() else {
        panic!("a Snapshot comes first");
    };
    assert!(String::from_utf8_lossy(later.ansi()).contains("got <hello there>"));

    link.send(ClientMsg::Input(b"quit\r".to_vec())).unwrap();
    for link in [&link, &again] {
        let ended = wait_for("the stream's end", || match link.recv() {
            Ok(LinkMsg::Ended(why)) => Some(why),
            Ok(_) => None,
            Err(e) => panic!("{e:?}"),
        });
        assert_eq!(ended, WireEndReason::PaneExited);
    }
    let names = events_to(&heard, "block_closed");
    assert_eq!(names[names.len() - 2..], ["child_exited", "block_closed"]);
    assert_eq!(
        code(client.call_terminal(&pane, "process", json!({}), CALL)),
        "not_found"
    );
}

// A program that is not there ends its shell, as either typed line does.
#[test]
fn a_line_naming_no_program_ends_the_shell() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "proj");
    let heard = client.events();
    call(
        &client,
        "session.attach",
        json!({"session_id": pane.session()}),
    )
    .unwrap();
    let data = "exec '/nowhere/at/all/claude'\r";
    let wrote = client.call_terminal(&pane, "write", json!({"data": data}), CALL);
    wrote.unwrap();
    assert_eq!(
        events_to(&heard, "block_closed"),
        ["child_exited", "block_closed"]
    );
}

// A session destroyed, a block closed and a dropped server each end the program in it, and a
// connection that is hung up on comes back to the sessions as they were.
#[test]
fn programs_end_with_their_terminal_and_sessions_outlive_a_hang_up() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let panes = [1, 2, 3].map(|n| session(&client, &format!("proj-{n}")));
    let pid_of = |pane: &RexPane| {
        let attach = json!({"session_id": pane.session()});
        call(&client, "session.attach", attach).unwrap();
        let wrote = client.call_terminal(pane, "write", json!({"data": run_line()}), CALL);
        wrote.unwrap();
        wait_for("the program", || {
            screen(&client, pane)
                .contains("stand-in ready")
                .then_some(())
        });
        let process = client
            .call_terminal(pane, "process", json!({}), CALL)
            .unwrap();
        process["foreground"]["pid"].as_u64().unwrap() as u32
    };
    let pids = panes.each_ref().map(pid_of);

    server.hang_up();
    assert!(client.closed_within(PATIENCE));
    assert_eq!(server.labels(), ["proj-1", "proj-2", "proj-3"]);
    // The new connection is attached to nothing.
    let at = |pane: &RexPane| json!({"session_id": pane.session(), "block_id": pane.block()});
    assert_eq!(
        code(call(&client, "block.close", at(&panes[0]))),
        "conflict"
    );
    for pane in &panes {
        call(
            &client,
            "session.attach",
            json!({"session_id": pane.session()}),
        )
        .unwrap();
    }
    let heard = client.events();
    call(&client, "block.close", at(&panes[0])).unwrap();
    assert_eq!(events_to(&heard, "block_closed"), ["block_closed"]);
    call(&client, "session.destroy", at(&panes[1])).unwrap();
    assert_eq!(
        events_to(&heard, "session_destroyed"),
        ["session_destroyed"]
    );
    assert_eq!(server.labels(), ["proj-1", "proj-3"]);
    drop(server);
    for pid in pids {
        wait_for("the program's end", || (!alive(pid)).then_some(()));
    }
}

/// Whether the process `pid` still runs.
/// A policy that notices a silent server in a fraction of a second.
fn quick(patience: Duration) -> LinkPolicy {
    LinkPolicy {
        ping_every: Duration::from_millis(40),
        silence_limit: Duration::from_millis(200),
        resume_patience: patience,
    }
}

fn attach(client: &RexClient, pane: &RexPane) {
    let attach = json!({"session_id": pane.session()});
    call(client, "session.attach", attach).unwrap();
}

/// The next thing heard that says a connection was made.
fn next_connection(heard: &std_mpsc::Receiver<ClientEvent>) -> ClientEvent {
    loop {
        match heard.recv_timeout(PATIENCE) {
            Ok(ClientEvent::Event(_) | ClientEvent::Missed) => {}
            Ok(made) => return made,
            Err(_) => panic!("no connection was made"),
        }
    }
}

/// Follows a link's output and checks it is one stream: every byte once, in order.
struct Follower {
    /// The offset the next bytes must have.
    next: Option<u64>,
    seen: String,
    snapshots: u32,
}

impl Follower {
    /// Opens a link and takes its first Snapshot.
    fn open(port: &RexPort, pane: &RexPane) -> (Box<dyn Link>, Follower) {
        let link = port.open(&pane.pane_id(), Size::new(100, 30), 500).unwrap();
        let Ok(LinkMsg::Snapshot(first)) = link.recv() else {
            panic!("a Snapshot comes first");
        };
        let follower = Follower {
            next: Some(first.offset),
            seen: String::new(),
            snapshots: 1,
        };
        (link, follower)
    }

    /// Receives until the output holds `text`.
    fn until(&mut self, link: &dyn Link, text: &str) {
        while !self.seen.contains(text) {
            match link.recv() {
                Ok(LinkMsg::Bytes { offset, bytes }) => {
                    assert_eq!(
                        Some(offset),
                        self.next,
                        "a gap or a repeat: {:?}",
                        self.seen
                    );
                    self.next = Some(offset + bytes.len() as u64);
                    self.seen.push_str(&String::from_utf8_lossy(&bytes));
                }
                Ok(LinkMsg::Snapshot(_)) => self.snapshots += 1,
                Ok(LinkMsg::Ended(why)) => panic!("ended ({why:?}) before `{text}`"),
                Ok(_) => {}
                Err(e) => panic!("{e:?} before `{text}`: {:?}", self.seen),
            }
        }
    }
}

// A client whose connection drops without a goodbye is the same client on its next
// connection: still attached, and told so.
#[test]
fn a_dropped_client_is_continued_by_its_token() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let heard = client.events();
    let pane = session(&client, "proj");
    attach(&client, &pane);
    assert_eq!(next_connection(&heard), ClientEvent::Connected);

    server.drop_links();
    assert!(client.closed_within(PATIENCE));
    // Only an attached connection may call a terminal: no attach was sent again.
    assert!(screen(&client, &pane).contains(PROMPT.trim()));
    assert_eq!(next_connection(&heard), ClientEvent::Resumed);
    assert_eq!(server.clients(), 1);

    // And again, with the token the second welcome brought.
    server.drop_links();
    assert!(client.closed_within(PATIENCE));
    assert!(screen(&client, &pane).contains(PROMPT.trim()));
    assert_eq!(next_connection(&heard), ClientEvent::Resumed);
}

// Past the server's window, or on a server that came back without its clients, the token
// gets a new client, attached to nothing.
#[test]
fn a_client_away_too_long_starts_anew() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let heard = client.events();
    let pane = session(&client, "proj");
    attach(&client, &pane);
    assert_eq!(next_connection(&heard), ClientEvent::Connected);

    server.set_resume_window(Duration::ZERO);
    server.drop_links();
    assert!(client.closed_within(PATIENCE));
    let args = json!({"format": "text"});
    let unattached = client.call_terminal(&pane, "format", args.clone(), CALL);
    assert_eq!(code(unattached), "conflict");
    assert_eq!(next_connection(&heard), ClientEvent::Connected);

    server.set_resume_window(Duration::from_secs(60));
    attach(&client, &pane);
    server.hang_up();
    assert!(client.closed_within(PATIENCE));
    assert_eq!(
        code(client.call_terminal(&pane, "format", args, CALL)),
        "conflict"
    );
    assert_eq!(next_connection(&heard), ClientEvent::Connected);
}

// A data connection that drops in the middle of the output is taken up again where it
// stopped: nothing twice, nothing missing, no new Snapshot.
#[test]
fn a_dropped_stream_goes_on_where_it_stopped() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "proj");
    attach(&client, &pane);
    let port = RexPort::new(server.endpoint().clone());
    let (link, mut follower) = Follower::open(&port, &pane);
    let type_line = |text: &str| {
        let wrote = client.call_terminal(&pane, "write", json!({"data": text}), CALL);
        wrote.unwrap();
    };

    type_line("echo one\r");
    follower.until(&*link, "\r\none\r\n");
    // Only the data connection: the output made while it is away waits on the server.
    server.drop_data_links();
    type_line("echo two\r");
    follower.until(&*link, "\r\ntwo\r\n");

    // Both connections: the link takes up its control connection again as well, and what
    // is typed through it afterwards arrives.
    server.drop_links();
    assert!(client.closed_within(PATIENCE));
    type_line("echo three\r");
    follower.until(&*link, "\r\nthree\r\n");
    link.send(ClientMsg::Input(b"echo four\r".to_vec()))
        .unwrap();
    follower.until(&*link, "\r\nfour\r\n");

    assert_eq!(follower.snapshots, 1, "no stream was started over");
    for word in ["one", "two", "three", "four"] {
        let shown = format!("\r\n{word}\r\n");
        assert_eq!(follower.seen.matches(&shown).count(), 1, "{word}");
    }
}

// A stream the server no longer keeps cannot be resumed: the link ends, and a new one
// starts with a Snapshot of everything, as it did before streams were resumed.
#[test]
fn a_stream_kept_no_longer_is_opened_afresh() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "proj");
    attach(&client, &pane);
    let port = RexPort::new(server.endpoint().clone());
    let (link, mut follower) = Follower::open(&port, &pane);
    let wrote = client.call_terminal(&pane, "write", json!({"data": "echo one\r"}), CALL);
    wrote.unwrap();
    follower.until(&*link, "\r\none\r\n");

    server.set_resume_window(Duration::ZERO);
    server.drop_data_links();
    let ended = wait_for("the link's end", || match link.recv() {
        Ok(LinkMsg::Ended(why)) => Some(format!("{why:?}")),
        Ok(_) => None,
        Err(e) => Some(format!("{e:?}")),
    });
    assert!(!ended.is_empty());
    drop(link);

    let again = port.open(&pane.pane_id(), Size::new(100, 30), 500).unwrap();
    let Ok(LinkMsg::Snapshot(whole)) = again.recv() else {
        panic!("a Snapshot comes first");
    };
    assert!(String::from_utf8_lossy(whole.ansi()).contains("one"));
}

// A server that stops answering is noticed by the client's own pings within the policy's
// bounds, not after the minutes its side would take, and the client is continued once the
// server answers again.
#[test]
fn a_silent_server_is_noticed_in_time() {
    let server = FakeRex::start();
    let policy = quick(Duration::ZERO);
    let client = RexClient::with_policy(server.endpoint().clone(), policy);
    let heard = client.events();
    let pane = session(&client, "proj");
    attach(&client, &pane);
    assert_eq!(next_connection(&heard), ClientEvent::Connected);
    // A healthy connection outlives many silence limits: the pongs keep it.
    assert!(!client.closed_within(policy.silence_limit * 4));

    let silent = Instant::now();
    server.set_silent(true);
    assert!(client.closed_within(PATIENCE));
    let took = silent.elapsed();
    // Counted from the last pong, which came at most one ping before the silence.
    assert!(took + policy.ping_every >= policy.silence_limit, "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");

    server.set_silent(false);
    let shown = wait_for("the server answering again", || {
        let args = json!({"format": "text", "trim": true});
        client.call_terminal(&pane, "format", args, CALL).ok()
    });
    assert!(shown["content"].as_str().unwrap().contains(PROMPT.trim()));
    assert_eq!(next_connection(&heard), ClientEvent::Resumed);
}

// A link with patience outlasts a silence: both its connections are found dead, tried again
// until the server answers, and the stream goes on without a gap.
#[test]
fn a_patient_link_outlasts_a_silence() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let pane = session(&client, "proj");
    attach(&client, &pane);
    let policy = quick(Duration::from_secs(20));
    let port = RexPort::with_policy(server.endpoint().clone(), policy);
    let (link, mut follower) = Follower::open(&port, &pane);
    link.send(ClientMsg::Input(b"echo one\r".to_vec())).unwrap();
    follower.until(&*link, "\r\none\r\n");

    server.set_silent(true);
    std::thread::sleep(policy.silence_limit * 3);
    server.set_silent(false);
    // Typed by a client of its own, whose connection the silence broke as well.
    wait_for("the server answering again", || {
        let wrote = client.call_terminal(&pane, "write", json!({"data": "echo two\r"}), CALL);
        wrote.ok()
    });
    follower.until(&*link, "\r\ntwo\r\n");
    link.send(ClientMsg::Input(b"echo three\r".to_vec()))
        .unwrap();
    follower.until(&*link, "\r\nthree\r\n");
    assert_eq!(follower.snapshots, 1, "no stream was started over");
}

// A request whose reply was lost may have been carried out. Sent again with the same
// idempotency key it creates nothing and gets the answer the first one would have had.
#[test]
fn a_create_sent_again_with_its_key_makes_one_session() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    let layout =
        json!({"block": {"flavor": SHELL_FLAVOR, "options": {"shell": "/bin/fake-shell"}}});
    let payload = json!({"label": "proj", "idempotency_key": "key-1",
        "initial_windows": [{"layout": layout}]});
    server.lose_reply_to("session.create");
    let lost = call(&client, "session.create", payload.clone());
    assert_eq!(lost, Err(ControlError::Closed));
    assert_eq!(server.labels(), ["proj"], "it was carried out all the same");

    let again = call(&client, "session.create", payload.clone()).unwrap();
    assert_eq!(server.labels(), ["proj"]);
    let listed = call(&client, "session.list", json!({})).unwrap();
    assert_eq!(listed["sessions"][0]["session_id"], again["session_id"]);
    // Another key is another session.
    let mut other = payload;
    other["idempotency_key"] = json!("key-2");
    call(&client, "session.create", other).unwrap();
    assert_eq!(server.labels(), ["proj", "proj"]);
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &filter, "/NH", "/FO", "CSV"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// Whether the process `pid` still runs (a child nobody waited for yet counts as ended once
/// the fake's own thread has reaped it).
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "pid=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    !String::from_utf8_lossy(&out.stdout).trim().is_empty()
}

// A server reached over TLS, verified by its certificate: a terminal is made on it, a bare
// word runs the program the "machine" has under that name, and its stream shows it.
#[test]
fn a_server_over_tls_runs_a_terminal() {
    let server = FakeRex::start_tls(0).unwrap();
    let endpoint = server.endpoint().clone();
    assert!(matches!(&endpoint, Endpoint::Tls { host, .. } if host == "localhost"));
    assert_eq!(
        Endpoint::parse_host(&server.address()),
        Ok(endpoint.clone())
    );
    let exe = std::env::current_exe().unwrap();
    server.set_command(
        "claude",
        exe.to_str().unwrap(),
        &["--exact", "fake::tests::stand_in"],
        &[],
    );
    let client = RexClient::for_host(endpoint.clone(), &server.host_id());
    let pane = session(&client, "ktest-tls");
    attach(&client, &pane);
    let port = RexPort::for_host(endpoint, &server.host_id());
    let size = Size { cols: 80, rows: 24 };
    let link = port.open(&pane.pane_id(), size, 0).unwrap();
    let mut seen = String::new();
    client
        .call_terminal(&pane, "write", json!({"data": "claude\r"}), CALL)
        .unwrap();
    output_with(&*link, &mut seen, "stand-in ready");
    let status = wait_for("the program's report", || {
        let got = client
            .call_terminal(&pane, "program_status", json!({}), CALL)
            .unwrap();
        got["records"][0]["state"].as_str().map(str::to_owned)
    });
    assert_eq!(status, "working");
}

// A certificate nobody vouches for is refused: the only root a test adds is its own server's,
// and that one does not vouch for another name.
#[test]
fn a_certificate_for_another_name_is_refused() {
    let server = FakeRex::start_tls(0).unwrap();
    let Endpoint::Tls { port, .. } = server.endpoint().clone() else {
        panic!("not over TLS");
    };
    // The same server, by the loopback address its certificate does not name.
    let wrong = Endpoint::Tls {
        host: "127.0.0.1".into(),
        port,
    };
    let client = RexClient::new(wrong);
    let err = client.connect(CALL).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(server.clients(), 0);
}

// A machine with no server at the address refuses the connection, and that is told apart
// from a connection that broke: waiting does not bring it back.
#[test]
fn an_address_nothing_listens_at_is_refused() {
    let server = FakeRex::start_loopback(0).unwrap();
    let endpoint = server.endpoint().clone();
    drop(server);
    let client = RexClient::new(endpoint);
    let err = client.connect(Duration::from_secs(20)).unwrap_err();
    assert!(matches!(err, ControlError::Refused(_)), "{err:?}");
    assert!(err.to_string().starts_with("nothing listens"), "{err}");
}

// The local end of a forward: plain TCP on this machine's loopback.
#[test]
fn a_server_on_the_loopback_answers_in_plain() {
    let server = FakeRex::start_loopback(0).unwrap();
    let client = RexClient::new(server.endpoint().clone());
    let status = call(&client, "server.status", json!({})).unwrap();
    assert_eq!(status["host_id"].as_str(), Some(server.host_id().as_str()));
}

// A client made for one host talks to no other: a server naming another id fails every call,
// and nothing but the question of who it is reaches it.
#[test]
fn a_server_naming_another_host_is_not_talked_to() {
    let server = FakeRex::start_tls(0).unwrap();
    let endpoint = server.endpoint().clone();
    let client = RexClient::for_host(endpoint.clone(), "host-a");
    for _ in 0..2 {
        match call(&client, "session.list", json!({})) {
            Err(ControlError::WrongHost { expected, found }) => {
                assert_eq!(expected, "host-a");
                assert_eq!(found, Some(server.host_id()));
            }
            other => panic!("answered: {other:?}"),
        }
    }
    let port = RexPort::for_host(endpoint, "host-a");
    let pane = RexPane::parse(
        "session:00000000-0000-7000-8000-000000000001 block:00000000-0000-7000-8000-000000000002",
    )
    .unwrap();
    let size = Size { cols: 80, rows: 24 };
    assert!(port.open(&pane.pane_id(), size, 0).is_err());
    // Once it names the expected id, the same client goes on.
    server.set_host_id("host-a");
    assert!(call(&client, "session.list", json!({})).is_ok());
    // And when the address later leads to another machine, the next connection finds out.
    server.set_host_id("host-b");
    server.hang_up();
    wait_for("the changed host", || {
        let wrong = matches!(
            call(&client, "session.list", json!({})),
            Err(ControlError::WrongHost { .. })
        );
        wrong.then_some(())
    });
}

// The host list is read as the server gives it.
#[test]
fn the_host_list_is_served() {
    let server = FakeRex::start();
    let client = RexClient::new(server.endpoint().clone());
    assert_eq!(
        call(&client, "hosts.list", json!({})).unwrap()["hosts"],
        json!([])
    );
    server.set_hosts(vec![json!({"id": "host:1", "label": "host-a",
        "endpoints": ["https://host-a.example.com"], "host_id": "host-a"})]);
    let hosts = call(&client, "hosts.list", json!({})).unwrap();
    assert_eq!(hosts["hosts"][0]["label"], "host-a");
}
