//! The built `keitora` CLI run as an agent runs its session hooks: stdin piped, output
//! captured, over a Keitora home and a project of the test's own.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use keitora_tasks::LocalStore;

const KEITORA: &str = env!("CARGO_BIN_EXE_keitora");

/// A project named `proj` in a git checkout of its own, with its own Keitora home.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir(&project).unwrap();
        let git = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(git.status.success(), "{git:?}");
        let config = "[project]\nname = \"proj\"\n\n[tasks]\ndb_path = \"tasks.db\"\n";
        std::fs::write(project.join("keitora.toml"), config).unwrap();
        Project { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("proj")
    }

    /// Run `keitora session <args>` in the project with `payload` on stdin.
    fn session(&self, args: &[&str], payload: &str) -> Output {
        let dir = self.dir.path();
        let mut hook = Command::new(KEITORA)
            .arg("session")
            .args(args)
            .current_dir(self.root())
            .env("KEITORA_HOME", dir.join("home"))
            .env("KEITORA_CONFIG_HOME", dir.join("config"))
            .env("KEITORA_PROJECT", self.root().join("keitora.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that reads no stdin may be gone before the write.
        let mut stdin = hook.stdin.take().unwrap();
        let _ = stdin.write_all(payload.as_bytes());
        drop(stdin);
        hook.wait_with_output().unwrap()
    }

    /// The lane's recorded `(state, session id)`, or `None` with no row (or no store).
    fn row(&self) -> Option<(String, Option<String>)> {
        let db = self.root().join("tasks.db");
        if !db.is_file() {
            return None;
        }
        let local = LocalStore::open_read_only(&db.to_string_lossy()).unwrap();
        let state = local.session_state_get("proj").unwrap()?;
        Some((state, local.session_ids().unwrap().get("proj").cloned()))
    }

    fn hook_log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("home/logs/hooks.log")).unwrap_or_default()
    }
}

/// `out` succeeded and printed nothing at all.
fn silent(out: &Output, what: &str) {
    assert_eq!(out.status.code(), Some(0), "{what}: {out:?}");
    assert!(out.stdout.is_empty(), "{what}: {out:?}");
    assert!(out.stderr.is_empty(), "{what}: {out:?}");
}

const PERMISSION: &str = r#"{"session_id":"s-2","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"cargo test"}}"#;

#[test]
fn the_claude_gate_decides_nothing_and_records_nothing() {
    let p = Project::new();
    let out = p.session(&["gate", "--provider", "claude"], PERMISSION);
    silent(&out, "claude gate");
    assert_eq!(p.row(), None);
    assert!(!p.root().join("tasks.db").is_file(), "no store is opened");
    // A question's hook passes the same command.
    let question = r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[]}}"#;
    silent(
        &p.session(&["gate", "--provider", "claude"], question),
        "claude question gate",
    );
    assert_eq!(p.row(), None);
    assert_eq!(p.hook_log(), "");
}

#[test]
fn the_codex_gate_decides_nothing_and_records_waiting() {
    let p = Project::new();
    let busy = || silent(&p.session(&["busy", "--payload-session"], "{}"), "busy");
    busy();
    assert_eq!(p.row(), Some(("busy".into(), None)));
    let out = p.session(&["gate", "--provider", "codex"], PERMISSION);
    silent(&out, "codex gate");
    assert_eq!(p.row(), Some(("waiting".into(), None)));
    // A payload it could not have parsed changes nothing: it is never read.
    busy();
    silent(
        &p.session(&["gate", "--provider", "codex"], "not json"),
        "codex gate, bad payload",
    );
    assert_eq!(p.row(), Some(("waiting".into(), None)));
    assert_eq!(p.hook_log(), "");
}

#[test]
fn a_gate_with_no_usable_provider_still_exits_quietly() {
    let p = Project::new();
    silent(&p.session(&["gate"], PERMISSION), "no provider");
    silent(
        &p.session(&["gate", "--provider", "other"], PERMISSION),
        "unknown provider",
    );
    assert_eq!(p.row(), None);
    let log = p.hook_log();
    assert!(log.contains("gate: no --provider given"), "{log}");
    assert!(log.contains("gate: unknown provider"), "{log}");
}

#[test]
fn the_stop_hooks_record_idle_and_the_session_quietly() {
    let p = Project::new();
    let stop = r#"{"session_id":"s-1","hook_event_name":"Stop","last_assistant_message":"done"}"#;
    silent(&p.session(&["busy", "--payload-session"], stop), "busy");
    assert_eq!(p.row(), Some(("busy".into(), Some("s-1".into()))));
    silent(&p.session(&["idle", "--stdin"], stop), "idle --stdin");
    assert_eq!(p.row(), Some(("idle".into(), Some("s-1".into()))));
    silent(&p.session(&["busy", "--payload-session"], stop), "busy");
    silent(&p.session(&["idle", "--failed"], stop), "idle --failed");
    assert_eq!(p.row().unwrap().0, "idle");
    silent(
        &p.session(&["waiting", "--payload-session"], PERMISSION),
        "waiting",
    );
    assert_eq!(p.row(), Some(("waiting".into(), Some("s-2".into()))));
    assert_eq!(p.hook_log(), "");
}
