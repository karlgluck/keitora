//! Against a rex server running on this machine:
//! `cargo test -p keitora-rex -- --ignored`.
//!
//! Each test makes a session of its own and ends it again; no other session is touched.

use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use keitora_rex::{ClientEvent, Endpoint, RexClient, RexPane, RexPort};
use keitora_term::buffer_text::buffer_row_text;
use keitora_term::model::TermModel;
use keitora_term::stream::{ByteStream, EndReason, Out, Pump, Size};

const PATIENCE: Duration = Duration::from_secs(60);

fn rex(args: &[&str]) -> String {
    let out = Command::new("rex").args(args).output().expect("run rex");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "rex {args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

/// A session with one terminal, ended when dropped.
struct Session(RexPane);

impl Session {
    fn new(label: &str) -> Session {
        let label = format!("ktest-{label}-{}", std::process::id());
        let made: serde_json::Value =
            serde_json::from_str(&rex(&["new", &label, "--json"])).unwrap();
        let session = made["session_id"].as_str().unwrap();
        let block = made["initial_windows"][0]["block_ids"][0].as_str().unwrap();
        Session(RexPane::new(session, block).unwrap())
    }

    /// What the server says is in the terminal, scrollback and screen: its rows without
    /// trailing blanks, and without the blank ones at the end.
    fn text(&self) -> Vec<String> {
        let args = serde_json::json!({
            "session_id": self.0.session(),
            "block_id": self.0.block(),
            "args": {"format": "text"},
        });
        let method = "com.superlogical.terminal.format";
        let reply = rex(&["api", "call", method, &args.to_string()]);
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        trimmed(
            reply["content"]
                .as_str()
                .unwrap()
                .lines()
                .map(str::to_owned),
        )
    }

    /// Waits until the shell has printed a prompt and nothing new for a while, and returns
    /// what is in the terminal then.
    fn settle(&self) -> Vec<String> {
        let start = Instant::now();
        let (mut text, mut since) = (self.text(), Instant::now());
        let prompt = |text: &[String]| {
            text.last()
                .is_some_and(|row| row.ends_with(['>', '$', '%', '#']))
        };
        while !prompt(&text) || since.elapsed() < Duration::from_millis(500) {
            assert!(
                start.elapsed() < PATIENCE,
                "the shell never settled: {text:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
            let now = self.text();
            if now != text {
                (text, since) = (now, Instant::now());
            }
        }
        text
    }
}

/// `rows` as they compare: a terminal does not say how many blanks end a row or a screen.
fn trimmed(rows: impl Iterator<Item = String>) -> Vec<String> {
    let mut rows: Vec<String> = rows.map(|row| row.trim_end().to_owned()).collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

/// Every row the model has, history and screen, as [`Session::text`] gives them.
fn all_rows(model: &TermModel) -> Vec<String> {
    let cols = usize::from(model.size().0);
    trimmed((0..model.total_rows()).map(|row| buffer_row_text(model, row, cols, false)))
}

impl Drop for Session {
    fn drop(&mut self) {
        // Already gone if the test ended it.
        let _ = Command::new("rex")
            .args(["kill", self.0.session()])
            .output();
    }
}

/// A terminal shown through the stream, as a pane shows it.
struct Shown {
    stream: ByteStream,
    model: TermModel,
    woken: mpsc::Receiver<()>,
}

impl Shown {
    fn open(port: &Arc<RexPort>, session: &Session, size: Size) -> Shown {
        let (tx, woken) = mpsc::channel();
        let wake = Arc::new(move || {
            let _ = tx.send(());
        });
        Shown {
            stream: ByteStream::connect(port.clone(), session.0.pane_id(), size, 0, wake),
            model: TermModel::new(size.cols, size.rows),
            woken,
        }
    }

    /// Pumps until `done`, or the stream's end, which it returns.
    fn pump_until(&mut self, what: &str, done: impl Fn(&TermModel) -> bool) -> Option<EndReason> {
        let start = Instant::now();
        loop {
            if let Pump::Ended(reason) = self.stream.pump(&mut self.model) {
                return Some(reason);
            }
            if done(&self.model) {
                return None;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "waiting for {what}: {:?}\n{}",
                self.stream.diagnostics(),
                self.screen().join("\n")
            );
            let _ = self.woken.recv_timeout(Duration::from_millis(100));
        }
    }

    fn type_text(&self, text: &str) {
        self.stream.send(Out::Input(text.into())).unwrap();
    }

    fn screen(&self) -> Vec<String> {
        let rows = usize::from(self.model.size().1);
        (0..rows).map(|row| self.model.row_text(row)).collect()
    }
}

fn row_of(model: &TermModel, text: &str) -> Option<usize> {
    (0..usize::from(model.size().1)).find(|&row| model.row_text(row).trim_end() == text)
}

fn shows(model: &TermModel, text: &str) -> bool {
    row_of(model, text).is_some()
}

/// Whether the shell has printed `text` and then its next prompt, with the cursor on it: the
/// terminal is at rest.
fn rests_after(model: &TermModel, text: &str) -> bool {
    let cursor = model.cursor().0;
    row_of(model, text).is_some_and(|row| cursor == row + 1 && !model.row_text(cursor).is_empty())
}

fn port() -> Arc<RexPort> {
    Arc::new(RexPort::new(
        Endpoint::local().expect("a running rex server"),
    ))
}

// A terminal is shown, typed into and resized; a second view of it on the same port shows the
// same screen; and the end of its session ends the stream.
#[test]
#[ignore = "needs a running rex server"]
fn shows_and_drives_a_terminal() {
    let session = Session::new("drive");
    let port = port();
    let mut shown = Shown::open(&port, &session, Size::new(100, 30));
    shown.pump_until("a prompt", |m| {
        m.size() == (100, 30) && !m.row_text(0).is_empty()
    });

    // The typed commands never contain the text looked for, so their echo is not it.
    shown.type_text(if cfg!(windows) {
        "echo ('live-' + 6*7)\r"
    } else {
        "echo live-$((6*7))\r"
    });
    shown.pump_until("the output", |m| shows(m, "live-42"));

    shown.stream.send(Out::Resize(Size::new(120, 25))).unwrap();
    shown.pump_until("the new size", |m| m.size() == (120, 25));
    shown.type_text("echo after\"\"wards\r");
    shown.pump_until("output after the resize", |m| rests_after(m, "afterwards"));
    assert_eq!(port.diagnostics(), Default::default());
    assert_eq!(shown.stream.diagnostics().reconnects, 0);

    let cursor = shown.model.cursor();
    let screen = shown.screen();
    drop(shown);
    // Attaches to the session a second time on the same control connection.
    let mut again = Shown::open(&port, &session, Size::new(120, 25));
    again.pump_until("the same screen", |m| rests_after(m, "afterwards"));
    assert_eq!(again.screen(), screen);
    assert_eq!(again.model.cursor(), cursor);

    rex(&["kill", session.0.session()]);
    let end = again.pump_until("the end", |_| false);
    assert!(
        matches!(end, Some(EndReason::PaneGone | EndReason::PaneExited)),
        "{end:?}"
    );
}

// A client whose connection drops without a word is continued on its next one: still attached
// to its session, with no attach sent again, and told that it was continued.
#[test]
#[ignore = "needs a running rex server"]
fn a_dropped_client_is_continued() {
    let session = Session::new("token");
    let client = RexClient::new(Endpoint::local().expect("a running rex server"));
    let heard = client.events();
    let wait = Duration::from_secs(15);
    let attach = serde_json::json!({"session_id": session.0.session()});
    client.call("session.attach", attach, wait).unwrap();
    assert_eq!(heard.recv_timeout(wait), Ok(ClientEvent::Connected));
    for _ in 0..2 {
        client.drop_connection();
        assert!(client.closed_within(wait));
        // Only a connection attached to the session may call its terminal.
        let args = serde_json::json!({"format": "text"});
        let shown = client.call_terminal(&session.0, "format", args, wait);
        assert!(shown.unwrap()["content"].is_string());
        let made = std::iter::repeat_with(|| heard.recv_timeout(wait))
            .find(|heard| !matches!(heard, Ok(ClientEvent::Event(_))));
        assert_eq!(made, Some(Ok(ClientEvent::Resumed)));
    }
}

// Both of a pane's connections drop without a word. The server kept the client and the
// stream, so the same link goes on: the output made meanwhile arrives once, typing works, and
// the stream was never opened again.
#[test]
#[ignore = "needs a running rex server"]
fn goes_on_after_its_connections_drop() {
    let session = Session::new("resume");
    let port = port();
    let mut shown = Shown::open(&port, &session, Size::new(100, 30));
    shown.pump_until("a prompt", |m| !m.row_text(0).is_empty());
    shown.type_text("echo be\"\"fore\r");
    shown.pump_until("the first output", |m| rests_after(m, "before"));

    for round in ["first", "second"] {
        port.drop_connections();
        // Typed by another client while the pane's own connections are away.
        let typed = format!("echo {round}-a\"\"way\r");
        let args = serde_json::json!({
            "session_id": session.0.session(),
            "block_id": session.0.block(),
            "args": {"data": typed},
        });
        rex(&[
            "api",
            "call",
            "com.superlogical.terminal.write",
            &args.to_string(),
        ]);
        let away = format!("{round}-away");
        shown.pump_until("the output made meanwhile", |m| rests_after(m, &away));
        // The pane's own typing goes through its new control connection.
        let typed = format!("echo {round}-ba\"\"ck\r");
        shown.type_text(&typed);
        let back = format!("{round}-back");
        shown.pump_until("output after the drop", |m| rests_after(m, &back));
    }
    assert_eq!(shown.stream.diagnostics().reconnects, 0);
    assert_eq!(port.diagnostics(), Default::default());
    let rows = all_rows(&shown.model);
    for text in [
        "before",
        "first-away",
        "first-back",
        "second-away",
        "second-back",
    ] {
        assert_eq!(
            rows.iter().filter(|row| *row == text).count(),
            1,
            "{text}: {rows:?}"
        );
    }
    assert_eq!(rows, session.text(), "the model is the server's terminal");
}

// A scrollback too long to seed whole is seeded from its end: every row kept is whole and in
// sequence, and the cursor is where the live terminal has it.
#[test]
#[ignore = "needs a running rex server"]
fn seeds_a_long_scrollback_from_its_end() {
    const ROWS: usize = 40_000;
    let session = Session::new("long");
    session.settle();
    let port = port();
    let mut shown = Shown::open(&port, &session, Size::new(100, 30));
    shown.pump_until("a prompt", |m| !m.row_text(0).is_empty());
    let pad = "=".repeat(70);
    shown.type_text(&if cfg!(windows) {
        format!("[Console]::Write((1..{ROWS} | % {{ \"$_ {pad}`n\" }}) -join ''); echo do\"\"ne\r")
    } else {
        format!("seq -f '%.0f {pad}' {ROWS}; echo do\"\"ne\r")
    });
    shown.pump_until("the rows", |m| rests_after(m, "done"));
    let (screen, cursor) = (shown.screen(), shown.model.cursor());
    drop(shown);

    let mut again = Shown::open(&port, &session, Size::new(100, 30));
    again.pump_until("the same screen", |m| rests_after(m, "done"));
    assert_eq!(again.screen(), screen);
    assert_eq!(again.model.cursor(), cursor);

    let rows: Vec<String> = (0..again.model.total_rows())
        .map(|row| {
            buffer_row_text(&again.model, row, 100, false)
                .trim_end()
                .to_owned()
        })
        .collect();
    let last = rows
        .iter()
        .rposition(|row| *row == format!("{ROWS} {pad}"))
        .expect("the last row printed");
    // The model keeps a bounded history, so not every row the seed carried is still there.
    assert!(last > 5_000, "only {last} rows");
    for (back, row) in rows[..=last].iter().rev().enumerate() {
        assert_eq!(*row, format!("{} {pad}", ROWS - back));
    }
}

// Links opened while a program prints without a pause: what arrives during the first fetch may
// be drawn twice, but once the program is done every row, history and screen, is what the
// server has.
#[test]
#[ignore = "needs a running rex server"]
fn converges_when_opened_during_output() {
    const ROWS: usize = 6_000;
    let port = port();
    let size = Size::new(100, 30);
    let mut corrected = 0;
    for round in 0..5 {
        let session = Session::new(&format!("busy{round}"));
        session.settle();
        let mut shown = Shown::open(&port, &session, size);
        shown.pump_until("a prompt", |m| !m.row_text(0).is_empty());
        shown.type_text(&if cfg!(windows) {
            format!("1..{ROWS} | % {{ \"row $_\" }}; echo do\"\"ne\r")
        } else {
            format!("for i in $(seq {ROWS}); do echo row $i; done; echo do\"\"ne\r")
        });
        shown.pump_until("some rows", |m| m.total_rows() > 300);
        drop(shown);

        let mut shown = Shown::open(&port, &session, size);
        shown.pump_until("the first Snapshot", |m| m.total_rows() > 300);
        assert!(!shows(&shown.model, "done"), "opened while it still prints");
        shown.pump_until("the last row", |m| shows(m, "done"));
        let truth = session.settle();
        shown.pump_until("the terminal's own rows", |m| all_rows(m) == truth);
        corrected += u32::from(shown.stream.diagnostics().epoch > 1);
    }
    // Otherwise this never met what it is here for.
    assert!(corrected > 0, "no Snapshot had to be followed by another");
}

// A link opened during a full-screen program shows the primary screen, scrollback and all,
// once the program goes back to it.
#[test]
#[ignore = "needs a running rex server"]
fn shows_the_primary_screen_after_a_full_screen_program() {
    let session = Session::new("full");
    let port = port();
    session.settle();
    let size = Size::new(100, 30);
    let mut shown = Shown::open(&port, &session, size);
    shown.pump_until("a prompt", |m| !m.row_text(0).is_empty());
    // Enough rows for a scrollback, then the alternate screen until a key is pressed.
    shown.type_text(if cfg!(windows) {
        "1..60 | % { \"before $_\" }; $e = [char]27; \
         [Console]::Write(\"$e[?1049h$e[2J$e[Hfull screen\"); \
         [void][Console]::ReadKey($true); [Console]::Write(\"$e[?1049l\"); echo back\r"
    } else {
        "seq -f 'before %.0f' 60; printf '\\033[?1049h\\033[2J\\033[Hfull screen'; \
         read -n1 -s; printf '\\033[?1049l'; echo back\r"
    });
    let full = |m: &TermModel| m.alt_screen() && shows(m, "full screen");
    shown.pump_until("the full screen", full);
    drop(shown);

    let mut shown = Shown::open(&port, &session, size);
    shown.pump_until("the full screen again", full);
    assert_eq!(all_rows(&shown.model), ["full screen"]);
    shown.type_text("q");
    shown.pump_until("the primary screen", |m| {
        !m.alt_screen() && shows(m, "back")
    });
    let truth = session.settle();
    for row in ["before 1", "before 60", "back"] {
        assert!(truth.iter().any(|r| r == row), "{row} in {truth:?}");
    }
    shown.pump_until("the terminal's own rows", |m| all_rows(m) == truth);
}
