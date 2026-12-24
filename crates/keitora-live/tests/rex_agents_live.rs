//! Real agent CLIs on the rex host, with Keitora's hooks reporting through the terminal:
//! `KEITORA_TEST_REAL_AGENTS=prompt cargo test -p keitora-live --test rex_agents_live -- --ignored --test-threads=1 --nocapture`.
//!
//! These tests start the agent CLIs found on `PATH` under the account they are signed in
//! to, so they do nothing unless `KEITORA_TEST_REAL_AGENTS` is set: `launch` starts each
//! agent and ends it again, `prompt` also sends it one short prompt, and `continue` starts
//! each on the newest conversation it kept for the test's folder (so after a `prompt` run
//! under the same `KEITORA_TEST_SCRATCH`), sending it nothing. `permission` sends one prompt
//! that makes the agent ask before it writes a file, says yes with a key and watches the lane
//! read blocked, then at work, then done. `adopted` sends its one prompt through a second
//! host that took the pane back, as an app that started again does. An agent that asks
//! whether to trust the test's folder is told yes, which that agent records in its own
//! configuration. A test whose agent is not installed passes without doing anything.
//!
//! The worktree, the Keitora home and the project are the test's own, under
//! `KEITORA_TEST_SCRATCH` when that names a folder. Every rex session carries a `ktest-`
//! home tag and is ended again; no other session is touched, and the server is never
//! started or stopped. The built `keitora` CLI beside the test binary runs the hooks.
#![allow(clippy::disallowed_methods)] // a live test reads its own environment

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use keitora_core::agent_list::AgentInfo;
use keitora_core::resume::ResumeDecision;
use keitora_live::rex_host::{RexHost, RexSpec};
use keitora_live::sessions::{AgentArgs, HostPane, PaneIo, PaneKey, SessionHost};
use keitora_rex::Endpoint;
use keitora_tasks::CliKind;

const MODE: &str = "KEITORA_TEST_REAL_AGENTS";
const SCRATCH: &str = "KEITORA_TEST_SCRATCH";
/// How long an agent gets to start, and to answer.
const PATIENCE: Duration = Duration::from_secs(60);
const PROMPT: &str = "Reply with the single word ok.";
/// A prompt an agent in its usual mode asks about before it acts: it writes a file.
const ASKING_PROMPT: &str =
    "Create a file named ktest-note.txt containing the word ok, then reply with the single word ok.";
/// The wait between a typed line and its Enter, as the flows that type into a lane use.
const SUBMIT_DELAY: Duration = Duration::from_millis(60);
/// What both agents ask of a folder they have not seen.
const TRUST_QUESTION: &str = "Trust this folder?";

/// What the run does with each agent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Launch,
    Prompt,
    /// Start on the folder's newest conversation, with the words a lane's resume uses.
    Continue,
    /// One prompt the agent must ask about before it acts on it.
    Permission,
    /// One prompt, sent and watched by another host that adopted the pane.
    Adopted,
}

fn mode() -> Option<Mode> {
    match std::env::var(MODE).ok()?.as_str() {
        "launch" => Some(Mode::Launch),
        "prompt" => Some(Mode::Prompt),
        "continue" => Some(Mode::Continue),
        "permission" => Some(Mode::Permission),
        "adopted" => Some(Mode::Adopted),
        _ => None,
    }
}

/// `name`'s program on `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
}

/// The `keitora` CLI built beside this test binary.
fn keitora_cli() -> Option<PathBuf> {
    let deps = std::env::current_exe().ok()?;
    let cli = deps
        .parent()?
        .parent()?
        .join(format!("keitora{}", std::env::consts::EXE_SUFFIX));
    cli.is_file().then_some(cli)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
}

/// A project of one worktree, a Keitora home for its hooks, and what a pane needs to reach
/// them.
struct World {
    _tmp: tempfile::TempDir,
    lane: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new(cli: CliKind, keitora: &Path) -> World {
        // Under a scratch folder each agent's world keeps its place, so an agent that
        // records its trust of the folder records one folder, not one a run.
        let tmp = tempfile::tempdir().unwrap();
        let root = match std::env::var_os(SCRATCH) {
            Some(dir) => {
                let dir = PathBuf::from(dir).join(format!("rex-agents-{}", cli.spec().binary));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                dir
            }
            None => tmp.path().to_path_buf(),
        };
        let root = std::fs::canonicalize(root).unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let lane = root.join("proj");
        std::fs::create_dir_all(&lane).unwrap();
        git(&lane, &["init", "-q"]);
        let config = "[project]\nname = \"proj\"\n\n[tasks]\ndb_path = \"tasks.db\"\n";
        std::fs::write(lane.join("keitora.toml"), config).unwrap();
        let bin = keitora.to_string_lossy();
        keitora_core::hooks::claude::install_hooks_for(&lane, &bin);
        if cli == CliKind::Codex {
            keitora_core::hooks::codex::install_codex_hooks_for(&lane, &bin);
        }
        let env = [
            ("KEITORA_HOME", root.join("home")),
            ("KEITORA_CONFIG_HOME", root.join("config")),
            ("KEITORA_PROJECT", lane.join("keitora.toml")),
        ]
        .map(|(name, path)| (name.to_owned(), path.display().to_string()))
        .to_vec();
        World {
            _tmp: tmp,
            lane,
            env,
        }
    }

    /// The state the hooks last recorded for the worktree.
    fn hook_state(&self) -> Option<String> {
        let db = self.lane.join("tasks.db");
        if !db.is_file() {
            return None;
        }
        let store = keitora_tasks::LocalStore::open_read_only(&db.to_string_lossy()).ok()?;
        store.session_state_get("proj").ok().flatten()
    }
}

/// A host for the home tagged `ktest-<this process>-<name>`, which ends every session of that
/// home when dropped.
struct Home(RexHost);

impl Home {
    fn new(w: &World, name: &str) -> Home {
        let vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let rules = keitora_live::sessions::rules::platform::current();
        let spec = RexSpec {
            rules,
            tag: format!("ktest-{}-{name}", std::process::id()),
            earlier_tags: Vec::new(),
            server_mark: None,
            shell: rules.shell(&vars).unwrap(),
            utf8: true,
            allowed: vec![w.lane.clone()],
            update_home: None,
            forbidden: Vec::new(),
            base_env: w.env.clone(),
            pane_vars: Vec::new(),
            cli_dir: None,
        };
        let endpoint = Endpoint::local().expect("a rex server runs on this machine");
        Home(RexHost::new(endpoint, spec).unwrap())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Err(e) = self.0.stop() {
            eprintln!("a test home's sessions were not ended: {e}");
        }
    }
}

/// Call a method of the pane's terminal with rex's own command line, for what the host
/// has no verb for. Gives the reply's text.
fn terminal_call(pane: &HostPane, method: &str, args: serde_json::Value) -> String {
    let Some((session, block)) = pane.pane_id.split_once(' ') else {
        return String::new();
    };
    let call = serde_json::json!({"session_id": session, "block_id": block, "args": args});
    let method = format!("com.superlogical.terminal.{method}");
    let out = Command::new("rex")
        .args(["api", "call", &method, &call.to_string()])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        Err(e) => format!("not read: {e}"),
    }
}

/// What rex itself holds for restarting the pane's program.
fn resume_records(pane: &HostPane) -> String {
    terminal_call(pane, "program_resume_records", serde_json::json!({}))
}

/// Who reported the terminal's status and as what: each record's state, kind, app and the
/// name of the program in the foreground when it arrived.
fn status_records(pane: &HostPane) -> String {
    let reply = terminal_call(pane, "program_status", serde_json::json!({}));
    let Ok(reply) = serde_json::from_str::<serde_json::Value>(&reply) else {
        return reply;
    };
    let records = reply["records"].as_array().cloned().unwrap_or_default();
    let brief: Vec<_> = records
        .iter()
        .map(|r| serde_json::json!([r["id"], r["state"], r["kind"], r["app"], r["owner"]["name"]]))
        .collect();
    serde_json::Value::from(brief).to_string()
}

/// One agent's run, with a line on stderr for every change of what the host says about it.
struct Run<'a> {
    host: &'a RexHost,
    world: &'a World,
    pane: HostPane,
    start: Instant,
    last: Option<String>,
    /// Every status the host gave, in order, without repeats.
    seen: Vec<String>,
    /// The keys that say yes to the agent's folder-trust question.
    trust_keys: &'static [&'static str],
}

impl Run<'_> {
    fn note(&self, text: &str) {
        eprintln!("[{:6.1}s] {text}", self.start.elapsed().as_secs_f32());
    }

    fn agent(&mut self) -> Option<AgentInfo> {
        let info = self.host.agents().ok()?.into_iter().next()?;
        let line = format!(
            "agent={:?} status={} launching={} changes={} completion={:?} hooks={:?}",
            info.agent,
            info.agent_status,
            info.launch_pending,
            info.state_change_seq,
            info.completion_seq,
            self.world.hook_state(),
        );
        if self.last.as_deref() != Some(&line) {
            self.note(&line);
            self.note(&format!("  rex has {}", status_records(&self.pane)));
            self.last = Some(line);
        }
        if self.seen.last() != Some(&info.agent_status) {
            self.seen.push(info.agent_status.clone());
        }
        Some(info)
    }

    fn screen(&self) -> String {
        self.host.read(&self.pane, 60).unwrap_or_default()
    }

    /// Watch until `done` says so, answering a folder-trust question on the way.
    fn until(&mut self, what: &str, mut done: impl FnMut(&AgentInfo, &str) -> bool) -> AgentInfo {
        let begun = Instant::now();
        let mut trusted = false;
        loop {
            let screen = self.screen();
            if let Some(info) = self.agent() {
                if done(&info, &screen) {
                    return info;
                }
                let asks = screen.contains(TRUST_QUESTION);
                if asks && !trusted && info.agent.is_some() {
                    self.note(&format!(
                        "a trust question shows while the host says {}",
                        info.agent_status
                    ));
                    // The question is drawn before it takes keys.
                    std::thread::sleep(Duration::from_millis(1500));
                    for key in self.trust_keys {
                        let reply =
                            terminal_call(&self.pane, "write", serde_json::json!({"data": key}));
                        self.note(&format!("  typed {key:?}: {reply}"));
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    trusted = true;
                }
            }
            if begun.elapsed() > PATIENCE {
                panic!("never saw {what}; the screen:\n{screen}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Start `cli` in a pane as a lane does, and in [`Mode::Prompt`] send it one prompt.
///
/// `ready` shows on the screen once the agent takes a prompt; `start_hook` says whether its
/// start hook reports before the first prompt.
fn run_agent(cli: CliKind, ready: &str, start_hook: bool, trust_keys: &'static [&'static str]) {
    let Some(mode) = mode() else {
        eprintln!("{MODE} is not set: nothing is started");
        return;
    };
    let name = cli.spec().binary;
    let (Some(exe), Some(keitora)) = (on_path(name), keitora_cli()) else {
        eprintln!("no {name} on PATH, or no built keitora CLI: nothing is started");
        return;
    };
    let world = World::new(cli, &keitora);
    let home = Home::new(&world, name);
    let host = &home.0;
    host.start().unwrap();
    let pane = host.create(&world.lane, &[], Some(&exe)).unwrap();
    let decision = match mode {
        Mode::Continue => ResumeDecision::Continue,
        Mode::Launch | Mode::Prompt | Mode::Permission | Mode::Adopted => ResumeDecision::Fresh,
    };
    // An account set up to act without asking never shows the question this mode is for, so
    // the line asks for the agent's own asking mode. Nothing is saved: it is this run's flag.
    let asking: &[&str] = match (mode, cli) {
        (Mode::Permission, CliKind::Claude) => &["--permission-mode", "default"],
        // Codex has no flag that makes it ask before a write inside its own folder: it
        // runs as the account has it, and says so when no question came.
        _ => &[],
    };
    let extra: Vec<String> = asking.iter().map(|w| (*w).to_owned()).collect();
    let args = AgentArgs::launch(cli, &decision, false, &extra);
    eprintln!("the line's words: {:?}", args.words());
    host.run_agent(&pane, &exe, args).unwrap();
    let mut run = Run {
        host,
        world: &world,
        pane: pane.clone(),
        start: Instant::now(),
        last: None,
        seen: Vec::new(),
        trust_keys,
    };

    // Up: the agent is the pane's program, at rest, its start hook has reported and its
    // prompt shows.
    let at_prompt = |info: &AgentInfo, screen: &str| {
        info.agent.as_deref() == Some(name)
            && info.agent_status == "idle"
            && !info.launch_pending
            && (!start_hook || world.hook_state().as_deref() == Some("idle"))
            && screen.contains(ready)
            && !screen.contains(TRUST_QUESTION)
    };
    run.until("the agent at rest at its prompt", at_prompt);
    // A question may be drawn a moment before the agent says it waits: look once more.
    std::thread::sleep(Duration::from_secs(2));
    let up = run.until("the agent still at rest at its prompt", at_prompt);
    assert_eq!(up.pane_id, pane.pane_id);
    assert_eq!(up.completion_seq, None, "no work was done yet");
    run.note(&format!("rex's resume records: {}", resume_records(&pane)));

    if mode == Mode::Prompt {
        run.seen.clear();
        host.send_text(&pane, PROMPT).unwrap();
        // As a lane's flows do; the host keeps the Enter further from the text itself.
        std::thread::sleep(SUBMIT_DELAY);
        host.send_keys(&pane, PaneKey::Enter).unwrap();
        run.until("the agent at work", |info, _| {
            info.agent_status == "working"
        });
        let done = run.until("the agent done", |info, _| {
            matches!(info.agent_status.as_str(), "idle" | "done") && info.completion_seq.is_some()
        });
        assert_eq!(done.agent.as_deref(), Some(name));
        // The hook that ends the turn records it in the store as well.
        run.until("the turn's end in the store", |_, _| {
            world.hook_state().as_deref() == Some("idle")
        });
        // The reply is drawn a moment after the turn ends. The prompt's own line ends in
        // a full stop; the reply's does not.
        run.until("the reply on the screen", |_, screen| {
            screen.lines().any(|l| l.trim_end().ends_with("ok"))
        });
        run.note(&format!("statuses after the prompt: {:?}", run.seen));
        run.note(&format!("rex's resume records: {}", resume_records(&pane)));
    }

    if mode == Mode::Permission {
        run.seen.clear();
        host.send_text(&pane, ASKING_PROMPT).unwrap();
        std::thread::sleep(SUBMIT_DELAY);
        host.send_keys(&pane, PaneKey::Enter).unwrap();
        // An agent set up to write without asking goes straight to done: that is said, not
        // failed, since the setting is the user's own.
        let first = run.until("the agent blocked on its question, or done", |info, _| {
            info.agent_status == "blocked"
                || (matches!(info.agent_status.as_str(), "idle" | "done")
                    && info.completion_seq.is_some())
        });
        if first.agent_status == "blocked" {
            run.note(&format!(
                "blocked; the screen's last lines:\n{}",
                tail(&run.screen(), 12)
            ));
            assert_eq!(first.completion_seq, None, "a question is not a turn's end");
            // The question takes keys a moment after it is drawn; its first choice is yes.
            std::thread::sleep(Duration::from_millis(1500));
            host.send_keys(&pane, PaneKey::Enter).unwrap();
            run.until("the agent at work again after the answer", |info, _| {
                info.agent_status != "blocked"
            });
            let done = run.until("the agent done", |info, _| {
                matches!(info.agent_status.as_str(), "idle" | "done")
                    && info.completion_seq.is_some()
            });
            assert_eq!(done.agent.as_deref(), Some(name));
        } else {
            run.note("the agent did not ask: it is set up to write without a question");
        }
        run.note(&format!("statuses after the prompt: {:?}", run.seen));
    }

    if mode == Mode::Adopted {
        // Another run of the app on the same home: it finds the session, takes the pane
        // back and has heard none of what the first host heard.
        let again = Home::new(&world, name);
        let second = &again.0;
        second.start().unwrap();
        assert_eq!(
            second.adopt(std::slice::from_ref(&pane)).unwrap(),
            std::slice::from_ref(&pane)
        );
        let mut later = Run {
            host: second,
            world: &world,
            pane: pane.clone(),
            start: Instant::now(),
            last: None,
            seen: Vec::new(),
            trust_keys,
        };
        let taken = later.until("the adopted pane's agent at rest", |info, _| {
            info.agent.as_deref() == Some(name) && info.agent_status == "idle"
        });
        assert_eq!(
            taken.completion_seq, None,
            "an adopted pane's rest is not a turn's end"
        );
        later.seen.clear();
        second.send_text(&pane, PROMPT).unwrap();
        std::thread::sleep(SUBMIT_DELAY);
        second.send_keys(&pane, PaneKey::Enter).unwrap();
        later.until("the adopted agent at work", |info, _| {
            info.agent_status == "working"
        });
        later.until("the adopted agent done", |info, _| {
            matches!(info.agent_status.as_str(), "idle" | "done") && info.completion_seq.is_some()
        });
        later.note(&format!("statuses on the adopted pane: {:?}", later.seen));
        second.close(&pane).unwrap();
        // The second home's end must not stop what the first still lists.
        std::mem::forget(again);
        assert_eq!(host.list().unwrap(), []);
        return;
    }

    host.close(&pane).unwrap();
    assert_eq!(host.list().unwrap(), []);
    run.note("closed");
}

/// The last `n` lines of `screen` that hold anything.
fn tail(screen: &str, n: usize) -> String {
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[test]
#[ignore = "starts the real Claude Code on a rex server running on this machine"]
fn claude_code_runs_in_a_pane_and_its_hooks_reach_the_lane() {
    // Its question starts on "No": one down, then Enter.
    run_agent(CliKind::Claude, "\u{276f}", true, &["\x1b[B", "\r"]);
}

#[test]
#[ignore = "starts the real Codex on a rex server running on this machine"]
fn codex_runs_in_a_pane_and_its_hooks_reach_the_lane() {
    run_agent(CliKind::Codex, "\u{203a}", false, &["\r"]);
}
