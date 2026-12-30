//! Keitora CLI (`keitora`) — a thin command layer over the `keitora-tasks` library.
//! Task tracking (`keitora task …`), session state (`keitora session …`), project
//! configuration (`keitora config …`) and the app's status (`keitora status`) from the
//! terminal.
#![allow(clippy::disallowed_methods)] // this crate is its own process: it reads its environment

mod agent_cmd;
mod bounded_read;
mod dispatch_wait;
mod gate;
mod hook_log;
mod output;
mod program_status;
mod registry;
mod roots;
mod status;
mod terminal_device;

use std::error::Error;
use std::io::IsTerminal;

use clap::{Parser, Subcommand};
use keitora_tasks::{
    current_worktree, find_legacy_config, migrate_legacy, resolve, BackendError, ClaimOutcome,
    Config, DispatchLogEntry, DispatchRequest, HookEvent, ListFilter, LocalStore, PathRoots,
    ProjectConfig, ResolveError, Task, TaskBackend, TaskUpdate, UserConfig, WorktreeSession,
    PENDING, PRIORITIES, STATUSES,
};
use program_status::{Agent, TurnEnd};
use serde_json::json;

#[cfg(test)]
mod hook_command_tests;
mod hook_payload;

#[derive(Parser)]
#[command(
    name = "keitora",
    about = "Keitora — task tracking, sessions, config, and status",
    version
)]
struct Cli {
    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cross-worktree task tracking (list, claim, done, …)
    #[command(subcommand)]
    Task(TaskCmd),
    /// Record this worktree's agent session state (used by agent hooks)
    Session {
        /// One of: idle | busy | waiting | offline, or `gate` (a permission hook older
        /// versions installed; it decides nothing)
        state: String,
        /// Read the hook's JSON payload from stdin and take the worktree from its
        /// `cwd` (else `workspacePaths[0]`); never fails the hook
        #[arg(long)]
        stdin_payload: bool,
        /// With `--stdin-payload`: do nothing unless the payload has `fullyIdle: true`
        #[arg(long, requires = "stdin_payload")]
        if_fully_idle: bool,
        /// `gate` only: the agent CLI running the hook (claude | codex)
        #[arg(long)]
        provider: Option<String>,
        /// `idle` only (Stop hook): read the hook's JSON payload from stdin and record
        /// its `session_id`; prints nothing
        #[arg(long, conflicts_with = "stdin_payload")]
        stdin: bool,
        /// `idle` only (StopFailure hook): the turn ended with an error; prints nothing
        #[arg(long)]
        failed: bool,
        /// Read the hook's JSON payload from stdin and record its `session_id` with
        /// the state; prints nothing
        #[arg(long, conflicts_with = "stdin_payload")]
        payload_session: bool,
    },
    /// Manage project configuration
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Show what the running Keitora app knows: rex link, request pipeline,
    /// each worktree's session, and health findings
    #[command(long_about = STATUS_ABOUT)]
    Status {
        /// Show one worktree in detail (its findings in full)
        worktree: Option<String>,
    },
}

const STATUS_ABOUT: &str = "\
Show what the running Keitora app knows about this project, read from its status \
file and the project's task database: whether the app runs and sees rex, whether \
the request pipeline is alive, each worktree's session as the app sees it (and its \
hook row), and the app's health findings. With a worktree, also that worktree's \
findings in full. Read-only: it never talks to rex and never \
writes. Without a running app it shows the hook rows only.

Exit codes: 0 with output; 1 when the project can't be resolved; 4 for an unknown \
worktree.";

#[derive(Subcommand)]
enum TaskCmd {
    /// List tasks (open + active by default)
    List {
        /// Include archived (old done/cancelled) tasks
        #[arg(long)]
        all: bool,
        /// Only tasks assigned to this worktree
        #[arg(long)]
        mine: bool,
        /// Include backlog-status tasks
        #[arg(long)]
        backlog: bool,
    },
    /// Create a task
    New {
        title: String,
        #[arg(short = 'd', long = "desc")]
        desc: Option<String>,
        #[arg(short = 'p', long = "priority", default_value = "normal")]
        priority: String,
        /// Comma-separated tags
        #[arg(short = 't', long = "tags")]
        tags: Option<String>,
    },
    /// Show task details + activity log
    Show { id: i64 },
    /// Claim a task for this worktree
    Claim { id: i64 },
    /// Release a claim
    Unclaim { id: i64 },
    /// Mark a task done. An agent finishes with `review`, and marks a task done only when
    /// a human has told it to
    Done {
        id: i64,
        /// No longer needed: accepted so that older prompts and scripts keep working
        #[arg(long, hide = true)]
        force: bool,
    },
    /// Hand a finished task over for review; it stays in this worktree's lane until a
    /// human marks it done. Records the current git branch if the task has none
    Review {
        id: i64,
        /// The pull request with the work, shown on the board card
        #[arg(long = "pr")]
        pr: Option<String>,
    },
    /// Mark a task cancelled
    Cancel { id: i64 },
    /// Punt a task to the backlog (hidden from the board and from dispatch)
    Backlog { id: i64 },
    /// Move a task to Ready: out of its worktree's lane while it waits on a next step,
    /// remembering the worktree so dispatching it again resumes there
    Ready {
        id: i64,
        /// What it waits on: planning, implementation, merge, ci_playtest,
        /// editor_playtest, quiet_machine or unblocking
        #[arg(long)]
        pending: Option<String>,
    },
    /// Bring a backlog, done or cancelled task back to open, unassigned
    #[command(visible_alias = "unbacklog")]
    Reopen { id: i64 },
    /// Update task fields
    Update {
        id: i64,
        #[arg(short = 't', long = "title")]
        title: Option<String>,
        #[arg(short = 'd', long = "desc")]
        desc: Option<String>,
        #[arg(short = 'p', long = "priority")]
        priority: Option<String>,
        #[arg(short = 's', long = "status")]
        status: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        /// The task's pull request ("" clears it)
        #[arg(long = "pr")]
        pr: Option<String>,
        /// What the task waits on (see `task ready`; "" clears it)
        #[arg(long)]
        pending: Option<String>,
        /// Replace the tags (comma-separated; "" clears them)
        #[arg(long = "tags")]
        tags: Option<String>,
    },
    /// Search tasks by title/description
    Find { term: String },
    /// Kanban board grouped by worktree
    Board {
        #[arg(long)]
        backlog: bool,
    },
    /// Add a dependency: <task_id> is blocked by <depends_on>
    Block { task_id: i64, depends_on: i64 },
    /// Remove a dependency
    Unblock { task_id: i64, depends_on: i64 },
    /// Show the dependency tree
    Deps { id: i64 },
    /// Permanently delete a task.
    #[command(visible_alias = "rm")]
    Delete { id: i64 },
    /// Ask the running Keitora app to dispatch a task, as a board drop would: the task
    /// is assigned to the worktree's lane at once and sent when that session is idle
    /// and the card is at the front of the lane (until then it is pending there).
    /// Without --worktree the app picks one from the dispatch pool: an idle session
    /// first, else the shortest queue. Needs the app running, with this project
    /// registered in it.
    ///
    /// With --file the dispatch points at one of the project's own files instead of a
    /// Keitora task: the lane's agent is told to read that file as committed and carry it
    /// out, and the project's records stay the only record. Keitora keeps a delivery note
    /// on the lane, closes it when that agent ends its turn, and then tells the lane that
    /// asked.
    Dispatch {
        /// The task to dispatch (leave out with --file)
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        id: Option<i64>,
        /// Dispatch this committed file of the project instead of a task
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// With --file: what the project calls this dispatch (default: the file's name
        /// without its extension)
        #[arg(long = "id", requires = "file", value_name = "DISPATCH_ID")]
        dispatch_id: Option<String>,
        /// The worktree to dispatch onto (default: auto-pick from the dispatch pool)
        #[arg(long)]
        worktree: Option<String>,
        /// Wait up to this many seconds for the app's outcome (0: don't wait)
        #[arg(long, default_value_t = 0)]
        wait: u64,
        /// After the prompt is sent, keep waiting (within --wait) until the worktree's
        /// agent claims the task; exit non-zero if it doesn't
        #[arg(long)]
        until_claimed: bool,
    },
    /// Stream session-state changes, dispatch-log entries and dispatch requests
    /// (one line per change; JSON lines with --json) until interrupted
    Watch {
        /// Only this worktree's changes
        #[arg(long)]
        worktree: Option<String>,
        /// Poll interval in milliseconds
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Scaffold a new keitora.toml in the current project root
    Init,
    /// Migrate a legacy task-config.json to keitora.toml
    Migrate,
    /// List registered projects and show which is active
    Projects,
    /// Set the active project by name
    Use {
        /// The name of a registered project (as shown by `config projects`)
        name: String,
    },
    /// Show or set the command a worktree's agent sessions start with, or the one its
    /// next session starts with (`--next`)
    AgentCommand(agent_cmd::AgentCommandArgs),
    /// Show or set the folder inside a worktree its agent starts in
    AgentFolder(agent_cmd::AgentFolderArgs),
    /// Show or set the line typed into a worktree's agent after Keitora resumes its
    /// session by itself (the terminal server was lost, e.g. the computer restarted)
    ResumeText(agent_cmd::ResumeTextArgs),
}

// ---- ANSI helpers ----
fn pri_marker(p: &str) -> &'static str {
    match p {
        "urgent" => "\x1b[31m■\x1b[0m",
        "high" => "\x1b[33m■\x1b[0m",
        "normal" => "\x1b[36m■\x1b[0m",
        "low" => "\x1b[90m■\x1b[0m",
        _ => "■",
    }
}
fn status_label(s: &str) -> String {
    let c = match s {
        "open" => "\x1b[37mopen\x1b[0m",
        "active" => "\x1b[32mactive\x1b[0m",
        "review" => "\x1b[33mreview\x1b[0m",
        "ready" => "\x1b[36mready\x1b[0m",
        "backlog" => "\x1b[35mbacklog\x1b[0m",
        "done" => "\x1b[90mdone\x1b[0m",
        "cancelled" => "\x1b[90mcancelled\x1b[0m",
        other => other,
    };
    c.to_string()
}

async fn print_task_row(backend: &dyn TaskBackend, t: &Task) -> Result<(), Box<dyn Error>> {
    let blocked = backend.blocked_by(t.id).await?;
    let blocked_str = if blocked.is_empty() {
        String::new()
    } else {
        let ids = blocked
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(",");
        format!(" \x1b[31m[blocked by {ids}]\x1b[0m")
    };
    let assignee = t
        .assigned_to
        .as_deref()
        .map(|a| format!("\x1b[35m@{a}\x1b[0m"))
        .unwrap_or_default();
    let tags = if t.tags.is_empty() {
        String::new()
    } else {
        format!(" \x1b[90m[{}]\x1b[0m", t.tags.join(","))
    };
    println!(
        "  {} #{}  {}  {}  {}{}{}",
        pri_marker(&t.priority),
        t.id,
        status_label(&t.status),
        t.title,
        assignee,
        tags,
        blocked_str
    );
    Ok(())
}

/// Split a comma-separated `--tags` value: trimmed, empties and repeats dropped.
fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for t in raw.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !tags.iter().any(|x| x == t) {
            tags.push(t.to_string());
        }
    }
    tags
}

fn validate(value: &str, allowed: &[&str], label: &str) -> Result<(), Box<dyn Error>> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "invalid {label} \"{value}\" — must be one of: {}",
            allowed.join(", ")
        )
        .into())
    }
}

/// The actor identity used for CLI-originated writes: the current git worktree name.
/// Matches the behaviour of `Store::open` which baked in `current_worktree()` at
/// construction time.
fn cli_actor() -> String {
    current_worktree()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The CLI serves the user's live Keitora, also when a test run built it.
    keitora_tasks::allow_live_paths();
    set_spawn_path();
    if let Err(e) = run().await {
        // An empty message means the command already printed its result on stdout.
        let msg = e.to_string();
        if !msg.is_empty() {
            eprintln!("error: {msg}");
        }
        std::process::exit(output::exit_code(e.as_ref()));
    }
}

/// On unix, the `PATH` `git` and `gh` run with: Homebrew's folders, `/usr/local/bin` and
/// `~/.local/bin` ahead of the inherited one, so an LFS checkout finds `git-lfs` however
/// the CLI was started. Asks no login shell.
fn set_spawn_path() {
    #[cfg(unix)]
    {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        let inherited = std::env::var_os("PATH");
        let inherited = inherited.as_ref().map(|p| p.to_string_lossy());
        let path = keitora_tasks::prepend_path_dirs(
            &keitora_tasks::extra_path_dirs(home.as_deref().map(std::path::Path::new)),
            inherited.as_deref(),
        );
        keitora_tasks::set_unix_spawn_path(path.into());
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    let roots = roots::from_env();

    // The gate is a blocking hook that must exit 0 with no stray output on every path,
    // so it runs before anything here can fail (it resolves the project itself).
    if let Cmd::Session {
        ref state,
        ref provider,
        ..
    } = cli.cmd
    {
        if state == "gate" {
            gate::gate_main(&roots, provider.as_deref());
        }
    }

    // Config subcommands do not need the store; short-circuit before resolve().
    if let Cmd::Config(ref sub) = cli.cmd {
        return run_config(&roots, sub, cli.json);
    }

    let Cmd::Session {
        stdin_payload,
        if_fully_idle,
        ..
    } = cli.cmd
    else {
        return run_resolved(&roots, cli, false).await;
    };
    let invoked_by_hook = session_invoked_by_hook(&cli.cmd);

    // A session hook: its output is discarded, so failures go to the hook log.
    let result = if stdin_payload {
        // Move into the payload's directory before resolve(); a payload naming no
        // usable directory is a deliberate skip.
        match enter_payload_dir(if_fully_idle) {
            // A fully idle Stop ends the turn.
            Ok(()) => run_resolved(&roots, cli, if_fully_idle).await,
            Err(skip) => {
                if skip.logged() {
                    hook_log::log(&roots, keitora_tasks::HookLogLevel::Warn, &skip.message());
                }
                Ok(())
            }
        }
    } else {
        run_resolved(&roots, cli, false).await
    };
    // `--stdin-payload` never fails the hook (an agent must not break on Keitora's
    // account).
    finish_session(result, stdin_payload, invoked_by_hook, |m| {
        hook_log::log(&roots, keitora_tasks::HookLogLevel::Error, m)
    })
}

/// Whether a `keitora session` command carries a flag only an agent hook passes.
/// A bare `keitora session <state>` is taken as run by hand.
fn session_invoked_by_hook(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Session {
            stdin_payload,
            stdin,
            failed,
            payload_session,
            ..
        } if *stdin_payload || *stdin || *failed || *payload_session
    )
}

/// A session command's result: an error is logged to the hook log when a hook ran
/// the command (`invoked_by_hook`), then swallowed in hook mode (the process exits
/// 0) or propagated otherwise.
fn finish_session(
    result: Result<(), Box<dyn Error>>,
    hook_mode: bool,
    invoked_by_hook: bool,
    log: impl FnOnce(&str),
) -> Result<(), Box<dyn Error>> {
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            if invoked_by_hook {
                log(&e.to_string());
            }
            if hook_mode {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

/// Read the hook payload from stdin and change into its directory, or say why the hook
/// does nothing (unreadable, oversize, filtered out, no such dir).
fn enter_payload_dir(if_fully_idle: bool) -> Result<(), hook_payload::PayloadSkip> {
    use hook_payload::{
        interpret_payload, read_capped, read_outcome, PayloadAction, PayloadSkip, MAX_PAYLOAD_BYTES,
    };
    let raw = read_outcome(read_capped(&mut std::io::stdin(), MAX_PAYLOAD_BYTES))?;
    let cwd = match interpret_payload(&raw, if_fully_idle) {
        PayloadAction::Run { cwd } => cwd,
        PayloadAction::Skip(why) => return Err(why),
    };
    if cwd.is_dir() && std::env::set_current_dir(&cwd).is_ok() {
        Ok(())
    } else {
        Err(PayloadSkip::NotADirectory(cwd))
    }
}

/// `$KEITORA_PROJECT`: a `keitora.toml`, or a folder with one, that resolution takes over
/// the registry and the working directory.
pub(crate) fn project_env() -> Option<String> {
    std::env::var("KEITORA_PROJECT").ok()
}

/// Everything after the config short-circuit: resolve the project, open the
/// stores and run the task or session command. `turn_end`: a hook that already read
/// stdin says the turn ended (see [`run_session`]).
async fn run_resolved(roots: &PathRoots, cli: Cli, turn_end: bool) -> Result<(), Box<dyn Error>> {
    let config = resolve(roots, project_env().as_deref())
        .map(Config::from_project)
        .map_err(|e| -> Box<dyn Error> {
            match e {
                ResolveError::NotFound | ResolveError::NeedsOnboarding => {
                    "no keitora.toml found — run `keitora config init` to create one, \
                     or `keitora config migrate` if you have a legacy task-config.json"
                        .into()
                }
                ResolveError::Io(msg) => msg.into(),
            }
        })?;

    // Session hooks and `status` need only the local store: they never open the task
    // backend (a GitHub backend must not be contacted to record a hook).
    let task = match cli.cmd {
        Cmd::Config(_) => unreachable!("handled above"),
        Cmd::Session {
            state,
            provider,
            stdin,
            failed,
            payload_session,
            stdin_payload,
            ..
        } => {
            return run_session(
                roots,
                &config,
                &state,
                provider.as_deref(),
                SessionCapture {
                    stdin,
                    failed,
                    turn_end,
                    payload_session,
                },
                Agent::from_flags(stdin_payload, failed),
                cli.json,
            )
        }
        Cmd::Task(task) => task,
        Cmd::Status { worktree } => {
            return run_status(roots, &config, worktree.as_deref(), cli.json)
        }
    };

    let backend = keitora_tasks::open_backend(config.project_config())?;
    let local = LocalStore::open(&config.db_path)?;
    run_task(roots, task, backend.as_ref(), &local, &config, cli.json).await
}

/// The hook flags of one `keitora session` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SessionCapture {
    /// `--stdin`: the Stop hook; read its payload from stdin for the `session_id`.
    stdin: bool,
    /// `--failed`: the turn ended with an error.
    failed: bool,
    /// A turn-ending `--stdin-payload --if-fully-idle` hook (Antigravity's Stop), whose
    /// payload was already read.
    turn_end: bool,
    /// `--payload-session`: read stdin only for the payload's `session_id`.
    payload_session: bool,
}

impl SessionCapture {
    /// Whether this call is a hook's report of a turn's end.
    fn ends_turn(&self, state: &str) -> bool {
        self.failed || self.stdin || (self.turn_end && state == "idle")
    }

    /// Whether this call reads the hook's payload from stdin: the Stop hook of a turn
    /// that did not fail, else a `--payload-session` hook.
    fn reads_stdin(&self) -> bool {
        if self.stdin {
            !self.failed
        } else {
            self.payload_session
        }
    }
}

/// Most bytes of hook payload `keitora session` reads from stdin.
const SESSION_STDIN_CAP: u64 = 64 * 1024;
/// How long `keitora session` waits for stdin to reach its end.
const SESSION_STDIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// `keitora session <state>`: the hook entry point. Runs on every turn, so keep it
/// cheap: one targeted query for the active task id, no full list scan. Inside a rex
/// terminal the recorded state is then also reported to it; `agent` is the agent the
/// flags name, if they do.
fn run_session(
    roots: &PathRoots,
    config: &Config,
    state: &str,
    provider: Option<&str>,
    cap: SessionCapture,
    agent: Option<Agent>,
    json: bool,
) -> Result<(), Box<dyn Error>> {
    check_session_flags(state, provider, cap.stdin, cap.failed)?;
    let local = LocalStore::open(&config.db_path)?;
    let me = cli_actor();
    let agent = std::cell::Cell::new(agent);
    let quiet = record_session(&local, &me, state, &cap, || {
        let input = std::io::stdin();
        let terminal = input.is_terminal();
        let raw =
            bounded_read::read_bounded(input, SESSION_STDIN_CAP, SESSION_STDIN_TIMEOUT, terminal);
        agent.set(agent.get().or_else(|| Agent::from_payload(&raw)));
        raw
    })?;
    program_status::report(roots, &local, &me, reported_state(state, &cap), agent.get());
    if !quiet {
        emit_ok(json, &format!("  {me} session → {state}"))?;
    }
    Ok(())
}

/// What a `keitora session <state>` call reports to a rex terminal. A bare `idle` may be
/// a session's start or, from an older install or a fallback, a turn's end; it reads as
/// `idle`. The only `waiting` hooks with a payload are permission prompts.
fn reported_state(state: &str, cap: &SessionCapture) -> Option<program_status::State> {
    let turn = if cap.failed {
        TurnEnd::Failed
    } else if cap.stdin || cap.turn_end {
        TurnEnd::Finished
    } else {
        TurnEnd::None
    };
    let kind = cap
        .payload_session
        .then_some(program_status::Kind::Permission);
    program_status::state_for(state, turn, kind)
}

/// Record `me`'s session `state`, reading stdin through `read_stdin` at most once and
/// only for the forms that take a payload. Returns whether the command must print
/// nothing: the turn-end and `--payload-session` forms run with stdout attached to the
/// agent (a `UserPromptSubmit` hook's stdout enters its context).
fn record_session(
    local: &LocalStore,
    me: &str,
    state: &str,
    cap: &SessionCapture,
    read_stdin: impl FnOnce() -> Vec<u8>,
) -> Result<bool, Box<dyn Error>> {
    // The writing agent's session, from the payload of a Stop or `--payload-session`
    // hook. Antigravity's `--stdin-payload` records none: its payload's ids are not
    // known to match the session rex reports.
    let session_id = cap
        .reads_stdin()
        .then(read_stdin)
        .and_then(|payload| hook_payload::payload_session_id(&payload));
    let event = HookEvent {
        state,
        session_id: session_id.as_deref(),
    };
    local.record_hook_event(me, &event)?;
    Ok(cap.ends_turn(state) || cap.payload_session)
}

/// `keitora status`: read-only over the project's task DB and the app's `status.db`.
fn run_status(
    roots: &PathRoots,
    config: &Config,
    worktree: Option<&str>,
    json: bool,
) -> Result<(), Box<dyn Error>> {
    let local = LocalStore::open_read_only(&config.db_path).map_err(output::store_err)?;
    let worktree_cli = |w: &str| worktree_cli(roots, config, w);
    let status_db = roots.status_db();
    let input = status::StatusInput {
        local: &local,
        project: config.project_config().project.name.clone(),
        worktrees: config.worktrees.clone(),
        worktree_cli: &worktree_cli,
        status_db: Some(&status_db),
        now_ms: keitora_tasks::now_ms(),
    };
    let out = status::status(&input, worktree)?;
    println!("{}", out.render(json));
    Ok(())
}

/// The agent CLI worktree `w` of `config`'s project runs, by the registry under `roots`;
/// `None` when the registry can't be read.
fn worktree_cli(roots: &PathRoots, config: &Config, w: &str) -> Option<keitora_tasks::CliKind> {
    let user = UserConfig::load_from(&roots.registry_path()).ok()?;
    let entry = config.project_config().worktree_entry(w);
    Some(keitora_tasks::resolve_cli(entry.as_ref(), &user))
}

/// The app only reads requests from the DBs of projects in its registry; anywhere
/// else a request would sit unread until it expired.
fn require_registered(roots: &PathRoots, config: &Config) -> Result<(), String> {
    let root = &config.project_config().root;
    let registry = UserConfig::load_from(&roots.registry_path()).map_err(|e| e.to_string())?;
    if registry.project_ref_by_root(root).is_none() {
        return Err(unregistered_message(root));
    }
    Ok(())
}

/// Reject flag combinations `keitora session` doesn't support.
fn check_session_flags(
    state: &str,
    provider: Option<&str>,
    stdin: bool,
    failed: bool,
) -> Result<(), Box<dyn Error>> {
    if provider.is_some() {
        return Err("--provider applies to `session gate` only".into());
    }
    if (stdin || failed) && state != "idle" {
        return Err("--stdin and --failed apply to `session idle` only".into());
    }
    Ok(())
}

/// Dispatch the `keitora task …` subcommands. Split from `run` so the top-level
/// `Cmd` stays a flat task/session/config tree.
async fn run_task(
    roots: &PathRoots,
    task: TaskCmd,
    backend: &dyn TaskBackend,
    local: &LocalStore,
    config: &Config,
    json: bool,
) -> Result<(), Box<dyn Error>> {
    let me = cli_actor();

    match task {
        TaskCmd::List { all, mine, backlog } => {
            let filter = ListFilter {
                include_archived: all,
                include_backlog: backlog,
                assigned_to: if mine { Some(me.to_string()) } else { None },
                archive_days: config.archive_days,
            };
            let tasks = backend.list(&filter).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            } else if tasks.is_empty() {
                println!("  No tasks found.");
            } else {
                for t in &tasks {
                    print_task_row(backend, &t.task).await?;
                }
            }
        }

        TaskCmd::New {
            title,
            desc,
            priority,
            tags,
        } => {
            validate(&priority, &PRIORITIES, "priority")?;
            let tag_vec = tags.as_deref().map(parse_tags).unwrap_or_default();
            let task = backend
                .create(
                    &me,
                    &title,
                    desc.as_deref().unwrap_or(""),
                    &priority,
                    &tag_vec,
                    None,
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&task)?);
            } else {
                println!("  Created task #{}: {}", task.id, task.title);
            }
        }

        TaskCmd::Show { id } => {
            let twd = backend
                .get(id)
                .await?
                .ok_or_else(|| format!("task #{id} not found"))?;
            if json {
                let logs = backend.logs(id, 20).await?;
                let mut v = serde_json::to_value(&twd)?;
                v.as_object_mut()
                    .unwrap()
                    .insert("logs".into(), serde_json::to_value(logs)?);
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                let t = &twd.task;
                println!("\n  #{}  {}", t.id, t.title);
                println!(
                    "  Status: {}  Priority: {}",
                    status_label(&t.status),
                    t.priority
                );
                if let Some(a) = &t.assigned_to {
                    println!("  Assigned: @{a}");
                }
                if !t.description.is_empty() {
                    println!("  Description: {}", t.description);
                }
                if !t.tags.is_empty() {
                    println!("  Tags: {}", t.tags.join(", "));
                }
                if let Some(b) = &t.branch {
                    println!("  Branch: {b}");
                }
                if let Some(p) = &t.pr_url {
                    println!("  PR: {p}");
                }
                if let Some(p) = &t.pending {
                    println!("  Pending: {p}");
                }
                if let Some(w) = &t.last_worktree {
                    println!("  Last worktree: @{w}");
                }
                if !twd.blocked_by.is_empty() {
                    let ids = twd
                        .blocked_by
                        .iter()
                        .map(|b| format!("#{b}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!("  \x1b[31mBlocked by: {ids}\x1b[0m");
                }
                if !twd.blocks.is_empty() {
                    let ids = twd
                        .blocks
                        .iter()
                        .map(|b| format!("#{b}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!("  Blocks: {ids}");
                }
                println!("  Created: {}  Updated: {}", t.created_at, t.updated_at);
                let logs = backend.logs(id, 20).await?;
                if !logs.is_empty() {
                    println!("\n  Activity:");
                    for l in logs {
                        println!(
                            "    {}  @{}  {}  {}",
                            l.created_at, l.worktree, l.action, l.detail
                        );
                    }
                }
                println!();
            }
        }

        TaskCmd::Claim { id } => {
            let (task, msg) = match backend.claim(id, &me).await? {
                ClaimOutcome::Claimed(t) => (t, format!("  Claimed task #{id} for @{me}")),
                ClaimOutcome::AlreadyYours(t) => {
                    (t, format!("  Task #{id} is already yours (@{me})"))
                }
                ClaimOutcome::ClaimedUnverified(t) => (
                    t,
                    format!(
                        "  Claim submitted for #{id} — verify it stuck (eventually-consistent backend)"
                    ),
                ),
            };
            emit_task_msg(json, &task, &msg)?;
        }
        TaskCmd::Unclaim { id } => {
            backend.unclaim(id, &me).await?;
            emit_ok(json, &format!("  Released task #{id}"))?;
        }
        TaskCmd::Done { id, force: _ } => {
            let outcome = backend.set_done(id, &me).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({ "task": outcome.task, "unblocked": outcome.unblocked })
                    )?
                );
            } else {
                println!("  Completed task #{id}");
                if !outcome.unblocked.is_empty() {
                    let ids = outcome
                        .unblocked
                        .iter()
                        .map(|u| format!("#{u}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!("  Unblocked: {ids}");
                }
            }
        }
        TaskCmd::Review { id, pr } => {
            let mut task = backend.set_review(id, &me).await?;
            let upd = review_update(task.branch.as_deref(), current_branch().as_deref(), pr);
            if !upd.is_empty() {
                backend.update(id, &me, &upd).await?;
                task = backend.require(id).await?;
            }
            emit_task_msg(
                json,
                &task,
                &format!("  Task #{id} is ready for review; a human marks it done"),
            )?;
        }
        TaskCmd::Cancel { id } => {
            backend.cancel(id, &me).await?;
            emit_ok(json, &format!("  Cancelled task #{id}"))?;
        }
        TaskCmd::Backlog { id } => {
            backend.backlog(id, &me).await?;
            emit_ok(json, &format!("  Moved task #{id} to backlog"))?;
        }
        TaskCmd::Ready { id, pending } => {
            if let Some(p) = pending.as_deref().filter(|p| !p.is_empty()) {
                validate(p, &PENDING, "pending")?;
            }
            backend.ready(id, &me, pending.as_deref()).await?;
            emit_ok(json, &format!("  Moved task #{id} to Ready"))?;
        }
        TaskCmd::Reopen { id } => {
            let task = backend.reopen(id, &me).await?;
            emit_task_msg(json, &task, &format!("  Reopened task #{id}"))?;
        }

        TaskCmd::Update {
            id,
            title,
            desc,
            priority,
            status,
            branch,
            pr,
            pending,
            tags,
        } => {
            if let Some(p) = &priority {
                validate(p, &PRIORITIES, "priority")?;
            }
            if let Some(s) = &status {
                validate(s, &STATUSES, "status")?;
            }
            let upd = TaskUpdate {
                title,
                description: desc,
                priority,
                status,
                branch,
                pr_url: pr,
                pending,
                tags: tags.as_deref().map(parse_tags),
            };
            backend.update(id, &me, &upd).await?;
            emit_ok(json, &format!("  Updated task #{id}"))?;
        }

        TaskCmd::Find { term } => {
            let tasks = backend.find(&term, config.archive_days).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            } else if tasks.is_empty() {
                println!("  No tasks matching \"{term}\"");
            } else {
                for t in &tasks {
                    print_task_row(backend, t).await?;
                }
            }
        }

        TaskCmd::Board { backlog } => {
            let filter = ListFilter {
                include_archived: false,
                include_backlog: backlog,
                assigned_to: None,
                archive_days: config.archive_days,
            };
            let tasks = backend.list(&filter).await?;

            // Columns: open, ready, each worktree, [backlog], done.
            let mut order: Vec<String> = vec!["open".into(), "ready".into()];
            order.extend(config.worktrees.iter().cloned());
            if backlog {
                order.push("backlog".into());
            }
            order.push("done".into());

            let mut columns: std::collections::BTreeMap<String, Vec<Task>> =
                std::collections::BTreeMap::new();
            for col in &order {
                columns.insert(col.clone(), Vec::new());
            }
            for twd in tasks {
                let t = twd.task;
                let col = if t.status == "done" || t.status == "cancelled" {
                    "done".to_string()
                } else if t.status == "ready" {
                    "ready".to_string()
                } else if t.status == "backlog" {
                    if backlog {
                        "backlog".to_string()
                    } else {
                        continue;
                    }
                } else if let Some(a) = &t.assigned_to {
                    if columns.contains_key(a) {
                        a.clone()
                    } else {
                        "open".to_string()
                    }
                } else {
                    "open".to_string()
                };
                columns.get_mut(&col).unwrap().push(t);
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&columns)?);
            } else {
                for col in &order {
                    let list = &columns[col];
                    if (col == "done" || col == "ready") && list.is_empty() {
                        continue;
                    }
                    println!("\n  \x1b[1m{}\x1b[0m ({})", col.to_uppercase(), list.len());
                    for t in list {
                        print_task_row(backend, t).await?;
                    }
                }
                println!();
            }
        }

        TaskCmd::Block {
            task_id,
            depends_on,
        } => {
            // The backend returns `Conflict("dependency already exists")` for a
            // duplicate edge (the universal contract — see backend_tests). Absorb that
            // one as idempotent success ("already blocked"); other conflicts (self-dep,
            // cycle) stay errors.
            match backend.add_dep(task_id, depends_on, &me).await {
                Ok(()) => emit_ok(
                    json,
                    &format!("  Task #{task_id} now blocked by #{depends_on}"),
                )?,
                Err(BackendError::Conflict(msg)) if msg.contains("already exists") => emit_ok(
                    json,
                    &format!("  Task #{task_id} already blocked by #{depends_on}"),
                )?,
                Err(e) => return Err(e.into()),
            }
        }
        TaskCmd::Unblock {
            task_id,
            depends_on,
        } => {
            backend.remove_dep(task_id, depends_on, &me).await?;
            emit_ok(
                json,
                &format!("  Removed dependency: #{task_id} no longer blocked by #{depends_on}"),
            )?;
        }
        TaskCmd::Deps { id } => {
            let nodes = backend.deps_tree(id).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&nodes)?);
            } else {
                let t = backend
                    .get(id)
                    .await?
                    .ok_or_else(|| format!("task #{id} not found"))?;
                println!("\n  Dependencies for #{id}: {}", t.task.title);
                if nodes.is_empty() {
                    println!("  (none)");
                } else {
                    for n in nodes {
                        let indent = "  ".repeat(n.depth as usize);
                        let mark = if n.status == "done" {
                            "\x1b[32m✓\x1b[0m"
                        } else {
                            "\x1b[31m○\x1b[0m"
                        };
                        println!("  {indent}{mark} #{} {} ({})", n.id, n.title, n.status);
                    }
                }
                println!();
            }
        }
        TaskCmd::Delete { id } => {
            backend.delete(id).await?;
            emit_ok(json, &format!("  Deleted task #{id}"))?;
        }
        TaskCmd::Dispatch {
            id,
            file,
            dispatch_id,
            worktree,
            wait,
            until_claimed,
        } => {
            // The parser lets a task's number waive this, so it is said here.
            if dispatch_id.is_some() && file.is_none() {
                return Err("--id names a file dispatch: pass --file with it".into());
            }
            if file.is_some() && !fork_dispatch_workflow(roots) {
                return Err(
                    "a file dispatch needs the dispatch workflow, which is off in Settings".into(),
                );
            }
            if until_claimed && file.is_some() {
                return Err(
                    "--until-claimed is for a task: a file dispatch is never claimed".into(),
                );
            }
            // A file dispatch rides the lane as a delivery note made here.
            let note = match &file {
                Some(file) => {
                    Some(file_dispatch_note(backend, &me, file, dispatch_id.as_deref()).await?)
                }
                None => None,
            };
            let id = match (id, &note) {
                (_, Some(note)) => note.id,
                (Some(id), None) => id,
                (None, None) => return Err("name a task, or a file with --file".into()),
            };
            let sent = cmd_task_dispatch(
                roots,
                backend,
                local,
                config,
                &me,
                id,
                worktree.as_deref(),
                wait,
                until_claimed,
                json,
            )
            .await;
            // A note the dispatch never put on a lane would only sit on the board.
            if let (Err(_), Some(note)) = (&sent, &note) {
                let unplaced = backend
                    .get(note.id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|t| t.task.status == "open" && t.task.assigned_to.is_none());
                if unplaced {
                    let _ = backend.cancel(note.id, &me).await;
                }
            }
            sent?
        }
        TaskCmd::Watch {
            worktree,
            interval_ms,
        } => {
            cmd_task_watch(
                roots,
                backend,
                local,
                config,
                worktree.as_deref(),
                interval_ms,
                json,
            )
            .await?
        }
    }

    Ok(())
}

// ---- task dispatch / watch ----

/// The delivery note of a dispatch of `file`: a task that only points at the file as it
/// is committed. The project's own records stay the record of the work.
async fn file_dispatch_note(
    backend: &dyn TaskBackend,
    me: &str,
    file: &std::path::Path,
    dispatch_id: Option<&str>,
) -> Result<Task, Box<dyn Error>> {
    use keitora_tasks::dispatch::{file_dispatch_title, FILE_DISPATCH_TAG};
    let source = keitora_tasks::file_dispatch::source_of(file, dispatch_id)?;
    let description = format!("{} at {}", source.file, source.commit);
    let note = backend
        .create(
            me,
            &file_dispatch_title(&source),
            &description,
            "normal",
            &[FILE_DISPATCH_TAG.to_string()],
            None,
        )
        .await?;
    Ok(backend.set_source(note.id, me, &source).await?)
}

/// `keitora task dispatch`: write a dispatch request into the project's `tasks.db`
/// for the running app to execute through its own dispatch path (the CLI never types
/// into a pane itself, so it can't race the app's writer). The request is a
/// short-lived message, not a queue entry: the app assigns the task to the lane (the
/// lane is the queue) and sends it if the lane is free, or refuses it. `worktree:
/// None` asks the app to auto-pick from the dispatch pool. Checks what it can up front
/// (the project is registered with the app, the worktree name and pool, the task),
/// then optionally waits for the outcome.
#[allow(clippy::too_many_arguments)]
async fn cmd_task_dispatch(
    roots: &PathRoots,
    backend: &dyn TaskBackend,
    local: &LocalStore,
    config: &Config,
    me: &str,
    id: i64,
    worktree: Option<&str>,
    wait: u64,
    until_claimed: bool,
    json: bool,
) -> Result<(), Box<dyn Error>> {
    if until_claimed && wait == 0 {
        return Err("--until-claimed needs --wait <secs> to bound how long it waits".into());
    }
    require_registered(roots, config)?;
    let workflow = fork_dispatch_workflow(roots);
    if let Some(worktree) = worktree {
        if !config.worktrees.is_empty() && !config.worktrees.iter().any(|w| w == worktree) {
            return Err(format!(
                "unknown worktree \"{worktree}\" — must be one of: {}",
                config.worktrees.join(", ")
            )
            .into());
        }
        if workflow && !config.project_config().in_dispatch_pool(worktree) {
            return Err(keitora_tasks::dispatch::pool_refusal(worktree).into());
        }
    } else if !workflow {
        return Err(AUTO_PICK_OFF.into());
    } else if config.project_config().dispatch_pool().is_empty() {
        return Err(
            "no worktree is in the dispatch pool; add one in the app's worktree menu \
             (or pass --worktree)"
                .into(),
        );
    }
    let twd = backend
        .get(id)
        .await?
        .ok_or_else(|| format!("task #{id} not found"))?;
    // Task-side checks; an auto-pick judges them against no particular lane.
    let target = worktree.unwrap_or("");
    let check = if worktree.is_none() && twd.task.status == "open" {
        // An auto-pick of a card pending on a pool lane retries it there.
        twd.task.assigned_to.clone().unwrap_or_default()
    } else {
        target.to_string()
    };
    if let Some(reason) = keitora_tasks::dispatch::task_refusal(&twd, &check) {
        return Err(reason.into());
    }

    let mut req = local.dispatch_request_add(id, target, me)?;
    let mut diagnosis: Option<dispatch_wait::TimeoutDiag> = None;
    // One budget for the whole wait: the app's outcome, then (with --until-claimed)
    // the agent's claim.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
    if wait > 0 {
        while !req.is_resolved() && std::time::Instant::now() < deadline {
            std::thread::sleep(dispatch_wait::REQUEST_POLL);
            req = local
                .dispatch_request_get(req.id)?
                .ok_or_else(|| format!("dispatch request {} vanished", req.id))?;
        }
        // Withdraw a request nobody picked up, so it can't fire later unexpectedly,
        // saying why nobody did.
        if req.status == "pending" {
            let project = config.project_config().project.name.clone();
            let what = format!(
                "dispatch of #{id} to @{} (request {})",
                worktree.unwrap_or("(auto-pick)"),
                req.id
            );
            let d = dispatch_wait::diagnose_dispatch_timeout(
                &dispatch_wait::presence_at(
                    Some(&roots.status_db()),
                    &project,
                    keitora_tasks::now_ms(),
                ),
                &project,
                &what,
            );
            if local.dispatch_request_cancel(req.id, &d.cancel_reason(wait))? {
                req = local.dispatch_request_get(req.id)?.unwrap_or(req);
                diagnosis = Some(d);
            }
        }
    }

    // `applied` means the task is on the lane: sent, or pending there until the lane
    // frees up. --until-claimed waits on until the agent in that worktree has taken it.
    let worktree = req.worktree.clone();
    let sent = req.status == "applied"
        && backend
            .dispatched_reservations()
            .await?
            .iter()
            .any(|r| r.task_id == id && r.worktree == worktree);
    let mut claim = None;
    if until_claimed && req.status == "applied" {
        let mut progress = ClaimProgress::Waiting;
        loop {
            if let Some(twd) = backend.get(id).await? {
                progress = claim_progress(&twd.task, &worktree);
            }
            if progress != ClaimProgress::Waiting || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(dispatch_wait::REQUEST_POLL);
        }
        claim = Some(progress);
    }

    let shown = if worktree.is_empty() {
        "(auto)".to_string()
    } else {
        worktree.clone()
    };
    if json {
        let mut v = serde_json::to_value(&req)?;
        if let Some(obj) = v.as_object_mut() {
            if req.status == "applied" {
                obj.insert("sent".into(), json!(sent));
            }
            if let Some(p) = &claim {
                obj.insert("claimed".into(), json!(*p == ClaimProgress::Claimed));
            }
        }
        if let (Some(d), Some(obj)) = (&diagnosis, v.as_object_mut()) {
            obj.insert("diagnosis".into(), d.json());
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("{}", dispatch_request_message(&req, wait > 0, sent));
        if claim == Some(ClaimProgress::Claimed) {
            println!("  Claimed by @{worktree}");
        }
    }
    match req.status.as_str() {
        "refused" => Err(format!("dispatch of #{id} to @{shown} refused: {}", req.reason).into()),
        "running" => {
            Err(format!("dispatch of #{id} to @{shown} still running after {wait}s").into())
        }
        _ => match claim {
            Some(ClaimProgress::Waiting) => Err(format!(
                "dispatch of #{id} to @{shown} applied, but not claimed within {wait}s"
            )
            .into()),
            Some(ClaimProgress::Lost(why)) => {
                Err(format!("dispatch of #{id} to @{shown} applied, but {why}").into())
            }
            _ => Ok(()),
        },
    }
}

/// Where a dispatched task stands, for `--until-claimed`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ClaimProgress {
    /// Still reserved to the worktree, not yet claimed.
    Waiting,
    /// The worktree's agent claimed it (it is active there, or already in review or
    /// done there).
    Claimed,
    /// It went somewhere else; waiting longer won't make it claimed here.
    Lost(String),
}

/// Pure: classify `task` after a dispatch onto `worktree`.
fn claim_progress(task: &Task, worktree: &str) -> ClaimProgress {
    let here = task.assigned_to.as_deref() == Some(worktree);
    match (task.status.as_str(), here) {
        ("active" | "review" | "done", true) => ClaimProgress::Claimed,
        ("open", true) => ClaimProgress::Waiting,
        ("active", false) => ClaimProgress::Lost(format!(
            "it was claimed by @{}",
            task.assigned_to.as_deref().unwrap_or("someone else")
        )),
        ("open", false) => ClaimProgress::Lost("it was released".to_string()),
        (status, _) => ClaimProgress::Lost(format!("it is now {status}")),
    }
}

/// The fields `task review` records with the hand-off: the PR, when given, and the
/// current git branch when the task has none yet (a detached HEAD has no branch).
fn review_update(
    task_branch: Option<&str>,
    head_branch: Option<&str>,
    pr: Option<String>,
) -> TaskUpdate {
    let branch = match (task_branch, head_branch) {
        (None, Some(b)) if !b.is_empty() => Some(b.to_string()),
        _ => None,
    };
    TaskUpdate {
        branch,
        pr_url: pr.filter(|p| !p.trim().is_empty()),
        ..TaskUpdate::default()
    }
}

/// The branch checked out in the current directory, or `None` (detached, or not a repo).
fn current_branch() -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// Whether the fork's dispatch workflow is on (`[fork] dispatch_workflow` in the user
/// registry; on when unset or unreadable). Off, the CLI behaves as upstream's:
/// `task dispatch` needs `--worktree` and ignores the pool.
fn fork_dispatch_workflow(roots: &PathRoots) -> bool {
    UserConfig::load_from(&roots.registry_path())
        .map(|u| u.fork.dispatch_workflow())
        .unwrap_or(true)
}

/// Why `task dispatch` without `--worktree` is refused while the fork's dispatch
/// workflow is off.
const AUTO_PICK_OFF: &str = "pass --worktree: picking one for you is part of the fork's \
     dispatch workflow, which is off (`[fork] dispatch_workflow = false`)";

/// The error for a `task dispatch` from a project the app hasn't registered.
fn unregistered_message(root: &std::path::Path) -> String {
    format!(
        "the project at {} isn't registered with Keitora, so the app would never pick up \
         the request — add it in the app first (or run from a registered project)",
        root.display()
    )
}

/// The human-readable line for a dispatch request's current state. `waited` is
/// whether the caller waited for the outcome (a bare `pending` is expected otherwise);
/// `sent` is whether an applied request's prompt reached the session (else the task
/// is pending on the lane, and the reason says why).
fn dispatch_request_message(req: &DispatchRequest, waited: bool, sent: bool) -> String {
    let id = req.task_id;
    let wt = if req.worktree.is_empty() {
        "(auto-pick)"
    } else {
        &req.worktree
    };
    let suffix = if req.reason.is_empty() {
        String::new()
    } else {
        format!(" ({})", req.reason)
    };
    match req.status.as_str() {
        "applied" if sent => format!("  Dispatched #{id} to @{wt}{suffix}"),
        "applied" => format!("  Assigned #{id} to @{wt}{suffix}"),
        "refused" => format!("  Refused #{id} → @{wt}{suffix}"),
        "pending" if !waited => format!(
            "  Requested dispatch of #{id} to @{wt} (request {}); the running Keitora app applies it",
            req.id
        ),
        other => format!("  Request {} for #{id} → @{wt} is {other}{suffix}", req.id),
    }
}

/// What `task watch` has already reported, so each poll emits only what changed.
#[derive(Debug, Default)]
struct WatchState {
    /// Per worktree: the last reported `(state, current_task_id)`. Heartbeat-only
    /// re-upserts don't change it, so they aren't reported.
    sessions: std::collections::HashMap<String, (String, Option<i64>)>,
    /// Highest dispatch-log id already reported (or present when the watch started).
    last_log_id: i64,
    /// Per request id: the last reported status.
    requests: std::collections::HashMap<i64, String>,
}

impl WatchState {
    /// Start from the current dispatch log and requests without reporting them, so a
    /// watch streams what happens from now on. Sessions are left empty: the first
    /// poll reports every session's current state as a baseline.
    fn seeded(log: &[DispatchLogEntry], requests: &[DispatchRequest]) -> Self {
        WatchState {
            sessions: Default::default(),
            last_log_id: log.iter().map(|e| e.id).max().unwrap_or(0),
            requests: requests.iter().map(|r| (r.id, r.status.clone())).collect(),
        }
    }

    /// One poll: the events (JSON objects tagged with `"event"`) for every change
    /// since the last poll, oldest first within each kind, limited to `worktree` when
    /// given. Sessions come first, then dispatch-log entries, then requests.
    fn step(
        &mut self,
        sessions: &[WorktreeSession],
        log: &[DispatchLogEntry],
        requests: &[DispatchRequest],
        worktree: Option<&str>,
    ) -> Vec<serde_json::Value> {
        let wanted = |w: &str| worktree.is_none_or(|f| f == w);
        let mut out = Vec::new();
        for s in sessions.iter().filter(|s| wanted(&s.worktree)) {
            let now = (s.state.clone(), s.current_task_id);
            if self.sessions.get(&s.worktree) != Some(&now) {
                self.sessions.insert(s.worktree.clone(), now);
                out.push(tagged("session", serde_json::to_value(s)));
            }
        }
        let mut fresh: Vec<&DispatchLogEntry> =
            log.iter().filter(|e| e.id > self.last_log_id).collect();
        fresh.sort_by_key(|e| e.id);
        for e in fresh {
            self.last_log_id = self.last_log_id.max(e.id);
            if wanted(&e.worktree) {
                out.push(tagged("dispatch", serde_json::to_value(e)));
            }
        }
        let mut reqs: Vec<&DispatchRequest> = requests.iter().collect();
        reqs.sort_by_key(|r| r.id);
        for r in reqs {
            if self.requests.get(&r.id) != Some(&r.status) {
                self.requests.insert(r.id, r.status.clone());
                if wanted(&r.worktree) {
                    out.push(tagged("request", serde_json::to_value(r)));
                }
            }
        }
        out
    }
}

/// `value` (a serialized row) with an `"event": kind` field added.
fn tagged(kind: &str, value: serde_json::Result<serde_json::Value>) -> serde_json::Value {
    let mut v = value.unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("event".into(), json!(kind));
    }
    v
}

/// The human-readable line for one `task watch` event.
fn watch_line(ev: &serde_json::Value) -> String {
    let s = |k: &str| ev.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let n = |k: &str| ev.get(k).and_then(|v| v.as_i64());
    let line = match s("event").as_str() {
        "session" => {
            let task = n("current_task_id")
                .map(|t| format!("  (task #{t})"))
                .unwrap_or_default();
            format!("  @{}  {}{task}", s("worktree"), s("state"))
        }
        "dispatch" => format!(
            "  #{} → @{}  {}  {}",
            n("task_id").unwrap_or(0),
            s("worktree"),
            s("decision"),
            s("rationale")
        ),
        "request" => format!(
            "  request {}: #{} → @{}  {}  {}",
            n("id").unwrap_or(0),
            n("task_id").unwrap_or(0),
            s("worktree"),
            s("status"),
            s("reason")
        ),
        _ => ev.to_string(),
    };
    line.trim_end().to_string()
}

/// The sessions `task watch` reports, scoped to `worktrees` (all when empty) as the
/// app does: the engine's views of `project` overlaid on the hook rows while
/// `status` is fresh, else the hook rows. The status file is reopened every poll.
fn watch_sessions(
    local: &LocalStore,
    worktrees: &[String],
    project: &str,
    status: &std::path::Path,
    now_ms: i64,
) -> keitora_tasks::Result<Vec<WorktreeSession>> {
    let views = keitora_tasks::StatusReader::open(status)
        .ok()
        .flatten()
        .and_then(|r| r.fresh_sessions(project, now_ms));
    let rows = local.sessions_list()?;
    let Some(views) = views else {
        // Hook rows as written, without the stale mark the overlay would add.
        return Ok(rows
            .into_iter()
            .filter(|s| worktrees.is_empty() || worktrees.contains(&s.worktree))
            .collect());
    };
    Ok(keitora_tasks::overlay_sessions(
        rows,
        Some(&views),
        worktrees,
    ))
}

/// How many recent dispatch-log entries / requests each `task watch` poll reads.
const WATCH_WINDOW: i64 = 100;

/// `keitora task watch`: poll the project's `tasks.db` and print each change in
/// `worktree_sessions`, the dispatch log and the dispatch requests, one line each
/// (JSON lines with `--json`), until interrupted or stdout closes. Session states are
/// the app's engine view while it is fresh, else what the hooks last wrote.
async fn cmd_task_watch(
    roots: &PathRoots,
    backend: &dyn TaskBackend,
    local: &LocalStore,
    config: &Config,
    worktree: Option<&str>,
    interval_ms: u64,
    json: bool,
) -> Result<(), Box<dyn Error>> {
    use std::io::Write;

    let interval = std::time::Duration::from_millis(interval_ms.max(50));
    let mut state = WatchState::seeded(
        &backend.dispatch_log_list(WATCH_WINDOW).await?,
        &local.dispatch_requests_list(WATCH_WINDOW)?,
    );
    loop {
        let sessions = watch_sessions(
            local,
            &config.worktrees,
            &config.project_config().project.name,
            &roots.status_db(),
            keitora_tasks::now_ms(),
        )?;
        let events = state.step(
            &sessions,
            &backend.dispatch_log_list(WATCH_WINDOW).await?,
            &local.dispatch_requests_list(WATCH_WINDOW)?,
            worktree,
        );
        let mut out = std::io::stdout().lock();
        for ev in &events {
            let line = if json { ev.to_string() } else { watch_line(ev) };
            // A closed pipe (e.g. `| head`) ends the watch cleanly.
            if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                return Ok(());
            }
        }
        drop(out);
        std::thread::sleep(interval);
    }
}

// ---- config subcommand dispatch ----

fn run_config(roots: &PathRoots, sub: &ConfigCmd, json: bool) -> Result<(), Box<dyn Error>> {
    match sub {
        ConfigCmd::Init => cmd_config_init(roots, json),
        ConfigCmd::Migrate => cmd_config_migrate(roots, json),
        ConfigCmd::Projects => cmd_config_projects(roots, json),
        ConfigCmd::Use { name } => cmd_config_use(roots, name, json),
        ConfigCmd::AgentCommand(args) => {
            let cwd = std::env::current_dir()?;
            let (v, text) = agent_cmd::run(roots, args, &cwd)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("{text}");
            }
            Ok(())
        }
        ConfigCmd::AgentFolder(args) => {
            let cwd = std::env::current_dir()?;
            let (v, text) = agent_cmd::run_folder(roots, args, &cwd)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("{text}");
            }
            Ok(())
        }
        ConfigCmd::ResumeText(args) => {
            let cwd = std::env::current_dir()?;
            let (v, text) = agent_cmd::run_resume_text(roots, args, &cwd)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("{text}");
            }
            Ok(())
        }
    }
}

fn cmd_config_init(roots: &PathRoots, json: bool) -> Result<(), Box<dyn Error>> {
    // 1. Locate project root via git toplevel.
    let project_root = keitora_tasks::git_toplevel().ok_or("not inside a git repository")?;

    // 2. Candidate keitora.toml path.
    let toml_path = project_root.join("keitora.toml");

    // 3. Error if it already exists.
    if toml_path.exists() {
        return Err(format!(
            "keitora.toml already exists at {} \
             — run `keitora config migrate` if you have a legacy task-config.json",
            toml_path.display()
        )
        .into());
    }

    // 4–5. Scaffold via the shared helper so the CLI and the app's onboarding
    //      produce identical configs (correct retention defaults + shared DB
    //      path under <name>-worktrees/shared/, not a divergent flat tasks.db).
    let pc = ProjectConfig::scaffold(&project_root);
    let name = pc.project.name.clone();
    // 6–9. Register first (refusing a name another registered folder already has: two
    //      projects with one name would share sessions, a task DB and a worktrees
    //      folder), set active if none is, and only then write the file, so a refusal
    //      leaves nothing behind. A worktree of a registered project is refused: its
    //      project is where `config init` belongs.
    let registry = roots.registry_path();
    let here = std::fs::canonicalize(&project_root).unwrap_or_else(|_| project_root.clone());
    let (name, set_active) = keitora_tasks::register_checked(
        &registry,
        &name,
        &project_root,
        false,
        roots,
        |user_cfg, key| {
            let root = &user_cfg.projects[key].path;
            if std::fs::canonicalize(root).unwrap_or_else(|_| root.clone()) != here {
                return Err(format!(
                    "This folder is a worktree of '{key}' ({}); run `keitora config init`                      there instead.",
                    root.display()
                ));
            }
            let set_active = user_cfg.active.is_none();
            if set_active {
                user_cfg.set_active(key);
            }
            Ok((key.to_string(), set_active))
        },
    )?;
    pc.write_initial().map_err(|e| e.to_string())?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "path": toml_path.to_string_lossy(),
                "name": name,
                "set_active": set_active,
            }))?
        );
    } else {
        println!("  Initialized keitora.toml at {}", toml_path.display());
        println!("  Registered project \"{name}\" in user config");
        if set_active {
            println!("  Active project set to \"{name}\"");
        }
    }

    Ok(())
}

fn cmd_config_migrate(roots: &PathRoots, json: bool) -> Result<(), Box<dyn Error>> {
    // 1. Locate legacy task-config.json.
    let shared_dir = std::env::var_os("KEITORA_SHARED_DIR").map(std::path::PathBuf::from);
    let legacy_path =
        find_legacy_config(shared_dir.as_deref()).ok_or("no task-config.json found")?;
    if !legacy_path.exists() {
        return Err("no task-config.json found".into());
    }

    // 2. Migrate (idempotent). `wrote` is the accurate signal — true when a new
    //    keitora.toml was written, false on the idempotent no-op — so we don't have
    //    to infer it from registry state (which misfires on name collisions or a
    //    stale registry after a manual delete).
    let (pc, wrote) = migrate_legacy(&roots.registry_path(), &legacy_path, roots)
        .map_err(|e| format!("migration failed: {e}"))?;
    let toml_path = pc.root.join("keitora.toml");
    let already_existed = !wrote;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "path": toml_path.to_string_lossy(),
                "already_existed": already_existed,
            }))?
        );
    } else if already_existed {
        println!(
            "  keitora.toml already exists at {} — nothing to do",
            toml_path.display()
        );
    } else {
        println!("  Migrated task-config.json → {}", toml_path.display());
    }

    Ok(())
}

fn cmd_config_projects(roots: &PathRoots, json: bool) -> Result<(), Box<dyn Error>> {
    let user_cfg = UserConfig::load_from(&roots.registry_path()).map_err(|e| e.to_string())?;

    if json {
        let projects: serde_json::Map<String, serde_json::Value> = user_cfg
            .projects
            .iter()
            .map(|(k, v)| (k.clone(), json!({ "path": v.path.to_string_lossy() })))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "active": user_cfg.active,
                "projects": projects,
            }))?
        );
    } else if user_cfg.projects.is_empty() {
        println!("  No projects registered. Run `keitora config init` to register this project.");
    } else {
        for (name, pref) in &user_cfg.projects {
            let is_active = user_cfg.active.as_deref() == Some(name.as_str());
            let marker = if is_active { "*" } else { " " };
            // Path column tab-aligned 16 chars from start of name.
            println!("  {marker} {name:<16}{}", pref.path.display());
        }
    }

    Ok(())
}

fn cmd_config_use(roots: &PathRoots, name: &str, json: bool) -> Result<(), Box<dyn Error>> {
    let registry = roots.registry_path();
    UserConfig::try_update_at(&registry, |user_cfg| {
        if !user_cfg.projects.contains_key(name) {
            return Err(format!(
                "unknown project \"{name}\" — run `keitora config projects` to see registered names"
            ));
        }
        user_cfg.set_active(name);
        Ok(())
    })
    .map_err(|e| e.to_string())??;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": true, "active": name }))?
        );
    } else {
        println!("  Active project set to \"{name}\"");
    }

    Ok(())
}

fn emit_ok(json: bool, msg: &str) -> Result<(), Box<dyn Error>> {
    if json {
        println!("{}", serde_json::to_string(&json!({ "ok": true }))?);
    } else {
        println!("{msg}");
    }
    Ok(())
}

fn emit_task_msg(json: bool, task: &Task, msg: &str) -> Result<(), Box<dyn Error>> {
    if json {
        println!("{}", serde_json::to_string_pretty(task)?);
    } else {
        println!("{msg}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tags_trims_and_drops_empties_and_repeats() {
        assert_eq!(parse_tags(" ui, backend,,ui ,"), vec!["ui", "backend"]);
        assert!(parse_tags("").is_empty());
        assert!(parse_tags(" , ").is_empty());
    }

    // The `config` subcommand wiring is the new surface in this binary; the
    // heavy logic (scaffold defaults, migration) lives in (and is tested by)
    // `keitora-tasks`. Guard the clap parsing so the subcommands can't silently
    // change shape.
    #[test]
    fn session_parses_stdin_flags() {
        match Cli::try_parse_from([
            "keitora",
            "session",
            "idle",
            "--stdin-payload",
            "--if-fully-idle",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Session {
                state,
                stdin_payload,
                if_fully_idle,
                ..
            } => {
                assert_eq!(state, "idle");
                assert!(stdin_payload && if_fully_idle);
            }
            _ => panic!("expected `session`"),
        }
        match Cli::try_parse_from(["keitora", "session", "busy", "--stdin-payload"])
            .unwrap()
            .cmd
        {
            Cmd::Session {
                stdin_payload,
                if_fully_idle,
                ..
            } => assert!(stdin_payload && !if_fully_idle),
            _ => panic!("expected `session`"),
        }
        assert!(
            Cli::try_parse_from(["keitora", "session", "idle", "--if-fully-idle"]).is_err(),
            "--if-fully-idle requires --stdin-payload"
        );
    }

    #[test]
    fn parses_config_resume_text() {
        let cli = Cli::try_parse_from([
            "keitora",
            "config",
            "resume-text",
            "--worktree",
            "alpha",
            "/workflow resume",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::Config(ConfigCmd::ResumeText(a)) => {
                assert_eq!(a.worktree.as_deref(), Some("alpha"));
                assert_eq!(a.text.as_deref(), Some("/workflow resume"));
            }
            _ => panic!("not the resume-text command"),
        }
        assert!(Cli::try_parse_from(["keitora", "config", "resume-text", "--clear", "x"]).is_err());
    }

    #[test]
    fn parses_config_agent_folder() {
        let cli = Cli::try_parse_from([
            "keitora",
            "config",
            "agent-folder",
            "--project",
            "proj",
            "docs/notes",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::Config(ConfigCmd::AgentFolder(a)) => {
                assert_eq!(a.project.as_deref(), Some("proj"));
                assert_eq!(a.folder.as_deref(), Some("docs/notes"));
                assert!(!a.clear);
            }
            _ => panic!("not the agent-folder command"),
        }
        assert!(
            Cli::try_parse_from(["keitora", "config", "agent-folder", "--clear", "docs"]).is_err()
        );
    }

    #[test]
    fn parses_config_agent_command_with_the_command_after_dashes() {
        let cli = Cli::try_parse_from([
            "keitora",
            "config",
            "agent-command",
            "--project",
            "D:/repos/proj",
            "--next",
            "--",
            "claude",
            "--channels",
            "plugin:discord@claude-plugins-official",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::Config(ConfigCmd::AgentCommand(a)) => {
                assert_eq!(a.project.as_deref(), Some("D:/repos/proj"));
                assert!(a.next && !a.clear);
                assert_eq!(
                    a.command,
                    [
                        "claude",
                        "--channels",
                        "plugin:discord@claude-plugins-official"
                    ]
                );
            }
            _ => panic!("expected `config agent-command`"),
        }
        assert!(Cli::try_parse_from([
            "keitora",
            "config",
            "agent-command",
            "--clear",
            "--",
            "claude"
        ])
        .is_err());
    }

    #[test]
    fn parses_config_subcommands() {
        match Cli::try_parse_from(["keitora", "config", "use", "myproj"])
            .unwrap()
            .cmd
        {
            Cmd::Config(ConfigCmd::Use { name }) => assert_eq!(name, "myproj"),
            _ => panic!("expected `config use`"),
        }
        assert!(matches!(
            Cli::try_parse_from(["keitora", "config", "init"])
                .unwrap()
                .cmd,
            Cmd::Config(ConfigCmd::Init)
        ));
        assert!(matches!(
            Cli::try_parse_from(["keitora", "config", "migrate"])
                .unwrap()
                .cmd,
            Cmd::Config(ConfigCmd::Migrate)
        ));
        assert!(matches!(
            Cli::try_parse_from(["keitora", "config", "projects"])
                .unwrap()
                .cmd,
            Cmd::Config(ConfigCmd::Projects)
        ));
        // `config use` requires a project name.
        assert!(Cli::try_parse_from(["keitora", "config", "use"]).is_err());
    }

    // Task verbs now live under the `task` subcommand; `session` and `config`
    // are siblings, not task verbs.
    #[test]
    fn parses_task_and_sibling_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "list"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::List { .. })
        ));
        match Cli::try_parse_from(["keitora", "task", "claim", "7"])
            .unwrap()
            .cmd
        {
            Cmd::Task(TaskCmd::Claim { id }) => assert_eq!(id, 7),
            _ => panic!("expected `task claim`"),
        }
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "review", "7"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::Review { id: 7, pr: None })
        ));
        match Cli::try_parse_from([
            "keitora",
            "task",
            "review",
            "7",
            "--pr",
            "https://example.com/pr/1",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Task(TaskCmd::Review { id, pr }) => {
                assert_eq!(id, 7);
                assert_eq!(pr.as_deref(), Some("https://example.com/pr/1"));
            }
            _ => panic!("expected `task review --pr`"),
        }
        match Cli::try_parse_from([
            "keitora",
            "task",
            "update",
            "7",
            "--pr",
            "https://example.com/pr/2",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Task(TaskCmd::Update { pr, .. }) => {
                assert_eq!(pr.as_deref(), Some("https://example.com/pr/2"));
            }
            _ => panic!("expected `task update --pr`"),
        }
        // `--url` is left free for other links a task may carry later.
        assert!(Cli::try_parse_from(["keitora", "task", "update", "7", "--url", "x"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "done", "7"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::Done {
                id: 7,
                force: false
            })
        ));
        // An older prompt's `--force` is still taken, and changes nothing.
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "done", "7", "--force"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::Done { id: 7, force: true })
        ));
        match Cli::try_parse_from(["keitora", "session", "idle"])
            .unwrap()
            .cmd
        {
            Cmd::Session {
                state,
                stdin_payload,
                if_fully_idle,
                ..
            } => {
                assert_eq!(state, "idle");
                assert!(!stdin_payload && !if_fully_idle);
            }
            _ => panic!("expected `session`"),
        }
        // `--json` is global: valid before or after the subcommand path.
        assert!(Cli::try_parse_from(["keitora", "--json", "task", "list"]).is_ok());
        assert!(Cli::try_parse_from(["keitora", "task", "list", "--json"]).is_ok());
        // Old flat form must NOT parse anymore (clean break — no `task` alias).
        assert!(Cli::try_parse_from(["keitora", "list"]).is_err());
    }

    fn temp_local() -> (tempfile::TempDir, LocalStore) {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::open(dir.path().join("tasks.db").to_str().unwrap()).unwrap();
        (dir, local)
    }

    fn capture(stdin: bool, payload_session: bool) -> SessionCapture {
        SessionCapture {
            stdin,
            payload_session,
            ..SessionCapture::default()
        }
    }

    #[test]
    fn each_hook_form_reports_its_state() {
        use program_status::{Kind, State};
        let failed = SessionCapture {
            failed: true,
            ..capture(false, false)
        };
        let agy_stop = SessionCapture {
            turn_end: true,
            ..capture(false, false)
        };
        for (name, state, cap, want) in [
            ("session start", "idle", capture(false, true), State::Idle),
            ("bare idle", "idle", capture(false, false), State::Idle),
            ("stop", "idle", capture(true, false), State::Done),
            ("fully idle stop", "idle", agy_stop, State::Done),
            ("failed stop", "idle", failed, State::Error),
            ("prompt", "busy", capture(false, true), State::Working),
            (
                "permission prompt",
                "waiting",
                capture(false, true),
                State::Blocked(Some(Kind::Permission)),
            ),
            (
                "bare waiting",
                "waiting",
                capture(false, false),
                State::Blocked(None),
            ),
            ("session end", "offline", capture(false, true), State::Clear),
        ] {
            assert_eq!(reported_state(state, &cap), Some(want), "{name}");
        }
    }

    #[test]
    fn a_turn_ends_on_a_stop_a_failure_or_a_fully_idle_payload() {
        let cap = |stdin, failed, turn_end| SessionCapture {
            stdin,
            failed,
            turn_end,
            payload_session: false,
        };
        assert!(!cap(false, false, false).ends_turn("idle"));
        assert!(cap(true, false, false).ends_turn("idle"));
        assert!(cap(false, true, false).ends_turn("idle"));
        assert!(cap(false, false, true).ends_turn("idle"));
        // A fully idle payload ends a turn only for `idle`.
        assert!(!cap(false, false, true).ends_turn("busy"));
        // Stdin is read for a Stop that did not fail, else for `--payload-session`.
        assert!(cap(true, false, false).reads_stdin());
        assert!(!cap(true, true, false).reads_stdin());
        assert!(!cap(false, true, false).reads_stdin());
        assert!(!cap(false, false, true).reads_stdin());
        assert!(capture(false, true).reads_stdin());
        let failed_with_session = SessionCapture {
            failed: true,
            ..capture(false, true)
        };
        assert!(failed_with_session.reads_stdin());
    }

    #[test]
    fn payload_session_flag_prints_nothing() {
        let (_dir, local) = temp_local();
        let payload = || br#"{"session_id":"s-1","cwd":"/Users/me/proj"}"#.to_vec();
        let quiet =
            record_session(&local, "alpha", "busy", &capture(false, true), payload).unwrap();
        assert!(quiet, "a --payload-session hook prints nothing");
        assert_eq!(local.session_ids().unwrap()["alpha"], "s-1");
        assert_eq!(
            local.session_state_get("alpha").unwrap().as_deref(),
            Some("busy")
        );
        // A payload without an id still records the state, quietly, with no id.
        let quiet = record_session(&local, "alpha", "idle", &capture(false, true), || {
            b"{}".to_vec()
        })
        .unwrap();
        assert!(quiet);
        assert!(local.session_ids().unwrap().is_empty());
        // The plain form reads nothing and prints its confirmation.
        let quiet = record_session(&local, "alpha", "busy", &capture(false, false), || {
            panic!("stdin must not be read")
        })
        .unwrap();
        assert!(!quiet);
    }

    #[test]
    fn a_stop_records_idle_and_the_payloads_session_from_one_read() {
        let (_dir, local) = temp_local();
        let reads = std::cell::Cell::new(0);
        let payload = || {
            reads.set(reads.get() + 1);
            br#"{"session_id":"s-7","last_assistant_message":"done"}"#.to_vec()
        };
        // `--stdin --payload-session` (both given) still reads stdin once.
        let quiet = record_session(&local, "alpha", "idle", &capture(true, true), payload).unwrap();
        assert!(quiet);
        assert_eq!(reads.get(), 1);
        assert_eq!(local.session_ids().unwrap()["alpha"], "s-7");
        assert_eq!(
            local.session_state_get("alpha").unwrap().as_deref(),
            Some("idle")
        );
    }

    /// A reader that yields `first` and then blocks until dropped.
    struct Stalls {
        first: Option<Vec<u8>>,
        hold: std::sync::mpsc::Receiver<()>,
    }

    impl std::io::Read for Stalls {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(first) = self.first.take() {
                buf[..first.len()].copy_from_slice(&first);
                return Ok(first.len());
            }
            let _ = self.hold.recv();
            Ok(0)
        }
    }

    /// What `--stdin` reads for `raw` through the real bounded reader: an oversize
    /// payload is cut at the cap; a stalled one is cut at the timeout.
    fn bounded(raw: Vec<u8>) -> Vec<u8> {
        bounded_read::read_bounded(
            std::io::Cursor::new(raw),
            SESSION_STDIN_CAP,
            SESSION_STDIN_TIMEOUT,
            false,
        )
    }

    fn stalled(first: &[u8]) -> Vec<u8> {
        let (_tx, hold) = std::sync::mpsc::channel();
        let r = Stalls {
            first: Some(first.to_vec()),
            hold,
        };
        let out = bounded_read::read_bounded(
            r,
            SESSION_STDIN_CAP,
            std::time::Duration::from_millis(50),
            false,
        );
        drop(_tx);
        out
    }

    #[test]
    fn a_stop_records_idle_quietly_for_every_payload_shape() {
        let big = json!({ "session_id": "s-1", "pad": "x".repeat(SESSION_STDIN_CAP as usize * 2) });
        let shapes: Vec<(&str, Vec<u8>, Option<&str>)> = vec![
            (
                "full payload",
                br#"{"session_id":"s-1","turn_id":"t-1","hook_event_name":"Stop"}"#.to_vec(),
                Some("s-1"),
            ),
            ("no session id", br#"{"turn_id":"t-1"}"#.to_vec(), None),
            ("JSON null", b"null".to_vec(), None),
            ("JSON array", b"[1,2]".to_vec(), None),
            ("garbage bytes", b"\x00\x01not json".to_vec(), None),
            ("empty stdin", Vec::new(), None),
            (
                "oversize payload",
                bounded(big.to_string().into_bytes()),
                None,
            ),
            (
                "read timeout",
                stalled(br#"{"session_id":"s-1","pad":"cut"#),
                None,
            ),
        ];
        for (name, raw, session) in shapes {
            let (_dir, local) = temp_local();
            local.session_upsert("alpha", "busy", None, None).unwrap();
            let quiet = record_session(&local, "alpha", "idle", &capture(true, false), move || raw)
                .unwrap();
            assert!(quiet, "{name}: prints nothing");
            assert_eq!(
                local.session_state_get("alpha").unwrap().as_deref(),
                Some("idle"),
                "{name}"
            );
            assert_eq!(
                local
                    .session_ids()
                    .unwrap()
                    .get("alpha")
                    .map(String::as_str),
                session,
                "{name}"
            );
        }
    }

    #[test]
    fn a_failed_stop_records_idle_quietly_without_reading_stdin() {
        let (_dir, local) = temp_local();
        let cap = SessionCapture {
            failed: true,
            ..capture(false, false)
        };
        let quiet =
            record_session(&local, "alpha", "idle", &cap, || panic!("no stdin read")).unwrap();
        assert!(quiet);
        assert_eq!(
            local.session_state_get("alpha").unwrap().as_deref(),
            Some("idle")
        );
        // `--stdin --failed` reads none either.
        let both = SessionCapture {
            failed: true,
            ..capture(true, false)
        };
        assert!(
            record_session(&local, "alpha", "idle", &both, || panic!("no stdin read")).unwrap()
        );
    }

    #[test]
    fn a_fully_idle_payload_hook_is_quiet_for_idle_only() {
        let (_dir, local) = temp_local();
        let cap = SessionCapture {
            turn_end: true,
            ..capture(false, false)
        };
        let no_read = || -> Vec<u8> { panic!("its payload was already read") };
        assert!(record_session(&local, "alpha", "idle", &cap, no_read).unwrap());
        assert!(!record_session(&local, "alpha", "busy", &cap, no_read).unwrap());
        assert!(local.session_ids().unwrap().is_empty());
    }

    /// What a hook call leaves in the store, heartbeat aside.
    fn hook_rows(local: &LocalStore) -> (Option<String>, Option<String>) {
        (
            local.session_state_get("alpha").unwrap(),
            local.session_ids().unwrap().get("alpha").cloned(),
        )
    }

    #[test]
    fn record_session_equals_recording_the_same_event() {
        let stop = br#"{"last_assistant_message":"done","session_id":"s-1","turn_id":"t-1"}"#;
        let failed = SessionCapture {
            failed: true,
            ..capture(false, false)
        };
        let cases: Vec<(&str, &str, SessionCapture, &[u8], HookEvent<'static>)> = vec![
            (
                "--stdin",
                "idle",
                capture(true, false),
                stop,
                HookEvent {
                    state: "idle",
                    session_id: Some("s-1"),
                },
            ),
            (
                "--failed",
                "idle",
                failed,
                b"",
                HookEvent {
                    state: "idle",
                    session_id: None,
                },
            ),
            (
                "--payload-session",
                "busy",
                capture(false, true),
                br#"{"session_id":"s-2"}"#,
                HookEvent {
                    state: "busy",
                    session_id: Some("s-2"),
                },
            ),
            (
                "bare",
                "busy",
                capture(false, false),
                b"",
                HookEvent {
                    state: "busy",
                    session_id: None,
                },
            ),
        ];
        for (name, state, cap, stdin, event) in cases {
            let (_a, cli) = temp_local();
            let (_b, direct) = temp_local();
            record_session(&cli, "alpha", state, &cap, || stdin.to_vec()).unwrap();
            direct.record_hook_event("alpha", &event).unwrap();
            assert_eq!(hook_rows(&cli), hook_rows(&direct), "{name}");
            assert_eq!(hook_rows(&cli).0.as_deref(), Some(state), "{name}");
        }
    }

    #[test]
    fn session_failure_is_logged_and_still_exits_zero_in_hook_mode() {
        let logged = std::cell::RefCell::new(Vec::<String>::new());
        let fail = || -> Result<(), Box<dyn Error>> { Err("database is locked".into()) };
        let log = |m: &str| logged.borrow_mut().push(m.into());
        // `--stdin-payload`: logged, then swallowed (exit 0).
        assert!(finish_session(fail(), true, true, log).is_ok());
        // Another hook form: logged, then propagated (the shell fallback runs on the
        // exit code).
        let err = finish_session(fail(), false, true, log);
        assert_eq!(err.unwrap_err().to_string(), "database is locked");
        assert_eq!(
            *logged.borrow(),
            ["database is locked", "database is locked"]
        );
        // Success logs nothing.
        assert!(finish_session(Ok(()), true, true, |_| panic!("logged a success")).is_ok());
    }

    #[test]
    fn a_hand_run_session_failure_is_not_logged_as_a_hook_error() {
        let fail = || -> Result<(), Box<dyn Error>> { Err("database is locked".into()) };
        let err = finish_session(fail(), false, false, |m| panic!("logged: {m}"));
        assert_eq!(err.unwrap_err().to_string(), "database is locked");
    }

    #[test]
    fn only_hook_flags_mark_a_session_command_as_a_hook() {
        let hook = |args: &[&str]| {
            let mut argv = vec!["keitora", "session"];
            argv.extend_from_slice(args);
            session_invoked_by_hook(&Cli::try_parse_from(argv).unwrap().cmd)
        };
        assert!(!hook(&["busy"]));
        assert!(!hook(&["idle"]));
        assert!(hook(&["busy", "--payload-session"]));
        assert!(hook(&["idle", "--stdin"]));
        assert!(hook(&["idle", "--failed"]));
        assert!(hook(&["idle", "--stdin-payload"]));
        assert!(hook(&["idle", "--stdin-payload", "--if-fully-idle"]));
    }

    #[test]
    fn payload_session_parses_and_excludes_stdin_payload() {
        match Cli::try_parse_from(["keitora", "session", "busy", "--payload-session"])
            .unwrap()
            .cmd
        {
            Cmd::Session {
                payload_session, ..
            } => assert!(payload_session),
            _ => panic!("expected `session`"),
        }
        assert!(Cli::try_parse_from([
            "keitora",
            "session",
            "idle",
            "--payload-session",
            "--stdin-payload"
        ])
        .is_err());
    }

    #[test]
    fn parses_session_gate_and_capture_flags() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Session {
                state,
                provider,
                stdin,
                failed,
                ..
            } => (state, provider, stdin, failed),
            _ => panic!("expected `session`"),
        };
        assert_eq!(
            parse(&["keitora", "session", "gate", "--provider", "codex"]),
            ("gate".into(), Some("codex".into()), false, false)
        );
        assert_eq!(
            parse(&["keitora", "session", "idle", "--stdin"]),
            ("idle".into(), None, true, false)
        );
        assert_eq!(
            parse(&["keitora", "session", "idle", "--failed"]),
            ("idle".into(), None, false, true)
        );
        // Both read the hook payload from stdin, so they can't be combined.
        assert!(
            Cli::try_parse_from(["keitora", "session", "idle", "--stdin", "--stdin-payload"])
                .is_err()
        );
        // `gate` is handled before the store, never as a session state.
        assert!(!keitora_tasks::SESSION_STATES.contains(&"gate"));

        assert!(check_session_flags("idle", None, true, false).is_ok());
        assert!(check_session_flags("idle", None, false, true).is_ok());
        assert!(check_session_flags("busy", None, false, false).is_ok());
        assert!(check_session_flags("busy", None, true, false).is_err());
        assert!(check_session_flags("waiting", None, false, true).is_err());
        assert!(check_session_flags("idle", Some("claude"), false, false).is_err());
    }

    #[test]
    fn parses_task_dispatch_and_watch() {
        match Cli::try_parse_from(["keitora", "task", "dispatch", "7", "--worktree", "alpha"])
            .unwrap()
            .cmd
        {
            Cmd::Task(TaskCmd::Dispatch {
                id,
                file,
                dispatch_id,
                worktree,
                wait,
                until_claimed,
            }) => {
                assert_eq!(
                    (id, worktree.as_deref(), wait, until_claimed),
                    (Some(7), Some("alpha"), 0, false)
                );
                assert_eq!((file, dispatch_id), (None, None));
            }
            _ => panic!("expected `task dispatch`"),
        }
        // A file dispatch names a file in place of a task, and may name its id.
        match Cli::try_parse_from([
            "keitora",
            "task",
            "dispatch",
            "--file",
            "work/d-7.md",
            "--id",
            "d-7",
            "--worktree",
            "alpha",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Task(TaskCmd::Dispatch {
                id,
                file,
                dispatch_id,
                ..
            }) => {
                assert_eq!(id, None);
                assert_eq!(file, Some(std::path::PathBuf::from("work/d-7.md")));
                assert_eq!(dispatch_id.as_deref(), Some("d-7"));
            }
            _ => panic!("expected `task dispatch`"),
        }
        // A task and a file together, or neither: refused.
        for bad in [
            vec!["keitora", "task", "dispatch", "7", "--file", "a.md"],
            vec!["keitora", "task", "dispatch"],
        ] {
            assert!(Cli::try_parse_from(bad.clone()).is_err(), "{bad:?}");
        }
        match Cli::try_parse_from([
            "keitora",
            "task",
            "dispatch",
            "7",
            "--worktree",
            "alpha",
            "--wait",
            "30",
            "--json",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Task(TaskCmd::Dispatch { wait, .. }) => assert_eq!(wait, 30),
            _ => panic!("expected `task dispatch`"),
        }
        // There is no `--queue`: the board is the queue.
        assert!(Cli::try_parse_from([
            "keitora",
            "task",
            "dispatch",
            "7",
            "--worktree",
            "alpha",
            "--queue"
        ])
        .is_err());
        // No worktree: the app auto-picks one from the pool.
        match Cli::try_parse_from(["keitora", "task", "dispatch", "7"])
            .unwrap()
            .cmd
        {
            Cmd::Task(TaskCmd::Dispatch { worktree, .. }) => assert_eq!(worktree, None),
            _ => panic!("expected `task dispatch`"),
        }
        // Backlog in and out.
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "reopen", "7"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::Reopen { id: 7 })
        ));
        assert!(matches!(
            Cli::try_parse_from(["keitora", "task", "unbacklog", "7"])
                .unwrap()
                .cmd,
            Cmd::Task(TaskCmd::Reopen { id: 7 })
        ));

        match Cli::try_parse_from(["keitora", "task", "watch"])
            .unwrap()
            .cmd
        {
            Cmd::Task(TaskCmd::Watch {
                worktree,
                interval_ms,
            }) => assert_eq!((worktree, interval_ms), (None, 1000)),
            _ => panic!("expected `task watch`"),
        }
        match Cli::try_parse_from(["keitora", "task", "watch", "--worktree", "bravo", "--json"])
            .unwrap()
            .cmd
        {
            Cmd::Task(TaskCmd::Watch { worktree, .. }) => {
                assert_eq!(worktree.as_deref(), Some("bravo"))
            }
            _ => panic!("expected `task watch`"),
        }
    }

    #[test]
    fn task_watch_overlays_engine_state_when_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::open(dir.path().join("tasks.db").to_str().unwrap()).unwrap();
        local
            .session_upsert("bravo", "offline", None, None)
            .unwrap();
        local.session_upsert("charlie", "busy", None, None).unwrap();
        local.session_upsert("other", "busy", None, None).unwrap();
        let status = dir.path().join("status.db");
        let worktrees: Vec<String> = ["alpha", "bravo", "charlie"].map(String::from).to_vec();
        let now = 1_800_000_000_000;
        let view = |wt: &str, state: &str| keitora_tasks::StatusSession {
            project: "proj".into(),
            worktree: wt.into(),
            state: state.into(),
            agent: "present".into(),
            agent_kind: Some("agy".into()),
            herdr_status: Some("idle".into()),
            settled: true,
            stale: false,
            interactive_ready: Some(true),
            pane_id: Some("w1:p1".into()),
            terminal_id: Some("t-1".into()),
            agent_session: None,
            state_change_seq: Some(2),
            completion_seq: None,
            last_change_at: now,
        };
        let writer = keitora_tasks::WriterRow {
            instance_id: "app-1".into(),
            pid: 1,
            version: "test".into(),
            started_at: now,
            heartbeat_at: now,
            last_snapshot_at: Some(now),
            herdr_link: "up".into(),
            herdr_link_since: now,
        };
        keitora_tasks::status_store::write_status_for_test(
            &status,
            writer,
            &[view("bravo", "idle"), view("alpha", "busy")],
        )
        .unwrap();
        let states = |now_ms: i64| -> Vec<(String, String)> {
            watch_sessions(&local, &worktrees, "proj", &status, now_ms)
                .unwrap()
                .into_iter()
                .map(|s| (s.worktree, s.state))
                .collect()
        };
        let pair = |w: &str, s: &str| (w.to_string(), s.to_string());
        // Fresh: the engine's answers; a row without a view reads offline.
        assert_eq!(
            states(now),
            vec![
                pair("alpha", "busy"),
                pair("bravo", "idle"),
                pair("charlie", "offline")
            ]
        );
        // Stale: the hook rows as written, scoped to the project's worktrees.
        assert_eq!(
            states(now + 16_000),
            vec![pair("bravo", "offline"), pair("charlie", "busy")]
        );
        // No status.db: the same.
        let none =
            watch_sessions(&local, &worktrees, "proj", &dir.path().join("nope.db"), now).unwrap();
        assert_eq!(none.len(), 2);
        assert!(none.iter().all(|s| !s.stale));
    }

    fn session(worktree: &str, state: &str, task: Option<i64>, beat: &str) -> WorktreeSession {
        WorktreeSession {
            project: String::new(),
            worktree: worktree.into(),
            state: state.into(),
            current_task_id: task,
            pid: None,
            last_heartbeat: beat.into(),
            agent: None,
            herdr_status: None,
            stale: false,
        }
    }

    fn log_entry(id: i64, task_id: i64, worktree: &str, decision: &str) -> DispatchLogEntry {
        DispatchLogEntry {
            id,
            task_id,
            worktree: worktree.into(),
            decision: decision.into(),
            rationale: String::new(),
            created_at: "2026-01-01 00:00:00".into(),
        }
    }

    fn request(id: i64, worktree: &str, status: &str) -> DispatchRequest {
        DispatchRequest {
            id,
            task_id: 5,
            worktree: worktree.into(),
            requested_by: "me".into(),
            status: status.into(),
            reason: String::new(),
            created_at: "2026-01-01 00:00:00".into(),
            resolved_at: None,
        }
    }

    fn kinds(events: &[serde_json::Value]) -> Vec<String> {
        events
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn watch_reports_a_session_baseline_then_only_real_changes() {
        let mut w = WatchState::seeded(&[], &[]);
        let first = w.step(
            &[
                session("alpha", "idle", None, "t1"),
                session("bravo", "busy", Some(3), "t1"),
            ],
            &[],
            &[],
            None,
        );
        assert_eq!(kinds(&first), vec!["session", "session"]);
        assert_eq!(first[1]["worktree"], "bravo");
        assert_eq!(first[1]["current_task_id"], 3);
        // A heartbeat-only re-upsert is not a change.
        let beat = w.step(
            &[
                session("alpha", "idle", None, "t2"),
                session("bravo", "busy", Some(3), "t2"),
            ],
            &[],
            &[],
            None,
        );
        assert!(beat.is_empty());
        // A state change or a task-pointer change is.
        let changed = w.step(
            &[
                session("alpha", "busy", None, "t3"),
                session("bravo", "busy", None, "t3"),
            ],
            &[],
            &[],
            None,
        );
        assert_eq!(kinds(&changed), vec!["session", "session"]);
        assert_eq!(changed[0]["state"], "busy");
    }

    #[test]
    fn watch_streams_only_new_log_entries_and_request_transitions() {
        // Present at start: not reported.
        let mut w = WatchState::seeded(
            &[log_entry(4, 1, "alpha", "queued")],
            &[request(1, "alpha", "applied")],
        );
        // The log arrives newest first; events come out oldest first.
        let ev = w.step(
            &[],
            &[
                log_entry(6, 2, "alpha", "dispatched"),
                log_entry(5, 1, "alpha", "dispatched"),
                log_entry(4, 1, "alpha", "queued"),
            ],
            &[
                request(2, "alpha", "pending"),
                request(1, "alpha", "applied"),
            ],
            None,
        );
        assert_eq!(kinds(&ev), vec!["dispatch", "dispatch", "request"]);
        assert_eq!(ev[0]["id"], 5);
        assert_eq!(ev[1]["id"], 6);
        assert_eq!(ev[2]["status"], "pending");
        // Same data again: nothing new. A status change is.
        let again = w.step(
            &[],
            &[log_entry(6, 2, "alpha", "dispatched")],
            &[request(2, "alpha", "pending")],
            None,
        );
        assert!(again.is_empty());
        let moved = w.step(&[], &[], &[request(2, "alpha", "refused")], None);
        assert_eq!(kinds(&moved), vec!["request"]);
        assert_eq!(moved[0]["status"], "refused");
    }

    #[test]
    fn watch_filters_to_one_worktree() {
        let mut w = WatchState::seeded(&[], &[]);
        let ev = w.step(
            &[
                session("alpha", "idle", None, "t"),
                session("bravo", "idle", None, "t"),
            ],
            &[
                log_entry(2, 1, "bravo", "dispatched"),
                log_entry(1, 1, "alpha", "dispatched"),
            ],
            &[
                request(1, "bravo", "pending"),
                request(2, "alpha", "pending"),
            ],
            Some("alpha"),
        );
        assert_eq!(kinds(&ev), vec!["session", "dispatch", "request"]);
        assert!(ev.iter().all(|e| e["worktree"] == "alpha"));
        // A filtered-out log entry still advances the cursor (not re-reported later).
        assert_eq!(w.last_log_id, 2);
    }

    #[test]
    fn watch_lines_are_readable() {
        let ev = tagged(
            "session",
            serde_json::to_value(session("alpha", "busy", Some(3), "t")),
        );
        assert_eq!(watch_line(&ev), "  @alpha  busy  (task #3)");
        let ev = tagged(
            "dispatch",
            serde_json::to_value(log_entry(1, 5, "alpha", "queued")),
        );
        assert_eq!(watch_line(&ev), "  #5 → @alpha  queued");
        let mut r = request(9, "alpha", "refused");
        r.reason = "task #5 is done".into();
        let ev = tagged("request", serde_json::to_value(&r));
        assert_eq!(
            watch_line(&ev),
            "  request 9: #5 → @alpha  refused  task #5 is done"
        );
        assert_eq!(ev["event"], "request");
    }

    #[test]
    fn dispatch_request_messages() {
        let mut r = request(3, "alpha", "pending");
        assert!(dispatch_request_message(&r, false, false)
            .contains("Requested dispatch of #5 to @alpha"));
        assert_eq!(
            dispatch_request_message(&r, true, false),
            "  Request 3 for #5 → @alpha is pending"
        );
        r.status = "applied".into();
        assert_eq!(
            dispatch_request_message(&r, true, true),
            "  Dispatched #5 to @alpha"
        );
        r.reason = "pending: @alpha is busy".into();
        assert_eq!(
            dispatch_request_message(&r, true, false),
            "  Assigned #5 to @alpha (pending: @alpha is busy)"
        );
        r.status = "refused".into();
        r.reason = "@alpha is not in the dispatch pool".into();
        assert_eq!(
            dispatch_request_message(&r, true, false),
            "  Refused #5 → @alpha (@alpha is not in the dispatch pool)"
        );
        let auto = request(4, "", "pending");
        assert!(dispatch_request_message(&auto, false, false).contains("@(auto-pick)"));
    }

    #[test]
    fn unregistered_message_names_the_project_root() {
        let msg = unregistered_message(std::path::Path::new("D:/repos/proj"));
        assert!(msg.contains("D:/repos/proj"), "{msg}");
        assert!(msg.contains("isn't registered with Keitora"), "{msg}");
    }

    #[test]
    fn parses_until_claimed() {
        match Cli::try_parse_from([
            "keitora",
            "task",
            "dispatch",
            "7",
            "--worktree",
            "alpha",
            "--wait",
            "60",
            "--until-claimed",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Task(TaskCmd::Dispatch {
                wait,
                until_claimed,
                ..
            }) => assert!(until_claimed && wait == 60),
            _ => panic!("expected `task dispatch`"),
        }
    }

    fn task_in(status: &str, assigned_to: Option<&str>) -> Task {
        Task {
            id: 5,
            title: "t".into(),
            description: String::new(),
            status: status.into(),
            priority: "normal".into(),
            assigned_to: assigned_to.map(str::to_string),
            created_by: None,
            tags: vec![],
            branch: None,
            pr_url: None,
            pending: None,
            last_worktree: None,
            source: None,
            created_at: "2026-01-01 00:00:00".into(),
            updated_at: "2026-01-01 00:00:00".into(),
        }
    }

    #[test]
    fn review_records_the_pr_and_a_missing_branch() {
        let upd = review_update(
            None,
            Some("feat/x"),
            Some("https://example.com/pr/1".into()),
        );
        assert_eq!(upd.branch.as_deref(), Some("feat/x"));
        assert_eq!(upd.pr_url.as_deref(), Some("https://example.com/pr/1"));
        // A branch already on the task is kept; a blank --pr and a detached HEAD add nothing.
        let upd = review_update(Some("feat/old"), Some("feat/x"), Some("  ".into()));
        assert!(upd.is_empty(), "{upd:?}");
        assert!(review_update(None, None, None).is_empty());
    }

    #[test]
    fn claim_progress_waits_for_the_worktree_to_claim() {
        // Reserved here, not yet claimed: keep waiting.
        assert_eq!(
            claim_progress(&task_in("open", Some("alpha")), "alpha"),
            ClaimProgress::Waiting
        );
        // Claimed here (or already finished here): done.
        assert_eq!(
            claim_progress(&task_in("active", Some("alpha")), "alpha"),
            ClaimProgress::Claimed
        );
        assert_eq!(
            claim_progress(&task_in("review", Some("alpha")), "alpha"),
            ClaimProgress::Claimed
        );
        assert_eq!(
            claim_progress(&task_in("done", Some("alpha")), "alpha"),
            ClaimProgress::Claimed
        );
        // Anything else won't turn into a claim here: stop with the reason.
        assert_eq!(
            claim_progress(&task_in("active", Some("bravo")), "alpha"),
            ClaimProgress::Lost("it was claimed by @bravo".into())
        );
        assert_eq!(
            claim_progress(&task_in("open", None), "alpha"),
            ClaimProgress::Lost("it was released".into())
        );
        assert_eq!(
            claim_progress(&task_in("cancelled", Some("alpha")), "alpha"),
            ClaimProgress::Lost("it is now cancelled".into())
        );
    }
}
