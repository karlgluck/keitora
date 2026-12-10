//! Suggest a task title from its description by asking the user's agent headlessly:
//! `claude -p` or `codex exec`, whichever the user's default CLI is (Antigravity has no
//! one-shot mode, so it falls back to Claude). The prompt goes in on stdin, so a
//! multi-line description reaches the agent intact on every platform. The caller finds
//! the agent's executable (the home's registry and discovery); this module runs it.

use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use keitora_tasks::CliKind;

use crate::agent_updates::version::{
    base_spawn_path, cli_command, path_for_exe, CODEX_NO_UPDATE_CHECK,
};

/// How long the agent gets to answer.
const TIMEOUT: Duration = Duration::from_secs(90);

/// The longest title kept; anything past it is cut at a word.
const MAX_LEN: usize = 100;

/// The agent that writes the title: the user's default, with Claude for Antigravity.
pub fn title_cli(default: Option<CliKind>) -> CliKind {
    match default {
        Some(CliKind::Codex) => CliKind::Codex,
        _ => CliKind::Claude,
    }
}

/// The description plus the instruction, as sent on stdin. The instruction comes last,
/// so a description that reads like instructions isn't taken as the job to do.
fn prompt(description: &str) -> String {
    format!(
        "<description>\n{}\n</description>\n\nWrite a title for the task above in at most \
         8 words, like a commit subject (for example: \"Add dark mode toggle\"). Reply \
         with only the title.\n",
        description.trim()
    )
}

/// The agent's argv (after the executable). Codex writes its final message to `out`.
fn title_args(cli: CliKind, out: &str) -> Vec<String> {
    match cli {
        CliKind::Codex => {
            let mut args: Vec<String> = CODEX_NO_UPDATE_CHECK
                .iter()
                .map(|s| s.to_string())
                .collect();
            args.extend(
                [
                    "exec",
                    "--skip-git-repo-check",
                    "--sandbox",
                    "read-only",
                    "-o",
                    out,
                    "-",
                ]
                .map(String::from),
            );
            args
        }
        _ => ["-p", "--model", "sonnet", "--output-format", "text"]
            .map(String::from)
            .to_vec(),
    }
}

/// The title in an agent's reply: its first non-empty line, without a `Title:` label,
/// wrapping quotes or markdown, or a trailing period, cut to [`MAX_LEN`] at a word.
pub fn clean_title(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut t = line.trim_start_matches('#').trim();
    for label in ["Title:", "title:", "TITLE:"] {
        if let Some(rest) = t.strip_prefix(label) {
            t = rest.trim();
        }
    }
    let t = t
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim()
        .trim_end_matches('.')
        .trim();
    if t.is_empty() {
        return None;
    }
    if t.chars().count() <= MAX_LEN {
        return Some(t.to_string());
    }
    let cut: String = t.chars().take(MAX_LEN).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    Some(cut.trim_end().to_string())
}

/// Run `cmd` with `input` on stdin under [`TIMEOUT`]: `(succeeded, stdout, stderr)`.
fn run(mut cmd: std::process::Command, input: String) -> Result<(bool, String, String), String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::procs::hide_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start the agent: {e}"))?;
    let mut stdin = child.stdin.take();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(input.as_bytes());
        }
    });
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the agent took too long to answer".to_string());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let _ = writer.join();
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    Ok((status.success(), out, err))
}

/// Why a title isn't asked for: the description is blank.
pub const NO_DESCRIPTION: &str = "Write a description first";

/// Ask the agent `cli` (at `exe`) for a title for a task with `description`. Blocks until
/// the agent answers or [`TIMEOUT`] passes. `tools` gives the `PATH` it runs on.
pub fn suggest_title(
    cli: CliKind,
    exe: &str,
    description: &str,
    tools: Option<&crate::run::ToolEnv>,
) -> Result<String, String> {
    if description.trim().is_empty() {
        return Err(NO_DESCRIPTION.to_string());
    }
    // Each ask gets its own file for Codex's answer, so two at once never share one.
    static ASKS: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir();
    let out_file = dir.join(format!(
        "keitora-title-{}-{}.txt",
        std::process::id(),
        ASKS.fetch_add(1, Ordering::Relaxed)
    ));
    let out_s = out_file.to_string_lossy().into_owned();
    let args = title_args(cli, &out_s);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut cmd = cli_command(exe, &argv);
    let (base, sep) = base_spawn_path(tools);
    if let Some(path) = path_for_exe(exe, base.as_deref(), sep) {
        cmd.env("PATH", path);
    }
    cmd.current_dir(&dir);

    let result = run(cmd, prompt(description));
    let reply = match (cli, result) {
        (_, Err(e)) => Err(e),
        (_, Ok((false, _, err))) => Err(format!(
            "{} failed: {}",
            cli.spec().binary,
            err.trim().lines().last().unwrap_or("no output")
        )),
        (CliKind::Codex, Ok(_)) => std::fs::read_to_string(&out_file).map_err(|e| e.to_string()),
        (_, Ok((true, out, _))) => Ok(out),
    };
    let _ = std::fs::remove_file(&out_file);
    clean_title(&reply?).ok_or_else(|| "the agent gave no title".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_users_get_codex_and_everyone_else_claude() {
        assert_eq!(title_cli(Some(CliKind::Codex)), CliKind::Codex);
        assert_eq!(title_cli(Some(CliKind::Claude)), CliKind::Claude);
        assert_eq!(title_cli(Some(CliKind::Antigravity)), CliKind::Claude);
        assert_eq!(title_cli(None), CliKind::Claude);
    }

    #[test]
    fn both_agents_read_the_prompt_from_stdin() {
        let claude = title_args(CliKind::Claude, "out.txt");
        assert_eq!(claude[0], "-p");
        assert!(!claude.iter().any(|a| a.contains("description")));
        let codex = title_args(CliKind::Codex, "out.txt");
        assert_eq!(&codex[..2], ["-c", "check_for_update_on_startup=false"]);
        assert!(codex.contains(&"exec".to_string()));
        assert_eq!(codex.last().map(String::as_str), Some("-"));
        let o = codex.iter().position(|a| a == "-o").unwrap();
        assert_eq!(codex[o + 1], "out.txt");
    }

    #[test]
    fn a_blank_description_asks_no_agent() {
        // A missing executable would fail differently: the blank check comes first.
        let err = suggest_title(
            CliKind::Claude,
            "/nowhere/claude",
            " 
 ",
            None,
        )
        .unwrap_err();
        assert_eq!(err, NO_DESCRIPTION);
    }

    #[test]
    fn the_prompt_carries_the_description() {
        let p = prompt("  fix the\nlogin bug  ");
        assert!(p.contains("<description>\nfix the\nlogin bug\n</description>"));
    }

    #[test]
    fn cleans_the_reply_down_to_the_title() {
        assert_eq!(
            clean_title("Fix login bug\n").as_deref(),
            Some("Fix login bug")
        );
        assert_eq!(
            clean_title("\n\nTitle: \"Fix login bug.\"\nmore").as_deref(),
            Some("Fix login bug")
        );
        assert_eq!(
            clean_title("# **Add dark mode**").as_deref(),
            Some("Add dark mode")
        );
        assert_eq!(clean_title("  \n \"\" \n"), None);
        assert_eq!(clean_title(""), None);
    }

    #[test]
    fn cuts_a_long_reply_at_a_word() {
        let long = "word ".repeat(40);
        let t = clean_title(&long).unwrap();
        assert!(t.chars().count() <= MAX_LEN);
        assert!(t.ends_with("word"));
    }
}
