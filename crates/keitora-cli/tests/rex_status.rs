//! The status a hook reports, end to end, against a rex server running on this machine:
//! `cargo test -p keitora-cli --test rex_status -- --ignored`.
//!
//! A rex terminal runs [`stand_in_agent`], this same test binary, in the foreground; it
//! runs the built `keitora` CLI as an agent runs its hooks, output captured, over a
//! Keitora home and a project of the test's own. The test reads what the server then says
//! about the terminal, and ends the session again; no other session is touched.
#![allow(clippy::disallowed_methods)] // the stand-in agent is a process of its own

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const KEITORA: &str = env!("CARGO_BIN_EXE_keitora");
const PATIENCE: Duration = Duration::from_secs(60);
/// Names the stand-in agent's folder; only the terminal the test starts has it.
const AGENT_DIR: &str = "KEITORA_TEST_STAND_IN_AGENT";

fn output(command: &mut Command) -> String {
    let out = command.output().expect("run a command");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{command:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn rex(args: &[&str]) -> String {
    output(Command::new("rex").args(args))
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "never saw {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Write `text` to `path` so that a reader sees all of it or no file.
fn put(path: &Path, text: &str) {
    let part = path.with_extension("part");
    std::fs::write(&part, text).unwrap();
    std::fs::rename(part, path).unwrap();
}

/// A session whose one terminal runs the stand-in agent, ended when dropped.
struct Agent<'a> {
    session: String,
    block: String,
    dir: &'a Path,
    hooks: usize,
}

impl<'a> Agent<'a> {
    fn start(dir: &'a Path, env: &[(&str, String)]) -> Agent<'a> {
        let label = format!("ktest-status-{}", std::process::id());
        let exe = std::env::current_exe().unwrap();
        let cwd = dir.join("proj");
        let mut new = Command::new("rex");
        new.args(["new", &label, "--json", "--shell", "none", "--cwd"]);
        new.arg(&cwd);
        for (name, value) in env {
            new.args(["--env", &format!("{name}={value}")]);
        }
        new.args(["--env", &format!("{AGENT_DIR}={}", dir.display()), "--"]);
        new.arg(exe);
        new.args(["stand_in_agent", "--exact", "--ignored", "--nocapture"]);
        let made: Value = serde_json::from_str(&output(&mut new)).unwrap();
        Agent {
            session: made["session_id"].as_str().unwrap().to_owned(),
            block: made["initial_windows"][0]["block_ids"][0]
                .as_str()
                .unwrap()
                .to_owned(),
            dir,
            hooks: 0,
        }
    }

    /// Have the agent run `keitora <args>` with `payload` on stdin, on a console of its
    /// own when `hidden`, and check that it succeeded without printing anything.
    fn hook(&mut self, args: &[&str], payload: Value, hidden: bool) {
        let n = self.hooks;
        self.hooks += 1;
        let call = json!({"args": args, "payload": payload.to_string(), "hidden": hidden});
        put(&self.dir.join(format!("call-{n}")), &call.to_string());
        let done = self.dir.join(format!("done-{n}"));
        let result = wait_for("the hook's end", || std::fs::read_to_string(&done).ok());
        assert_eq!(result, r#"[0,"",""]"#, "{args:?}: code, stdout, stderr");
    }

    /// The terminal's status records.
    fn records(&self) -> Vec<Value> {
        let call = json!({"session_id": self.session, "block_id": self.block, "args": {}});
        let method = "com.superlogical.terminal.program_status";
        let reply = rex(&["api", "call", method, &call.to_string()]);
        let reply: Value = serde_json::from_str(&reply).unwrap();
        reply["records"].as_array().unwrap().clone()
    }

    /// Wait until the terminal's one record is `[state, kind, app, title]`.
    fn expect(&self, want: Value) {
        let start = Instant::now();
        loop {
            let records = self.records();
            let seen: Vec<Value> = records
                .iter()
                .map(|r| json!([r["state"], r["kind"], r["app"], r["title"]]))
                .collect();
            if seen == [want.clone()] {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "want {want}, the server has {records:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Agent<'_> {
    fn drop(&mut self) {
        let _ = Command::new("rex").args(["kill", &self.session]).output();
    }
}

#[test]
#[ignore = "needs a running rex server"]
fn a_hook_reports_the_lanes_state_to_rex() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let project = dir.join("proj");
    std::fs::create_dir(&project).unwrap();
    output(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&project),
    );
    let config = "[project]\nname = \"proj\"\n\n[tasks]\ndb_path = \"tasks.db\"\n";
    std::fs::write(project.join("keitora.toml"), config).unwrap();
    let env = [
        ("KEITORA_HOME", dir.join("home")),
        ("KEITORA_CONFIG_HOME", dir.join("config")),
        ("KEITORA_PROJECT", project.join("keitora.toml")),
    ]
    .map(|(name, path)| (name, path.display().to_string()));
    let task = |args: &[&str]| {
        let mut command = Command::new(KEITORA);
        command.arg("task").args(args).current_dir(&project);
        output(command.envs(env.clone()).env_remove("REX_BLOCK"))
    };
    task(&["new", "Überarbeite 日本語"]);
    task(&["claim", "1"]);
    let title = "Überarbeite 日本語";

    let mut agent = Agent::start(dir, &env);
    let claude = json!({"session_id": "s-1", "transcript_path": "/x/projects/p/s-1.jsonl"});
    let codex = json!({
        "session_id": "s-2",
        "turn_id": "t-1",
        "transcript_path": "/x/sessions/rollout-1-s-2.jsonl",
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"},
    });
    // Agents hide a hook's console; a hook on the terminal's own reports as well.
    for hidden in [true, false] {
        let mut step = |args: &[&str], payload: &Value, want: Value| {
            let mut session = vec!["session"];
            session.extend(args);
            agent.hook(&session, payload.clone(), hidden);
            agent.expect(want);
        };
        let of_claude = |state: &str| json!([state, null, "claude-code", title]);
        step(&["idle", "--payload-session"], &claude, of_claude("idle"));
        step(
            &["busy", "--payload-session"],
            &claude,
            of_claude("working"),
        );
        step(
            &["waiting", "--payload-session"],
            &claude,
            json!(["blocked", "permission", "claude-code", title]),
        );
        step(&["idle", "--stdin"], &claude, of_claude("done"));
        step(&["idle", "--failed"], &claude, of_claude("error"));
        step(
            &["gate", "--provider", "codex"],
            &codex,
            json!(["blocked", "permission", "codex", title]),
        );
        agent.hook(
            &["session", "offline", "--payload-session"],
            claude.clone(),
            hidden,
        );
        wait_for("the record gone", || {
            agent.records().is_empty().then_some(())
        });
    }
    let log = std::fs::read_to_string(dir.join("home/logs/hooks.log")).unwrap_or_default();
    assert_eq!(log, "", "no hook logged a failure");
}

/// Not a test: the agent of the test above, when that runs it in a terminal. Runs each
/// hook call it finds in its folder until the terminal ends.
#[test]
#[ignore = "run by a_hook_reports_the_lanes_state_to_rex"]
fn stand_in_agent() {
    let Some(dir) = std::env::var_os(AGENT_DIR) else {
        return;
    };
    let dir = Path::new(&dir);
    for n in 0.. {
        let call = dir.join(format!("call-{n}"));
        let call = wait_for("the next hook call", || std::fs::read_to_string(&call).ok());
        let call: Value = serde_json::from_str(&call).unwrap();
        let args = call["args"].as_array().unwrap();
        let mut hook = Command::new(KEITORA);
        hook.args(args.iter().map(|a| a.as_str().unwrap()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        if call["hidden"] == true {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            hook.creation_flags(CREATE_NO_WINDOW);
        }
        let mut hook = hook.spawn().unwrap();
        // Dropped at once, so the hook sees the end of its input. A hook that reads none
        // may be gone already.
        let mut stdin = hook.stdin.take().unwrap();
        let _ = stdin.write_all(call["payload"].as_str().unwrap().as_bytes());
        drop(stdin);
        let out = hook.wait_with_output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let result = json!([out.status.code(), text(&out.stdout), text(&out.stderr)]);
        put(&dir.join(format!("done-{n}")), &result.to_string());
    }
}
