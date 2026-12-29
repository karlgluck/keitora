//! A worktree's own agent launch command: which CLI it is for and the extra arguments
//! typed after Keitora's own launch flags (`claude --channels plugin:x@y`).
//!
//! The words are typed into the pane's shell (`cmd.exe` on Windows, the login shell
//! elsewhere), so each one is held to a plain charset no shell reads anything into
//! ([`is_safe_agent_arg`]). The flags Keitora manages itself (autonomy and resume) are
//! refused ([`check_agent_args`]): Keitora adds them as the session needs.

use serde::{Deserialize, Serialize};

use crate::CliKind;

/// The most extra words one command may carry.
pub const AGENT_ARGS_MAX: usize = 16;

/// The longest one extra word may be, in bytes.
pub const AGENT_ARG_LEN_MAX: usize = 200;

/// A worktree's agent launch command: `cli` started with `args` after Keitora's flags.
/// Used only while the worktree runs `cli`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCommand {
    pub cli: CliKind,
    #[serde(default)]
    pub args: Vec<String>,
}

impl AgentCommand {
    /// The command as a user would type it: the CLI's executable, then the words.
    pub fn display(&self) -> String {
        std::iter::once(self.cli.spec().binary)
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Whether `w` can be typed as one bare word into any pane shell: 1 to
/// [`AGENT_ARG_LEN_MAX`] bytes of ASCII letters, digits and `- _ . : @ / =`, starting with
/// a letter, a digit or `-`.
pub fn is_safe_agent_arg(w: &str) -> bool {
    w.len() <= AGENT_ARG_LEN_MAX
        && w.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
        && w.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:@/=".contains(&b))
}

/// The flags of `cli` Keitora types itself: its autonomy flag and its resume words.
fn managed_flags(cli: CliKind) -> &'static [&'static str] {
    match cli {
        CliKind::Claude => &[
            "--dangerously-skip-permissions",
            "--resume",
            "-r",
            "--continue",
            "-c",
        ],
        CliKind::Codex => &[
            "resume",
            "--last",
            "--dangerously-bypass-approvals-and-sandbox",
            "--dangerously-bypass-hook-trust",
        ],
        CliKind::Antigravity => &["--dangerously-skip-permissions", "--conversation", "-c"],
    }
}

/// Whether `flag` is one Keitora types itself, or another CLI's resume or autonomy word a
/// lane could be mistaken to run: every CLI's [`managed_flags`] (but `-c`, Codex's own
/// config flag, on Codex) and any `--dangerously…` flag.
fn is_managed(cli: CliKind, flag: &str) -> bool {
    if cli == CliKind::Codex && flag == "-c" {
        return false;
    }
    flag.starts_with("--dangerously")
        || CliKind::ALL
            .into_iter()
            .any(|c| managed_flags(c).contains(&flag))
}

/// Whether `args` can follow `cli`'s launch line: at most [`AGENT_ARGS_MAX`] words, each
/// [`is_safe_agent_arg`], none a flag Keitora manages (also as `--flag=value`; see
/// [`is_managed`]). The
/// reason, naming the word, when not.
pub fn check_agent_args(cli: CliKind, args: &[impl AsRef<str>]) -> Result<(), String> {
    if args.len() > AGENT_ARGS_MAX {
        return Err(format!(
            "{} arguments; at most {AGENT_ARGS_MAX}",
            args.len()
        ));
    }
    for w in args.iter().map(AsRef::as_ref) {
        if !is_safe_agent_arg(w) {
            return Err(format!(
                "`{w}` can't be typed safely: use letters, digits and - _ . : @ / = only, \
                 starting with a letter, a digit or -"
            ));
        }
        let flag = w.split('=').next().unwrap_or(w);
        if is_managed(cli, flag) {
            return Err(format!(
                "`{w}` is set by Keitora itself (autonomy and resume follow the session)"
            ));
        }
    }
    Ok(())
}

/// The longest start folder, in bytes.
pub const AGENT_FOLDER_LEN_MAX: usize = 400;

/// The folder inside a worktree its agent starts in, as the registry keeps it: `folder`
/// with `/` between its parts and none at either end. It names a place inside the
/// worktree and nowhere else: no drive or root, no `.` or `..` part, no control character
/// and none of `" < > | ? *`. The reason when it is not one.
pub fn check_agent_folder(folder: &str) -> Result<String, String> {
    let refuse = |why: &str| Err(format!("`{folder}` {why}"));
    if folder.len() > AGENT_FOLDER_LEN_MAX {
        return refuse("is too long");
    }
    if folder.starts_with(['/', '\\']) || folder.contains(':') {
        return refuse("is not inside the worktree: give a folder relative to it");
    }
    if folder
        .chars()
        .any(|c| c.is_control() || "\"<>|?*".contains(c))
    {
        return refuse("has a character a folder name can't hold");
    }
    let parts: Vec<&str> = folder
        .trim_end_matches(['/', '\\'])
        .split(['/', '\\'])
        .collect();
    if parts.iter().any(|p| p.is_empty()) {
        return refuse("names no folder");
    }
    if parts
        .iter()
        .any(|p| matches!(p.trim(), "." | "..") || p.trim() != *p)
    {
        return refuse("has a `.` or `..` part, or a part with a space at its end");
    }
    Ok(parts.join("/"))
}

/// The longest text typed into a lane after its session is resumed, in bytes.
pub const RESUME_TEXT_LEN_MAX: usize = 2000;

/// The text typed into a worktree's agent once Keitora has resumed its session, as the
/// registry keeps it: `text` without the spaces around it. It is one line the pane can be
/// given as typed input: not empty, no control character (so no line break), not starting
/// with `-`, and at most [`RESUME_TEXT_LEN_MAX`] bytes. The reason when it is not one.
pub fn check_resume_text(text: &str) -> Result<String, String> {
    let kept = text.trim();
    if kept.is_empty() {
        return Err("the text is empty".into());
    }
    if kept.len() > RESUME_TEXT_LEN_MAX {
        return Err(format!("the text is over {RESUME_TEXT_LEN_MAX} bytes"));
    }
    if kept.chars().any(char::is_control) {
        return Err("the text must be one line with no control characters".into());
    }
    if kept.starts_with('-') {
        return Err("the text can't start with `-`".into());
    }
    Ok(kept.to_string())
}

/// Parse a command line's words into an [`AgentCommand`]: the first names the CLI (its
/// executable `claude`, `codex` or `agy`, or the provider's name `antigravity`; a path to
/// one, and a `.exe`, `.cmd` or `.bat` suffix, are accepted), the rest pass
/// [`check_agent_args`].
pub fn parse_agent_command(words: &[String]) -> Result<AgentCommand, String> {
    let (program, args) = words
        .split_first()
        .ok_or("no command: give the agent CLI and its arguments")?;
    let name = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let stem = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .unwrap_or(&name);
    let cli = CliKind::from_name(stem)
        .ok_or_else(|| format!("`{program}` is not claude, codex or agy"))?;
    check_agent_args(cli, args)?;
    Ok(AgentCommand {
        cli,
        args: args.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resume_text_is_one_typed_line() {
        assert_eq!(
            check_resume_text("  /workflow resume  "),
            Ok("/workflow resume".into())
        );
        for bad in ["", "   ", "-x", "two\nlines", "a\u{1b}[b"] {
            assert!(check_resume_text(bad).is_err(), "{bad:?}");
        }
        assert!(check_resume_text(&"a".repeat(RESUME_TEXT_LEN_MAX)).is_ok());
        assert!(check_resume_text(&"a".repeat(RESUME_TEXT_LEN_MAX + 1)).is_err());
    }

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn a_start_folder_is_kept_with_forward_slashes() {
        for (given, kept) in [
            ("vault", "vault"),
            ("vault/notes", "vault/notes"),
            ("vault\\notes\\", "vault/notes"),
            ("my notes/00 Index", "my notes/00 Index"),
            (".config/tool", ".config/tool"),
        ] {
            assert_eq!(check_agent_folder(given).as_deref(), Ok(kept), "{given}");
        }
    }

    #[test]
    fn a_start_folder_outside_the_worktree_is_refused() {
        let long = "a".repeat(AGENT_FOLDER_LEN_MAX + 1);
        for bad in [
            "",
            "/",
            "/abs",
            "\\abs",
            "D:/repos/proj",
            "..",
            "a/../b",
            "./a",
            "a//b",
            "a/ b",
            "a\tb",
            "a|b",
            "a\"b",
            long.as_str(),
        ] {
            assert!(check_agent_folder(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_channels_command_parses() {
        let c = parse_agent_command(&words(
            "claude --channels plugin:discord@claude-plugins-official",
        ))
        .unwrap();
        assert_eq!(c.cli, CliKind::Claude);
        assert_eq!(
            c.args,
            ["--channels", "plugin:discord@claude-plugins-official"]
        );
        assert_eq!(
            c.display(),
            "claude --channels plugin:discord@claude-plugins-official"
        );
    }

    #[test]
    fn the_program_may_be_a_path_or_a_provider_name() {
        for (p, cli) in [
            (r"C:\x\bin\CLAUDE.CMD", CliKind::Claude),
            ("/Users/me/bin/codex", CliKind::Codex),
            ("agy.exe", CliKind::Antigravity),
            ("antigravity", CliKind::Antigravity),
        ] {
            assert_eq!(
                parse_agent_command(&[p.to_string()]).unwrap().cli,
                cli,
                "{p}"
            );
        }
        assert!(parse_agent_command(&words("npm run x")).is_err());
        assert!(parse_agent_command(&[]).is_err());
    }

    #[test]
    fn a_word_a_shell_would_read_is_refused() {
        for bad in [
            "a&b", "a|b", "%PATH%", "$HOME", "`x`", "a b", "\"x\"", "'x'", "a;b", "(x)", "!x",
            "^x", "<x", "~/x", "@x", "=x", "_x", ".x", "/x", "a,b", "a+b", "é", "",
        ] {
            assert!(!is_safe_agent_arg(bad), "{bad:?}");
            assert!(
                check_agent_args(CliKind::Claude, &[bad]).is_err(),
                "{bad:?}"
            );
        }
        for ok in [
            "--model",
            "opus",
            "--channels",
            "plugin:a@b-c.d",
            "--x=y/z_1",
            "-v",
        ] {
            assert!(is_safe_agent_arg(ok), "{ok}");
        }
        assert!(!is_safe_agent_arg(&"a".repeat(AGENT_ARG_LEN_MAX + 1)));
    }

    #[test]
    fn the_flags_keitora_types_itself_are_refused() {
        for (cli, w) in [
            (CliKind::Claude, "--resume"),
            (CliKind::Claude, "--continue"),
            (CliKind::Claude, "-c"),
            (CliKind::Claude, "--dangerously-skip-permissions"),
            (CliKind::Claude, "--resume=abc"),
            (CliKind::Codex, "resume"),
            (CliKind::Codex, "--dangerously-bypass-approvals-and-sandbox"),
            (CliKind::Antigravity, "--conversation"),
            (CliKind::Claude, "--dangerously-bypass-hook-trust"),
            (CliKind::Codex, "--dangerously-skip-permissions"),
        ] {
            let e = check_agent_args(cli, &[w]).unwrap_err();
            assert!(e.contains("Keitora itself"), "{w}: {e}");
        }
        // Another CLI's resume words are refused too, but Codex keeps its config flag.
        assert!(check_agent_args(CliKind::Codex, &["--continue"]).is_err());
        assert!(check_agent_args(CliKind::Antigravity, &["--resume"]).is_err());
        assert!(check_agent_args(CliKind::Codex, &["-c", "model=x"]).is_ok());
    }

    #[test]
    fn too_many_words_are_refused() {
        let many = vec!["-v"; AGENT_ARGS_MAX + 1];
        assert!(check_agent_args(CliKind::Claude, &many).is_err());
        assert!(check_agent_args(CliKind::Claude, &many[1..]).is_ok());
    }

    #[test]
    fn a_command_round_trips_through_toml() {
        let c = parse_agent_command(&words("claude --model opus")).unwrap();
        let text = toml::to_string(&c).unwrap();
        assert_eq!(toml::from_str::<AgentCommand>(&text).unwrap(), c);
    }

    // ---- the registry's commands ----

    fn registry() -> crate::UserConfig {
        let mut user = crate::UserConfig::default();
        user.register("proj", std::path::PathBuf::from("D:/repos/proj"));
        user
    }

    fn cmd(s: &str) -> Option<AgentCommand> {
        Some(parse_agent_command(&words(s)).unwrap())
    }

    #[test]
    fn a_one_time_command_wins_once_then_the_worktrees_own_is_back() {
        let mut user = registry();
        user.set_agent_command("proj", "main", cmd("claude --model opus"), false)
            .unwrap();
        user.set_agent_command("proj", "main", cmd("claude --channels plugin:a@b"), true)
            .unwrap();
        let pref = &user.projects["proj"];
        assert_eq!(
            pref.agent_args_for("main", CliKind::Claude),
            (words("--channels plugin:a@b"), true)
        );
        assert!(user.take_next_agent_command("proj", "main", CliKind::Claude));
        assert!(!user.take_next_agent_command("proj", "main", CliKind::Claude));
        assert_eq!(
            user.projects["proj"].agent_args_for("main", CliKind::Claude),
            (words("--model opus"), false)
        );
        // Another worktree, or another CLI, starts with no extra words.
        let pref = &user.projects["proj"];
        assert_eq!(
            pref.agent_args_for("alpha", CliKind::Claude),
            (vec![], false)
        );
        assert_eq!(pref.agent_args_for("main", CliKind::Codex), (vec![], false));
    }

    #[test]
    fn a_one_time_command_for_another_cli_waits_for_a_start_on_it() {
        let mut user = registry();
        user.set_agent_command("proj", "main", cmd("codex --model x"), true)
            .unwrap();
        assert_eq!(
            user.projects["proj"].agent_args_for("main", CliKind::Claude),
            (vec![], false)
        );
        assert!(!user.take_next_agent_command("proj", "main", CliKind::Claude));
        assert!(user.projects["proj"]
            .next_agent_command
            .contains_key("main"));
    }

    #[test]
    fn setting_refuses_an_unknown_project_and_an_untypeable_word() {
        let mut user = registry();
        assert!(user
            .set_agent_command("nope", "main", cmd("claude"), false)
            .is_err());
        let bad = AgentCommand {
            cli: CliKind::Claude,
            args: vec!["a&b".into()],
        };
        assert!(user
            .set_agent_command("proj", "main", Some(bad), false)
            .is_err());
        assert!(user.projects["proj"].agent_command.is_empty());
    }

    #[test]
    fn clearing_removes_only_the_one_asked() {
        let mut user = registry();
        user.set_agent_command("proj", "main", cmd("claude -v"), false)
            .unwrap();
        user.set_agent_command("proj", "main", cmd("claude -v"), true)
            .unwrap();
        user.set_agent_command("proj", "main", None, true).unwrap();
        assert!(user.projects["proj"].next_agent_command.is_empty());
        assert!(user.projects["proj"].agent_command.contains_key("main"));
    }

    #[test]
    fn the_registry_keeps_both_commands_through_a_save() {
        let mut user = registry();
        user.set_agent_command("proj", "main", cmd("claude --model opus"), false)
            .unwrap();
        user.set_agent_command("proj", "alpha", cmd("claude --channels plugin:a@b"), true)
            .unwrap();
        let text = toml::to_string(&user).unwrap();
        let back: crate::UserConfig = toml::from_str(&text).unwrap();
        assert_eq!(
            back.projects["proj"].agent_command,
            user.projects["proj"].agent_command
        );
        assert_eq!(
            back.projects["proj"].next_agent_command,
            user.projects["proj"].next_agent_command
        );
        // An entry without either writes neither table.
        assert!(!toml::to_string(&registry())
            .unwrap()
            .contains("agent_command"));
    }
}
