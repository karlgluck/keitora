//! The live grammar pinned against what `agent_args` really builds, the folders no agent may
//! lie in, and an agent's path on a real disk.

#[cfg(windows)]
use std::ffi::OsString;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

use keitora_core::resume::{agent_args, AgentArgsOpts, ResumeDecision};
use keitora_tasks::CliKind;

use super::*;
use crate::sessions::rules::platform::{MacRules, PlatformRules, WindowsRules};

fn opts(autonomy: bool) -> AgentArgsOpts {
    AgentArgsOpts {
        autonomy,
        hook_trust: true,
    }
}

/// Every line `agent_args` builds for a live lane: each CLI, each decision, autonomy on and
/// off.
fn every_live_line() -> Vec<(CliKind, Vec<String>)> {
    let mut out = Vec::new();
    for cli in CliKind::ALL {
        let id = match cli {
            CliKind::Claude => "0a1B-2c",
            CliKind::Codex => "thr_1",
            CliKind::Antigravity => "0b9e6c3e-1f2a",
        };
        for d in [
            ResumeDecision::Fresh,
            ResumeDecision::Continue,
            ResumeDecision::Resume { cli, id: id.into() },
        ] {
            for autonomy in [false, true] {
                out.push((cli, agent_args(cli, &d, &opts(autonomy))));
            }
        }
    }
    out
}

fn stem_of(cli: CliKind) -> &'static str {
    match cli {
        CliKind::Claude => "claude",
        CliKind::Codex => "codex",
        CliKind::Antigravity => "agy",
    }
}

fn strs(words: &[String]) -> Vec<&str> {
    words.iter().map(String::as_str).collect()
}

fn live_line(exe: &str, words: &[&str]) -> String {
    let mut typed = format!(r#""D:\tools\{exe}""#);
    for w in words {
        typed.push(' ');
        typed.push_str(w);
    }
    typed.push_str(AGENT_EXIT_SUFFIX);
    typed
}

// ---- the grammar ----------------------------------------------------------------

/// The live grammar, pinned against what `agent_args` really builds.
#[test]
fn the_live_grammar_is_exactly_agent_args_words_in_its_order() {
    let id = "0a1B-2c";
    let pinned: Vec<(CliKind, ResumeDecision, bool, Vec<&str>)> = vec![
        (CliKind::Claude, ResumeDecision::Fresh, false, vec![]),
        (
            CliKind::Claude,
            ResumeDecision::Fresh,
            true,
            vec!["--dangerously-skip-permissions"],
        ),
        (
            CliKind::Claude,
            ResumeDecision::Continue,
            true,
            vec!["--dangerously-skip-permissions", "--continue"],
        ),
        (
            CliKind::Claude,
            ResumeDecision::Resume {
                cli: CliKind::Claude,
                id: id.into(),
            },
            true,
            vec!["--dangerously-skip-permissions", "--resume", id],
        ),
        (
            CliKind::Codex,
            ResumeDecision::Fresh,
            false,
            vec![
                "-c",
                "check_for_update_on_startup=false",
                "--dangerously-bypass-hook-trust",
            ],
        ),
        (
            CliKind::Codex,
            ResumeDecision::Continue,
            true,
            vec![
                "-c",
                "check_for_update_on_startup=false",
                "resume",
                "--last",
                "--dangerously-bypass-approvals-and-sandbox",
                "--dangerously-bypass-hook-trust",
            ],
        ),
        (
            CliKind::Codex,
            ResumeDecision::Resume {
                cli: CliKind::Codex,
                id: id.into(),
            },
            false,
            vec![
                "-c",
                "check_for_update_on_startup=false",
                "resume",
                id,
                "--dangerously-bypass-hook-trust",
            ],
        ),
        (CliKind::Antigravity, ResumeDecision::Fresh, false, vec![]),
        (
            CliKind::Antigravity,
            ResumeDecision::Continue,
            false,
            vec!["-c"],
        ),
        (
            CliKind::Antigravity,
            ResumeDecision::Resume {
                cli: CliKind::Antigravity,
                id: id.into(),
            },
            true,
            vec!["--dangerously-skip-permissions", "--conversation", id],
        ),
    ];
    for (cli, d, autonomy, want) in pinned {
        let words = agent_args(cli, &d, &opts(autonomy));
        assert_eq!(strs(&words), want, "{cli:?} {d:?} {autonomy}");
    }
    for (cli, words) in every_live_line() {
        let words = strs(&words);
        assert!(live_tail_ok(stem_of(cli), &words), "{words:?}");
        for exe in [
            format!("{}.exe", stem_of(cli)),
            format!("{}.cmd", stem_of(cli)),
        ] {
            let typed = live_line(&exe, &words);
            assert!(WindowsRules.is_run_line(&typed), "{typed}");
        }
    }
}

#[test]
fn the_live_grammar_takes_a_worktrees_own_words_after_the_line() {
    let own = [
        "--channels",
        "plugin:discord@claude-plugins-official",
        "--x=y/z",
    ];
    for (cli, words) in every_live_line() {
        let mut tail = strs(&words);
        tail.extend(own);
        assert!(live_tail_ok(stem_of(cli), &tail), "{tail:?}");
        let typed = live_line(&format!("{}.cmd", stem_of(cli)), &tail);
        assert!(WindowsRules.is_run_line(&typed), "{typed}");
        let path = format!("/Users/me/bin/{}", stem_of(cli));
        let line = unix_run_line(&path, &tail).unwrap();
        assert!(is_unix_run_line(&line), "{line}");
    }
    // At most the checked count of own words.
    let mut tail = vec!["-v"; keitora_tasks::AGENT_ARGS_MAX + 1];
    assert!(!live_tail_ok("claude", &tail));
    tail.pop();
    assert!(live_tail_ok("claude", &tail));
}

#[test]
fn the_live_grammar_refuses_extra_reordered_and_unknown_words() {
    for (cli, words) in every_live_line() {
        let stem = stem_of(cli);
        let words = strs(&words);
        let mut bad: Vec<Vec<&str>> = Vec::new();
        for i in 0..words.len().saturating_sub(1) {
            if words[i] != words[i + 1] {
                let mut w = words.clone();
                w.swap(i, i + 1);
                bad.push(w);
            }
        }
        // Before the line, no word; after it, never a flag Keitora types itself, nor a
        // word a shell would read (a worktree's own launch words are checked words).
        for extra in ["--x", "x", "--print"] {
            if !words.is_empty() {
                let mut head = vec![extra];
                head.extend(&words);
                bad.push(head);
            }
        }
        for extra in [
            "--dangerously-bypass-hook-trust",
            "--dangerously-skip-permissions",
            "--dangerously-bypass-approvals-and-sandbox",
            "a&b",
            "$x",
            "%x%",
        ] {
            let mut tail = words.clone();
            tail.push(extra);
            bad.push(tail);
        }
        if let Some(last) = words.last().filter(|w| !resume_id(w)) {
            let mut doubled = words.clone();
            doubled.push(last);
            bad.push(doubled);
        }
        if cli == CliKind::Codex {
            // Its last word is the hook trust, which every live Codex line carries.
            bad.push(words[..words.len() - 1].to_vec());
        }
        let real = every_live_line();
        bad.retain(|w| !real.iter().any(|(c, l)| *c == cli && strs(l) == *w));
        for w in &bad {
            assert!(!live_tail_ok(stem, w), "{stem} {w:?}");
            let typed = live_line(&format!("{stem}.exe"), w);
            assert!(!WindowsRules.is_run_line(&typed), "{typed}");
        }
    }
    // Codex never without its update-check words or the hook trust; ids stay safe.
    for w in [
        vec!["--dangerously-bypass-hook-trust"],
        vec!["-c", "check_for_update_on_startup=false"],
        vec![
            "-c",
            "check_for_update_on_startup=true",
            "--dangerously-bypass-hook-trust",
        ],
        vec![
            "-c",
            "check_for_update_on_startup=false",
            "resume",
            "-x",
            "--dangerously-bypass-hook-trust",
        ],
    ] {
        assert!(!live_tail_ok("codex", &w), "{w:?}");
    }
    assert!(!live_tail_ok("claude", &["--resume", "a.b"]));
    // Antigravity never takes another CLI's resume words, nor a Codex flag.
    for w in [
        vec!["--continue"],
        vec!["--resume", "abc"],
        vec!["resume", "--last"],
        vec!["--dangerously-bypass-hook-trust"],
        vec!["--conversation", "a.b"],
        vec!["--conversation"],
    ] {
        assert!(!live_tail_ok("agy", &w), "{w:?}");
    }
    // Any other stem takes nothing on a live lane, not even an empty tail.
    for stem in ["node", "keitora-fake-agent", "antigravity", "gemini"] {
        assert!(!live_tail_ok(stem, &[]), "{stem}");
    }
    for exe in ["node.exe", "claude", "claude.ps1"] {
        let typed = live_line(exe, &[]);
        assert!(!WindowsRules.is_run_line(&typed), "{typed}");
    }
    // A batch shim, `.cmd` or `.bat`, takes its CLI's words.
    for exe in ["claude.cmd", "claude.bat"] {
        let typed = live_line(exe, &["--continue"]);
        assert!(WindowsRules.is_run_line(&typed), "{typed}");
    }
}

// ---- the folders ------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn the_forbidden_folders_are_the_run_s_the_build_s_the_app_s_and_the_live_homes() {
    let data = Path::new(r"D:\scratch\data");
    let want = [
        data.join(keitora_core::run::SERVER_DIR),
        data.to_path_buf(),
        PathBuf::from(r"C:\Program Files\Keitora\herdr"),
        PathBuf::from(r"D:\scratch\app"),
        PathBuf::from(r"C:\Users\x\.keitora"),
        PathBuf::from(r"C:\Users\x\.herdr"),
    ];
    assert_eq!(
        live_agent_forbidden(
            Flavor::Windows,
            data,
            Some(Path::new(
                r"C:\Program Files\Keitora\herdr\keitora-herdr.exe"
            )),
            Some(Path::new(r"D:\scratch\app")),
            Some(Path::new(r"C:\Users\x")),
        ),
        want
    );
    // With nothing but the data folder known, only it and its server folder.
    assert_eq!(
        live_agent_forbidden(Flavor::Windows, data, None, None, None),
        want[..2]
    );
}

/// A scratch folder with a `tools` folder of CLIs, a data folder and an app folder, and the
/// folders no agent may lie in there.
#[cfg(windows)]
struct Disk {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    forbidden: Vec<PathBuf>,
}

#[cfg(windows)]
impl Disk {
    fn new() -> Disk {
        let tmp = tempfile::tempdir().unwrap();
        let root = keitora_terminal::text::resolve_path(tmp.path());
        let tools = root.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        for name in [
            "claude.exe",
            "codex.cmd",
            "codex.exe",
            "claude.bat",
            "agy.exe",
            "claude.ps1",
            "claude",
            "node.exe",
        ] {
            std::fs::write(tools.join(name), "").unwrap();
        }
        let forbidden = live_agent_forbidden(
            Flavor::Windows,
            &root.join("data"),
            Some(&root.join("build").join("keitora-herdr.exe")),
            Some(&root.join("app")),
            Some(&root.join("user")),
        );
        Disk {
            _tmp: tmp,
            root,
            forbidden,
        }
    }

    fn tool(&self, name: &str) -> PathBuf {
        self.root.join("tools").join(name)
    }

    fn vet(&self, exe: &Path) -> Result<String, String> {
        vet_live_agent(Flavor::Windows, &LIVE_AGENT_STEMS, exe, &self.forbidden)
            .map(|a| a.path.to_string())
    }
}

/// The agent CLIs' own homes are no forbidden folder: a Claude installed at
/// `~/.claude/local/claude.exe` (where discovery looks) passes, and one in the run's data
/// folder is still refused.
#[cfg(windows)]
#[test]
fn a_claude_in_its_own_home_passes_and_one_in_the_data_folder_does_not() {
    let d = Disk::new();
    let local = d.root.join("user").join(".claude").join("local");
    let data = d.root.join("data");
    for dir in [&local, &data] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("claude.exe"), "").unwrap();
    }
    let exe = local.join("claude.exe");
    assert_eq!(d.vet(&exe), Ok(exe.display().to_string()));
    let why = d.vet(&data.join("claude.exe")).unwrap_err();
    assert!(why.contains("which holds no user CLI"), "{why}");
}

#[cfg(windows)]
#[test]
fn a_live_agent_path_is_an_existing_cli_outside_every_forbidden_folder() {
    let d = Disk::new();
    for ok in [
        "claude.exe",
        "codex.cmd",
        "codex.exe",
        "claude.bat",
        "agy.exe",
    ] {
        let exe = d.tool(ok);
        assert_eq!(d.vet(&exe), Ok(exe.display().to_string()), "{ok}");
    }
    // In a forbidden folder (each made real, so only the folder refuses it).
    let mut inside = Vec::new();
    for dir in [
        d.root.join("data"),
        d.root.join("data").join(keitora_core::run::SERVER_DIR),
        d.root.join("app"),
        d.root.join("build"),
        d.root.join("user").join(".keitora"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("claude.exe");
        std::fs::write(&exe, "").unwrap();
        inside.push(exe);
    }
    let tools = d.root.join("tools").display().to_string();
    let mut bad: Vec<(String, PathBuf)> = vec![
        (
            "a missing file".into(),
            d.tool("missing").join("claude.exe"),
        ),
        ("a .ps1".into(), d.tool("claude.ps1")),
        ("no extension".into(), d.tool("claude")),
        ("another program".into(), d.tool("node.exe")),
        ("a folder".into(), d.root.join("tools")),
        ("relative".into(), PathBuf::from(r"tools\claude.exe")),
        ("UNC".into(), PathBuf::from(r"\\srv\share\claude.exe")),
        (
            "a dot part".into(),
            PathBuf::from(format!(r"{tools}\..\tools\claude.exe")),
        ),
        ("a `;`".into(), PathBuf::from(r"D:\a;b\claude.exe")),
    ];
    for c in AGENT_METACHARS {
        bad.push((
            format!("{c}"),
            PathBuf::from(format!(r"D:\a{c}b\claude.exe")),
        ));
    }
    bad.extend(
        inside
            .into_iter()
            .map(|p| ("a forbidden folder".to_string(), p)),
    );
    for (what, exe) in bad {
        assert!(d.vet(&exe).is_err(), "{what}: {}", exe.display());
    }
}

// ---- the path --------------------------------------------------------------------

/// A server `PATH` that isn't all UTF-8 (an entry holding a lone surrogate) keeps every
/// other entry: the pane still finds the system's programs, and only the entry that can't
/// be written is left out.
#[cfg(windows)]
#[test]
fn an_agent_pane_keeps_the_system_path_when_one_entry_is_not_utf8() {
    use std::os::windows::ffi::OsStringExt;
    let mut wide: Vec<u16> = r"C:\Windows\System32;D:\odd".encode_utf16().collect();
    wide.push(0xD800);
    wide.extend(r";C:\Windows".encode_utf16());
    let base = OsString::from_wide(&wide);
    assert!(base.to_str().is_none(), "not UTF-8");
    assert_eq!(
        agent_pane_path(Flavor::Windows, r"D:\tools", Some(&base)),
        r"D:\tools;C:\Windows\System32;C:\Windows"
    );
}

#[test]
fn the_managed_cli_folder_follows_the_rules_it_is_judged_by() {
    let get = |rules: &dyn PlatformRules, dir: &'static str| {
        CliDir::new(move || Some(PathBuf::from(dir)))
            .get(rules)
            .map(str::to_string)
    };
    let posix = "/opt/keitora/bin";
    let drive = r"C:\keitora\bin";
    assert_eq!(get(&MacRules, posix).as_deref(), Some(posix));
    assert_eq!(get(&WindowsRules, posix), None);
    assert_eq!(get(&WindowsRules, drive).as_deref(), Some(drive));
    assert_eq!(get(&MacRules, drive), None);
}
