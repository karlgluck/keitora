//! Every hook command line Core installs runs `keitora session ...` with arguments this
//! CLI accepts: each invocation inside each generated command is parsed with the CLI's own
//! clap definition, so a flag Core writes and the CLI rejects fails here.

use clap::Parser;
use keitora_core::hooks::{antigravity, claude, codex};
use serde_json::{json, Value};

use super::{Cli, Cmd};

/// A POSIX executable path with a space in it.
const POSIX_BIN: &str = "/Users/me/bin dir/keitora";
/// A Windows executable path with a space and backslashes in it.
const WINDOWS_BIN: &str = r"C:\Users\x\bin dir\keitora.exe";

/// Where an invocation's arguments end, in every shell form Core writes.
const TERMINATORS: [&str; 10] = [" 2>", " >", " *>", ";", "||", "&&", ")", "}", " #", "\n"];

/// Every `keitora session ...` invocation in `command`, as the argv clap would see after
/// `["keitora", "session"]`. The executable is always double-quoted, so the split on
/// `" session ` makes its path, quoting and spaces irrelevant.
fn session_invocations(command: &str) -> Vec<Vec<String>> {
    command
        .split("\" session ")
        .skip(1)
        .map(|piece| {
            let end = TERMINATORS
                .iter()
                .filter_map(|t| piece.find(t))
                .min()
                .unwrap_or(piece.len());
            piece[..end]
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .collect()
}

/// Parse `keitora session <args>` with the CLI's definition and check that every flag in
/// `args` reached the parsed command.
fn check_parses(args: &[String], source: &str) {
    let argv = ["keitora", "session"]
        .into_iter()
        .chain(args.iter().map(String::as_str));
    let cli = Cli::try_parse_from(argv)
        .unwrap_or_else(|e| panic!("{source}: `session {}` is rejected: {e}", args.join(" ")));
    let Cmd::Session {
        state,
        stdin_payload,
        if_fully_idle,
        provider,
        stdin,
        failed,
        payload_session,
    } = cli.cmd
    else {
        panic!(
            "{source}: `session {}` is not a session call",
            args.join(" ")
        );
    };
    assert_eq!(Some(&state), args.first(), "{source}: state");
    assert!(
        ["idle", "busy", "waiting", "offline", "gate"].contains(&state.as_str()),
        "{source}: unknown state {state}"
    );
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let ctx = format!("{source}: `session {}`", args.join(" "));
    assert_eq!(stdin_payload, has("--stdin-payload"), "{ctx}");
    assert_eq!(if_fully_idle, has("--if-fully-idle"), "{ctx}");
    assert_eq!(stdin, has("--stdin"), "{ctx}");
    assert_eq!(failed, has("--failed"), "{ctx}");
    assert_eq!(payload_session, has("--payload-session"), "{ctx}");
    let want_provider = args
        .iter()
        .position(|a| a == "--provider")
        .map(|i| args[i + 1].clone());
    assert_eq!(provider, want_provider, "{ctx}");
}

/// Check every invocation in `command` and return how many there were; `expected` is the
/// count the command must hold.
fn check_command(command: &str, expected: usize, source: &str) -> usize {
    let calls = session_invocations(command);
    assert_eq!(calls.len(), expected, "{source}: invocations in {command}");
    for args in &calls {
        check_parses(args, source);
    }
    calls.len()
}

/// The commands of a `{ "hooks": { "<Event>": [ { "hooks": [ { "command": .. } ] } ] } }`
/// file (Claude's settings and Codex's hooks file), by event.
fn hook_file_commands(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (event, groups) in v["hooks"].as_object().expect("a hooks object") {
        for group in groups.as_array().expect("an event array") {
            for hook in group["hooks"].as_array().expect("a hooks array") {
                let command = hook["command"].as_str().expect("a command");
                out.push((event.clone(), command.to_string()));
            }
        }
    }
    out
}

#[test]
fn claude_commands_parse() {
    let mut total = 0;
    for (name, file) in [
        (
            "claude project file",
            claude::merged_hooks_settings(json!({}), POSIX_BIN),
        ),
        (
            "claude launch file",
            claude::launch_hooks_settings(POSIX_BIN),
        ),
    ] {
        let commands = hook_file_commands(&file);
        assert_eq!(commands.len(), claude::HOOK_MAP.len());
        for (event, command) in commands {
            // Every event's command is a primary call and its fallback.
            total += check_command(&command, 2, &format!("{name} {event}"));
        }
    }
    let cmds = [
        (claude::HookCmd::State("busy"), 2),
        (claude::HookCmd::State("waiting"), 2),
        (claude::HookCmd::State("idle"), 2),
        (claude::HookCmd::State("offline"), 2),
        (claude::HookCmd::Stop, 2),
        (claude::HookCmd::StopFailure, 2),
    ];
    for launch in [true, false] {
        for (cmd, expected) in cmds {
            let command = claude::hook_command(POSIX_BIN, cmd, launch);
            total += check_command(
                &command,
                expected,
                &format!("claude {cmd:?} launch={launch}"),
            );
        }
    }
    // Both files (6 two-call events each) and every command twice.
    assert_eq!(total, 2 * (6 * 2) + 2 * (6 * 2));
}

#[test]
fn codex_commands_parse() {
    let mut total = 0;
    let cmds = [
        codex::CodexCmd::State("busy"),
        codex::CodexCmd::State("waiting"),
        codex::CodexCmd::State("idle"),
        codex::CodexCmd::State("offline"),
        codex::CodexCmd::Stop,
    ];
    for (windows, bin) in [(false, POSIX_BIN), (true, WINDOWS_BIN)] {
        for cmd in cmds {
            // Every Codex form falls back to a plain call.
            let command = codex::build_command(bin, cmd, windows);
            total += check_command(&command, 2, &format!("codex {cmd:?} windows={windows}"));
        }
    }
    // The installed file, in this host's shell.
    let host_bin = if cfg!(windows) {
        WINDOWS_BIN
    } else {
        POSIX_BIN
    };
    let commands = hook_file_commands(&codex::merged_codex_hooks(json!({}), host_bin));
    assert_eq!(commands.len(), codex::CODEX_HOOK_MAP.len());
    for (event, command) in commands {
        total += check_command(&command, 2, &format!("codex file {event}"));
    }
    assert_eq!(total, 2 * 5 * 2 + 5 * 2);
}

/// The permission-gate commands older versions wrote into agents' hook files, which
/// stay there until the app next fills them: each must still parse, flags and all.
#[test]
fn retired_gate_commands_still_parse() {
    let claude_project = r#"[ -z "$KEITORA_LAUNCH_HOOKS" ] && [ -x "/Users/me/bin dir/keitora" ] && "/Users/me/bin dir/keitora" session gate --provider claude 2>/dev/null || true # keitora:session-hook"#;
    let claude_launch = r#"[ -x "/Users/me/bin dir/keitora" ] && "/Users/me/bin dir/keitora" session gate --provider claude 2>/dev/null || true # keitora:session-hook"#;
    let codex_posix = r#"[ -x "/Users/me/bin dir/keitora" ] && { "/Users/me/bin dir/keitora" session gate --provider codex 2>/dev/null || "/Users/me/bin dir/keitora" session waiting >/dev/null 2>&1; } || true # keitora:codex-session-hook"#;
    let codex_windows = r#"if (Test-Path -LiteralPath "C:\Users\x\bin dir\keitora.exe") { & "C:\Users\x\bin dir\keitora.exe" session gate --provider codex 2>$null; if ($LASTEXITCODE -ne 0) { & "C:\Users\x\bin dir\keitora.exe" session waiting *> $null } }; exit 0 # keitora:codex-session-hook"#;
    check_command(claude_project, 1, "old claude project gate");
    check_command(claude_launch, 1, "old claude launch gate");
    check_command(codex_posix, 2, "old codex gate");
    check_command(codex_windows, 2, "old codex gate, windows");
    let first = |command: &str| session_invocations(command)[0].join(" ");
    assert_eq!(first(claude_project), "gate --provider claude");
    assert_eq!(first(codex_windows), "gate --provider codex");
}

#[test]
fn antigravity_commands_parse() {
    // The arguments of the three events Core registers, in its order.
    let events = [
        ("SessionStart", "idle --stdin-payload"),
        ("PreInvocation", "busy --stdin-payload"),
        ("Stop", "idle --stdin-payload --if-fully-idle"),
    ];
    let mut total = 0;
    for windows in [true, false] {
        let some_bin = if windows { WINDOWS_BIN } else { POSIX_BIN };
        for bin in [Some(some_bin), None] {
            let installed = antigravity::merged_antigravity_hooks(json!({}), windows, bin)
                .expect("an object in, an object out");
            let entry = installed[antigravity::HOOK_NAME]
                .as_object()
                .expect("the keitora entry");
            assert_eq!(entry.len(), events.len(), "no other event is installed");
            for (event, args) in events {
                let command = antigravity::hook_command(args, windows, bin);
                assert_eq!(
                    entry[event][0]["command"].as_str(),
                    Some(command.as_str()),
                    "{event}: the test's arguments are what Core installs"
                );
                let source = format!("antigravity {event} windows={windows} bin={bin:?}");
                total += check_command(&command, 1, &source);
                assert_eq!(session_invocations(&command)[0].join(" "), args, "{source}");
            }
        }
    }
    assert_eq!(total, 2 * 2 * 3);
}

#[test]
fn session_invocations_helper_extracts_each_form() {
    let tokens = |s: &str| -> Vec<String> { s.split(' ').map(str::to_string).collect() };
    // POSIX with a fallback after `||`.
    assert_eq!(
        session_invocations(
            r#"[ -x "/Users/me/bin dir/keitora" ] && { "/Users/me/bin dir/keitora" session idle --stdin 2>/dev/null || "/Users/me/bin dir/keitora" session idle >/dev/null 2>&1; } || true # keitora:session-hook"#
        ),
        vec![tokens("idle --stdin"), tokens("idle")]
    );
    // PowerShell with `2>$null;` and `*> $null`.
    assert_eq!(
        session_invocations(
            r#"if (Test-Path -LiteralPath "C:\Users\x\bin dir\keitora.exe") { & "C:\Users\x\bin dir\keitora.exe" session gate --provider codex 2>$null; if ($LASTEXITCODE -ne 0) { & "C:\Users\x\bin dir\keitora.exe" session waiting *> $null } }; exit 0 # keitora:codex-session-hook"#
        ),
        vec![tokens("gate --provider codex"), tokens("waiting")]
    );
    // cmd.exe, closed by `>nul 2>&1)`.
    assert_eq!(
        session_invocations(
            r#"(if not defined KEITORA_PANE if not defined KEITORA_BIN exit /b 0) & ("C:\Users\x\bin dir\keitora.exe" session idle --stdin-payload --if-fully-idle >nul 2>&1) & exit /b 0"#
        ),
        vec![tokens("idle --stdin-payload --if-fully-idle")]
    );
    // cmd.exe through `%KEITORA_BIN%`.
    assert_eq!(
        session_invocations(
            r#"(if defined KEITORA_BIN "%KEITORA_BIN%" session busy --stdin-payload >nul 2>&1) & exit /b 0"#
        ),
        vec![tokens("busy --stdin-payload")]
    );
    // Antigravity's POSIX form through `$KEITORA_BIN`, closed by `>/dev/null`.
    assert_eq!(
        session_invocations(
            r#"[ -n "$KEITORA_BIN" ] && "$KEITORA_BIN" session idle --stdin-payload >/dev/null 2>&1 || true"#
        ),
        vec![tokens("idle --stdin-payload")]
    );
    // Nothing that isn't a quoted executable's `session` call.
    assert!(session_invocations("keitora session idle").is_empty());
    // The checker itself rejects what the CLI rejects.
    let rejected =
        std::panic::catch_unwind(|| check_parses(&tokens("idle --no-such-flag"), "probe"));
    assert!(rejected.is_err(), "an unknown flag must fail the check");
}
