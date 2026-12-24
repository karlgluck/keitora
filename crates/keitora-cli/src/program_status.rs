//! Reporting the lane's state to the rex terminal server the hook runs under, with its
//! Program Status Protocol: one OSC 7501 sequence written to the terminal itself, so the
//! state belongs to the terminal and every client of it sees the same.
//!
//! [`sequence`] builds the bytes from typed inputs and [`deliver`] decides whether
//! anything is written; [`crate::terminal_device`] does the writing. Nothing here fails a
//! hook or prints: a report that can't be written is logged and dropped.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use keitora_tasks::{HookLogLevel, LocalStore, PathRoots};
use serde_json::Value;

/// Set by rex, to the block's id, in every terminal it runs; hooks inherit it.
const REX_BLOCK_ENV: &str = "REX_BLOCK";
/// Most bytes of a title before base64.
const TITLE_MAX: usize = 192;
/// Most bytes of an app identifier.
const APP_MAX: usize = 32;

/// What a program says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    /// A piece of work ended and its result is there to look at.
    Done,
    /// Waiting for the user, for this when it is known.
    Blocked(Option<Kind>),
    Error,
    /// Not a state: removes the terminal's record.
    Clear,
}

/// What a blocked program waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Permission,
}

/// The agent CLI a hook reports for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Antigravity,
}

impl Agent {
    /// The program identifier of a report: stable, never shown as a label.
    pub fn app(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Codex => "codex",
            Agent::Antigravity => "antigravity",
        }
    }

    /// The agent named by the flags alone: only Antigravity's hooks pass
    /// `--stdin-payload`, and only Claude Code has a failed-turn hook.
    pub fn from_flags(stdin_payload: bool, failed: bool) -> Option<Agent> {
        if stdin_payload {
            Some(Agent::Antigravity)
        } else if failed {
            Some(Agent::ClaudeCode)
        } else {
            None
        }
    }

    /// Claude Code or Codex, whose hooks run the same commands, told apart by their
    /// payload: Codex sends a `turn_id` and keeps its transcripts in `rollout-*` files;
    /// Claude Code names a transcript after its session.
    pub fn from_payload(raw: &[u8]) -> Option<Agent> {
        let v: Value = serde_json::from_slice(raw).ok()?;
        let text = |key: &str| v.get(key).and_then(Value::as_str);
        // Either separator, whatever this platform's is.
        let file = text("transcript_path")
            .and_then(|p| p.rsplit(['/', '\\']).next())
            .unwrap_or_default();
        if file.starts_with("rollout-") || v.get("turn_id").is_some_and(|t| !t.is_null()) {
            return Some(Agent::Codex);
        }
        let stem = Path::new(file).file_stem().and_then(OsStr::to_str);
        (stem.is_some() && stem == text("session_id")).then_some(Agent::ClaudeCode)
    }
}

/// How a `keitora session` call ended a turn, if it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    /// The call ends no turn, or doesn't say.
    None,
    Finished,
    Failed,
}

/// The state to report for a recorded session state (one of `SESSION_STATES`). An `idle`
/// that doesn't say it ends a turn is plain `idle`: claiming a finished result nobody
/// produced is the worse mistake.
pub fn state_for(session_state: &str, turn: TurnEnd, kind: Option<Kind>) -> Option<State> {
    Some(match (session_state, turn) {
        ("idle", TurnEnd::None) => State::Idle,
        ("idle", TurnEnd::Finished) => State::Done,
        ("idle", TurnEnd::Failed) => State::Error,
        ("busy", _) => State::Working,
        ("waiting", _) => State::Blocked(kind),
        ("offline", _) => State::Clear,
        _ => return None,
    })
}

/// One report. Each replaces the terminal's whole record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub app: Option<&'static str>,
    /// The lane's task.
    pub title: Option<String>,
}

fn is_app(app: &str) -> bool {
    (1..=APP_MAX).contains(&app.len())
        && app
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

/// `title` as the protocol takes it: one line without control characters (one would void
/// the whole report), at most [`TITLE_MAX`] bytes. `None` when nothing is left.
fn clean_title(title: &str) -> Option<String> {
    let line: String = title
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let line = line.trim();
    // Cut at the last char boundary at or below the limit.
    let mut end = line.len().min(TITLE_MAX);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &line[..end];
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_string())
}

/// The bytes of `report`: `state`, `kind`, `app`, `title`, in that order, each only when
/// it has a value the protocol accepts. A `clear` carries nothing else.
pub fn sequence(report: &Report) -> Vec<u8> {
    let state = match report.state {
        State::Idle => "idle",
        State::Working => "working",
        State::Done => "done",
        State::Blocked(_) => "blocked",
        State::Error => "error",
        State::Clear => "clear",
    };
    let mut out = format!("\x1b]7501;state={state}");
    if let State::Blocked(Some(kind)) = report.state {
        out.push_str(match kind {
            Kind::Permission => ":kind=permission",
        });
    }
    if report.state != State::Clear {
        if let Some(app) = report.app.filter(|a| is_app(a)) {
            out.push_str(":app=");
            out.push_str(app);
        }
        if let Some(title) = report.title.as_deref().and_then(clean_title) {
            out.push_str(":title=");
            out.push_str(&STANDARD.encode(title));
        }
    }
    out.push_str("\x1b\\");
    out.into_bytes()
}

/// Whether `block`, the value of [`REX_BLOCK_ENV`], says this runs in a rex terminal.
fn in_rex(block: Option<&OsStr>) -> bool {
    block.is_some_and(|b| !b.is_empty())
}

/// Write `report` through `write` when inside rex; outside it neither is called. A write
/// that fails goes to `log`.
fn deliver(
    inside: bool,
    report: impl FnOnce() -> Option<Report>,
    write: impl FnOnce(Vec<u8>) -> io::Result<()>,
    log: impl FnOnce(&str),
) {
    if !inside {
        return;
    }
    if let Some(report) = report() {
        if let Err(e) = write(sequence(&report)) {
            log(&format!("status report to rex failed: {e}"));
        }
    }
}

/// Report the lane `worktree`'s `state` to the rex terminal this process runs in, if it
/// runs in one. Called after the state is recorded; never fails and prints nothing.
pub fn report(
    roots: &PathRoots,
    local: &LocalStore,
    worktree: &str,
    state: Option<State>,
    agent: Option<Agent>,
) {
    deliver(
        in_rex(std::env::var_os(REX_BLOCK_ENV).as_deref()),
        || {
            Some(Report {
                state: state?,
                app: agent.map(Agent::app),
                title: local.active_task_title(worktree).ok().flatten(),
            })
        },
        crate::terminal_device::write,
        |m| crate::hook_log::log(roots, HookLogLevel::Warn, m),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn bare(state: State) -> Report {
        Report {
            state,
            app: None,
            title: None,
        }
    }

    fn text(report: &Report) -> String {
        String::from_utf8(sequence(report)).unwrap()
    }

    /// The decoded title in `report`'s bytes.
    fn title_sent(title: &str) -> Option<String> {
        let text = text(&Report {
            title: Some(title.into()),
            ..bare(State::Idle)
        });
        let body = text.strip_suffix("\x1b\\").unwrap();
        let (_, encoded) = body.split_once(":title=")?;
        Some(String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap())
    }

    #[test]
    fn every_state_has_its_word() {
        for (state, pairs) in [
            (State::Idle, "state=idle"),
            (State::Working, "state=working"),
            (State::Done, "state=done"),
            (State::Blocked(None), "state=blocked"),
            (
                State::Blocked(Some(Kind::Permission)),
                "state=blocked:kind=permission",
            ),
            (State::Error, "state=error"),
            (State::Clear, "state=clear"),
        ] {
            assert_eq!(text(&bare(state)), format!("\x1b]7501;{pairs}\x1b\\"));
        }
    }

    #[test]
    fn keys_come_in_a_fixed_order() {
        let report = Report {
            state: State::Blocked(Some(Kind::Permission)),
            app: Some("codex"),
            title: Some("Fix it".into()),
        };
        assert_eq!(
            text(&report),
            "\x1b]7501;state=blocked:kind=permission:app=codex:title=Rml4IGl0\x1b\\"
        );
        // A clear removes the record: there is nothing to describe.
        let clear = Report {
            state: State::Clear,
            ..report
        };
        assert_eq!(text(&clear), "\x1b]7501;state=clear\x1b\\");
    }

    #[test]
    fn a_title_survives_base64_whatever_its_script() {
        for title in ["naïve café", "日本語のタスク", "ship 🚀 it", "a:b;c=d"] {
            assert_eq!(title_sent(title).as_deref(), Some(title));
        }
    }

    #[test]
    fn a_title_is_cut_at_a_character_boundary() {
        assert_eq!(title_sent(&"a".repeat(192)).unwrap().len(), 192);
        assert_eq!(title_sent(&"a".repeat(193)).unwrap().len(), 192);
        // 3 bytes each: 64 fit exactly; one byte in front leaves room for 63.
        assert_eq!(title_sent(&"語".repeat(100)).unwrap(), "語".repeat(64));
        assert_eq!(
            title_sent(&format!("a{}", "語".repeat(100))).unwrap(),
            format!("a{}", "語".repeat(63))
        );
        assert_eq!(title_sent(&"🚀".repeat(100)).unwrap().len(), 192);
    }

    #[test]
    fn a_title_loses_its_control_characters() {
        assert_eq!(title_sent("two\nlines\there").unwrap(), "two lines here");
        assert_eq!(
            title_sent("a\x1b]0;x\x07b\u{9b}c\u{7f}").unwrap(),
            "a]0;xbc"
        );
        for nothing in ["", "  ", "\n\t", "\x1b\x07"] {
            assert_eq!(title_sent(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn an_app_the_protocol_refuses_is_left_out() {
        let app = |app| {
            text(&Report {
                app: Some(app),
                ..bare(State::Idle)
            })
        };
        assert_eq!(app("a_b.c+d-9"), "\x1b]7501;state=idle:app=a_b.c+d-9\x1b\\");
        let long = "x".repeat(33);
        for bad in ["", "a b", "a:b", "a;b", "a/b", "é", "a\x1b", long.leak()] {
            assert_eq!(app(bad), "\x1b]7501;state=idle\x1b\\", "{bad:?}");
        }
        for agent in [Agent::ClaudeCode, Agent::Codex, Agent::Antigravity] {
            assert!(is_app(agent.app()), "{agent:?}");
        }
    }

    #[test]
    fn the_longest_report_is_well_inside_the_limit() {
        let longest = Report {
            state: State::Blocked(Some(Kind::Permission)),
            app: Some("x".repeat(APP_MAX).leak()),
            title: Some("🚀".repeat(5000)),
        };
        let bytes = sequence(&longest);
        assert!(bytes.len() < 4096, "{}", bytes.len());
        // No byte between the introducer and the terminator can end it early.
        let body = &bytes[2..bytes.len() - 2];
        assert!(body.iter().all(|b| b.is_ascii_graphic()));
    }

    #[test]
    fn session_states_map_to_program_states() {
        use TurnEnd::*;
        let permission = Some(Kind::Permission);
        for (state, turn, kind, want) in [
            ("idle", None, Option::None, Some(State::Idle)),
            ("idle", Finished, Option::None, Some(State::Done)),
            ("idle", Failed, Option::None, Some(State::Error)),
            ("busy", None, Option::None, Some(State::Working)),
            (
                "waiting",
                None,
                Option::None,
                Some(State::Blocked(Option::None)),
            ),
            (
                "waiting",
                None,
                permission,
                Some(State::Blocked(permission)),
            ),
            ("offline", None, Option::None, Some(State::Clear)),
            ("bogus", None, Option::None, Option::None),
        ] {
            assert_eq!(state_for(state, turn, kind), want, "{state} {turn:?}");
        }
        for state in keitora_tasks::SESSION_STATES {
            assert!(state_for(state, None, Option::None).is_some(), "{state}");
        }
    }

    #[test]
    fn the_agent_comes_from_the_flags_or_the_payload() {
        assert_eq!(Agent::from_flags(true, false), Some(Agent::Antigravity));
        assert_eq!(Agent::from_flags(false, true), Some(Agent::ClaudeCode));
        assert_eq!(Agent::from_flags(false, false), None);
        for (payload, want) in [
            (
                r#"{"session_id":"s-1","transcript_path":"/Users/me/.claude/projects/x/s-1.jsonl"}"#,
                Some(Agent::ClaudeCode),
            ),
            (
                r#"{"session_id":"s-1","transcript_path":"C:\\Users\\x\\.claude\\projects\\p\\s-1.jsonl"}"#,
                Some(Agent::ClaudeCode),
            ),
            (
                r#"{"session_id":"s-1","transcript_path":"C:\\Users\\x\\.codex\\sessions\\rollout-1-s-1.jsonl"}"#,
                Some(Agent::Codex),
            ),
            (
                r#"{"session_id":"s-1","transcript_path":null,"turn_id":"t-1"}"#,
                Some(Agent::Codex),
            ),
            (r#"{"session_id":"s-1","turn_id":null}"#, None),
            (r#"{"transcript_path":"/Users/me/x.jsonl"}"#, None),
            ("{}", None),
            ("[]", None),
            ("not json", None),
            ("", None),
        ] {
            assert_eq!(Agent::from_payload(payload.as_bytes()), want, "{payload}");
        }
    }

    #[test]
    fn outside_rex_nothing_is_built_or_written() {
        assert!(!in_rex(None));
        assert!(!in_rex(Some(OsStr::new(""))));
        assert!(in_rex(Some(OsStr::new("block:1"))));
        deliver(
            false,
            || panic!("built"),
            |_| panic!("written"),
            |_| panic!("logged"),
        );
    }

    #[test]
    fn inside_rex_one_report_is_written_and_a_failure_only_logged() {
        let written = RefCell::new(Vec::new());
        let keep = |bytes| {
            written.borrow_mut().push(bytes);
            Ok(())
        };
        deliver(
            true,
            || Some(bare(State::Working)),
            keep,
            |_| panic!("logged"),
        );
        assert_eq!(*written.borrow(), [sequence(&bare(State::Working))]);

        deliver(true, || None, |_| panic!("written"), |_| panic!("logged"));

        let logged = RefCell::new(String::new());
        deliver(
            true,
            || Some(bare(State::Idle)),
            |_| Err(io::Error::other("no terminal")),
            |m| logged.borrow_mut().push_str(m),
        );
        assert_eq!(*logged.borrow(), "status report to rex failed: no terminal");
    }
}
