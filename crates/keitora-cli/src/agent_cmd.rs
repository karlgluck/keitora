//! `keitora config agent-command`: show, set or clear a worktree's own agent launch
//! command, the one every session there starts with, or a one-time one for its next start
//! only. The running app reads it from the registry when it starts the worktree's agent.
//!
//! `keitora config agent-folder`: show, set or clear the folder inside a worktree its
//! agent starts in. The app reads it when it starts, so a change needs a restart.
//!
//! `keitora config resume-text`: show, set or clear the line typed into a worktree's agent
//! after Keitora resumes its session by itself. The running app reads it when it types.

use std::path::Path;

use clap::Args;
use keitora_tasks::{canonical_key, parse_agent_command, AgentCommand, PathRoots, UserConfig};
use serde_json::{json, Value};

use crate::registry;

#[derive(Args, Debug, Clone, PartialEq)]
pub struct AgentCommandArgs {
    /// The project: its registered name or a folder in it (a worktree's folder picks that
    /// worktree). Default: the project of the current folder
    #[arg(long)]
    pub project: Option<String>,
    /// The worktree. Default: the one the folder is in, else the project's main checkout
    #[arg(long)]
    pub worktree: Option<String>,
    /// Only for the worktree's next session start; after it, its own command is back
    #[arg(long)]
    pub next: bool,
    /// Clear the command (with --next, only the one-time command)
    #[arg(long, conflicts_with = "command")]
    pub clear: bool,
    /// The command after `--`: the agent CLI and its arguments, e.g.
    /// `-- claude --channels plugin:name@marketplace`. Keitora still adds its own
    /// autonomy and resume flags
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

#[derive(Args, Debug, Clone, PartialEq)]
pub struct AgentFolderArgs {
    /// The project: its registered name or a folder in it (a worktree's folder picks that
    /// worktree). Default: the project of the current folder
    #[arg(long)]
    pub project: Option<String>,
    /// The worktree. Default: the one the folder is in, else the project's main checkout
    #[arg(long)]
    pub worktree: Option<String>,
    /// Clear the folder: the agent starts in the worktree's own folder again
    #[arg(long, conflicts_with = "folder")]
    pub clear: bool,
    /// The folder inside the worktree, relative to it, e.g. `docs/notes`
    #[arg(value_name = "FOLDER")]
    pub folder: Option<String>,
}

/// `keitora config resume-text`.
#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct ResumeTextArgs {
    /// The project: its registered name or a folder in it (a worktree's folder picks that
    /// worktree). Default: the project of the current folder
    #[arg(long)]
    pub project: Option<String>,
    /// The worktree. Default: the one the folder is in, else the project's main checkout
    #[arg(long)]
    pub worktree: Option<String>,
    /// Clear the text: nothing is typed after a resume
    #[arg(long, conflicts_with = "text")]
    pub clear: bool,
    /// The one line to type, e.g. "/workflow resume". Quote it
    pub text: Option<String>,
}

/// The registry key and worktree named by `project` and `worktree`, `cwd` standing in for
/// a missing folder.
fn locate(
    roots: &PathRoots,
    user: &UserConfig,
    project: Option<&str>,
    worktree: Option<&str>,
    cwd: &Path,
) -> Result<(String, String), String> {
    let (key, found) = match project {
        Some(name) if user.projects.contains_key(name) => (name.to_string(), None),
        Some(folder) => by_folder(roots, user, Path::new(folder))
            .ok_or_else(|| format!("no registered project named or holding {folder}"))?,
        None => by_folder(roots, user, cwd).ok_or_else(|| {
            "the current folder is in no registered project: pass --project".to_string()
        })?,
    };
    let config = registry::project_in(roots, user, &key)
        .ok_or_else(|| format!("{key}: config won't load"))?;
    let pc = config.project_config();
    let wt = match worktree.map(String::from).or(found) {
        Some(wt) => wt,
        None => pc.main_worktree(),
    };
    if !pc.worktrees().contains(&wt) {
        return Err(format!("{key} has no worktree {wt}"));
    }
    Ok((key, wt))
}

/// The project and worktree whose folder holds `folder` (the deepest one).
fn by_folder(
    roots: &PathRoots,
    user: &UserConfig,
    folder: &Path,
) -> Option<(String, Option<String>)> {
    let norm = |p: &Path| {
        keitora_tasks::path_key::normalize_path(
            &canonical_key(p).to_string_lossy(),
            cfg!(windows),
            cfg!(windows),
        )
    };
    let want = norm(folder);
    let mut best: Option<(usize, String, String)> = None;
    for key in user.projects.keys() {
        let Some(config) = registry::project_in(roots, user, key) else {
            continue;
        };
        for wt in &config.worktrees {
            let Ok(path) = config.worktree_path(wt) else {
                continue;
            };
            let path = norm(&path);
            if keitora_tasks::path_key::is_within(&want, &path)
                && best.as_ref().is_none_or(|(len, ..)| path.len() > *len)
            {
                best = Some((path.len(), key.clone(), wt.clone()));
            }
        }
    }
    if let Some((_, key, wt)) = best {
        return Some((key, Some(wt)));
    }
    let root = user.project_ref_by_root(folder)?;
    let key = registry::key_of(user, &root.path)?;
    Some((key, None))
}

/// Show, set or clear the command `args` names in the registry at `roots`; gives the JSON
/// answer and its human text.
pub fn run(
    roots: &PathRoots,
    args: &AgentCommandArgs,
    cwd: &Path,
) -> Result<(Value, String), String> {
    let registry = roots.registry_path();
    let user = UserConfig::load_from(&registry).map_err(|e| e.to_string())?;
    let (key, wt) = locate(
        roots,
        &user,
        args.project.as_deref(),
        args.worktree.as_deref(),
        cwd,
    )?;
    let which = if args.next { "next-start" } else { "own" };
    let command = match (args.clear, args.command.is_empty()) {
        (true, _) => Some(None),
        (false, false) => Some(Some(parse_agent_command(&args.command)?)),
        (false, true) => None,
    };
    if let Some(command) = command {
        let shown = command.as_ref().map(AgentCommand::display);
        UserConfig::try_update_at(&registry, |u| {
            u.set_agent_command(&key, &wt, command, args.next)
        })
        .map_err(|e| e.to_string())??;
        let text = match &shown {
            Some(c) if args.next => format!("  {key}/{wt}: its next session starts with `{c}`"),
            Some(c) => format!("  {key}/{wt}: its sessions start with `{c}`"),
            None => format!("  {key}/{wt}: {which} launch command cleared"),
        };
        let v = json!({ "ok": true, "project": key, "worktree": wt, "next": args.next, "command": shown });
        return Ok((v, text));
    }
    let pref = &user.projects[&key];
    let own = pref.agent_command.get(&wt).map(AgentCommand::display);
    let next = pref.next_agent_command.get(&wt).map(AgentCommand::display);
    let text = format!(
        "  {key}/{wt}\n    own:        {}\n    next start: {}",
        own.as_deref().unwrap_or("(none)"),
        next.as_deref().unwrap_or("(none)")
    );
    let v = json!({ "project": key, "worktree": wt, "command": own, "next_command": next });
    Ok((v, text))
}

/// Show, set or clear the start folder `args` names in the registry at `roots`; gives the
/// JSON answer and its human text. A folder that is not there inside the worktree is
/// refused: the lane would have nowhere to start.
pub fn run_folder(
    roots: &PathRoots,
    args: &AgentFolderArgs,
    cwd: &Path,
) -> Result<(Value, String), String> {
    let registry = roots.registry_path();
    let user = UserConfig::load_from(&registry).map_err(|e| e.to_string())?;
    let (key, wt) = locate(
        roots,
        &user,
        args.project.as_deref(),
        args.worktree.as_deref(),
        cwd,
    )?;
    if !args.clear && args.folder.is_none() {
        let folder = user.projects[&key].agent_folder.get(&wt);
        let text = format!(
            "  {key}/{wt}\n    agent starts in: {}",
            folder.map_or("(the worktree's own folder)", String::as_str)
        );
        let v = json!({ "project": key, "worktree": wt, "folder": folder });
        return Ok((v, text));
    }
    if let Some(folder) = args.folder.as_deref() {
        let kept = keitora_tasks::check_agent_folder(folder)?;
        let root = registry::project_in(roots, &user, &key)
            .ok_or_else(|| format!("{key}: config won't load"))?
            .worktree_path(&wt)
            .map_err(|e| e.to_string())?;
        let dir = kept.split('/').fold(root.clone(), |d, part| d.join(part));
        if !dir.is_dir() {
            return Err(format!("{} has no folder {kept}", root.display()));
        }
    }
    let kept = UserConfig::try_update_at(&registry, |u| {
        u.set_agent_folder(&key, &wt, args.folder.as_deref())
    })
    .map_err(|e| e.to_string())??;
    let text = match &kept {
        Some(f) => {
            format!("  {key}/{wt}: its agent starts in {f} (restart Keitora for it to take effect)")
        }
        None => format!(
            "  {key}/{wt}: its agent starts in the worktree's own folder (restart Keitora for \
             it to take effect)"
        ),
    };
    let v = json!({ "ok": true, "project": key, "worktree": wt, "folder": kept });
    Ok((v, text))
}

/// Show, set or clear the line typed into the worktree `args` names once Keitora has
/// resumed its session by itself, in the registry at `roots`; gives the JSON answer and its
/// human text.
pub fn run_resume_text(
    roots: &PathRoots,
    args: &ResumeTextArgs,
    cwd: &Path,
) -> Result<(Value, String), String> {
    let registry = roots.registry_path();
    let user = UserConfig::load_from(&registry).map_err(|e| e.to_string())?;
    let (key, wt) = locate(
        roots,
        &user,
        args.project.as_deref(),
        args.worktree.as_deref(),
        cwd,
    )?;
    if !args.clear && args.text.is_none() {
        let text = user.projects[&key].resume_text.get(&wt);
        let shown = format!(
            "  {key}/{wt}\n    typed after a resume: {}",
            text.map_or("(nothing)", String::as_str)
        );
        let v = json!({ "project": key, "worktree": wt, "text": text });
        return Ok((v, shown));
    }
    let kept = UserConfig::try_update_at(&registry, |u| {
        u.set_resume_text(&key, &wt, args.text.as_deref())
    })
    .map_err(|e| e.to_string())??;
    let shown = match &kept {
        Some(t) => {
            format!("  {key}/{wt}: after Keitora resumes its session by itself, it types: {t}")
        }
        None => format!("  {key}/{wt}: nothing is typed after a resume"),
    };
    let v = json!({ "ok": true, "project": key, "worktree": wt, "text": kept });
    Ok((v, shown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_tasks::{CliKind, TempRoots};

    /// A registry under temp roots with `proj`, a file-less project in its own folder.
    fn setup() -> (TempRoots, tempfile::TempDir) {
        let env = TempRoots::new();
        let dir = tempfile::tempdir().unwrap();
        let mut user = UserConfig::default();
        user.register("proj", dir.path().to_path_buf());
        #[allow(clippy::disallowed_methods)] // a test's own registry
        user.save_to(&env.registry_path()).unwrap();
        (env, dir)
    }

    fn args(project: Option<&str>, next: bool, clear: bool, command: &str) -> AgentCommandArgs {
        AgentCommandArgs {
            project: project.map(String::from),
            worktree: None,
            next,
            clear,
            command: command
                .split(' ')
                .filter(|w| !w.is_empty())
                .map(String::from)
                .collect(),
        }
    }

    fn main_of(env: &TempRoots) -> String {
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        registry::project_in(env, &user, "proj")
            .unwrap()
            .project_config()
            .main_worktree()
    }

    #[test]
    fn the_next_start_command_is_set_for_the_projects_folder() {
        let (env, dir) = setup();
        let folder = dir.path().to_string_lossy().to_string();
        let a = args(
            Some(&folder),
            true,
            false,
            "claude --channels plugin:discord@claude-plugins-official",
        );
        let (v, text) = run(&env, &a, Path::new("/nowhere")).unwrap();
        let main = main_of(&env);
        assert_eq!(v["worktree"], main.as_str());
        assert!(text.contains("next session starts with"), "{text}");
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        let c = &user.projects["proj"].next_agent_command[&main];
        assert_eq!(c.cli, CliKind::Claude);
        assert_eq!(
            c.args,
            ["--channels", "plugin:discord@claude-plugins-official"]
        );
        assert!(user.projects["proj"].agent_command.is_empty());
    }

    #[test]
    fn the_current_folder_names_the_project_and_show_reads_both() {
        let (env, dir) = setup();
        run(
            &env,
            &args(None, false, false, "claude --model opus"),
            dir.path(),
        )
        .unwrap();
        let (v, text) = run(&env, &args(None, false, false, ""), dir.path()).unwrap();
        assert_eq!(v["command"], "claude --model opus");
        assert_eq!(v["next_command"], Value::Null);
        assert!(text.contains("claude --model opus"), "{text}");
        run(&env, &args(Some("proj"), false, true, ""), dir.path()).unwrap();
        let (v, _) = run(&env, &args(Some("proj"), false, false, ""), dir.path()).unwrap();
        assert_eq!(v["command"], Value::Null);
    }

    fn folder_args(project: Option<&str>, clear: bool, folder: Option<&str>) -> AgentFolderArgs {
        AgentFolderArgs {
            project: project.map(String::from),
            worktree: None,
            clear,
            folder: folder.map(String::from),
        }
    }

    #[test]
    fn a_start_folder_is_set_shown_and_cleared() {
        let (env, dir) = setup();
        std::fs::create_dir_all(dir.path().join("docs").join("notes")).unwrap();
        let main = main_of(&env);
        let (v, text) = run_folder(
            &env,
            &folder_args(None, false, Some("docs\\notes")),
            dir.path(),
        )
        .unwrap();
        assert_eq!(v["folder"], "docs/notes");
        assert!(text.contains("starts in docs/notes"), "{text}");
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        assert_eq!(user.projects["proj"].agent_folder[&main], "docs/notes");
        assert_eq!(
            user.projects["proj"].agent_dir(&main, dir.path()),
            dir.path().join("docs").join("notes")
        );
        let (v, _) = run_folder(&env, &folder_args(Some("proj"), false, None), dir.path()).unwrap();
        assert_eq!(v["folder"], "docs/notes");
        run_folder(&env, &folder_args(Some("proj"), true, None), dir.path()).unwrap();
        let (v, text) =
            run_folder(&env, &folder_args(Some("proj"), false, None), dir.path()).unwrap();
        assert_eq!(v["folder"], Value::Null);
        assert!(text.contains("the worktree's own folder"), "{text}");
    }

    #[test]
    fn a_resume_text_is_set_shown_and_cleared_and_a_bad_one_is_refused() {
        let (env, dir) = setup();
        let main = main_of(&env);
        let args = |clear: bool, text: Option<&str>| ResumeTextArgs {
            project: Some("proj".into()),
            worktree: None,
            clear,
            text: text.map(String::from),
        };
        let (v, text) =
            run_resume_text(&env, &args(false, Some(" /workflow resume ")), dir.path()).unwrap();
        assert_eq!(v["text"], "/workflow resume");
        assert!(text.contains("it types: /workflow resume"), "{text}");
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        assert_eq!(user.projects["proj"].resume_text[&main], "/workflow resume");
        let (v, _) = run_resume_text(&env, &args(false, None), dir.path()).unwrap();
        assert_eq!(v["text"], "/workflow resume");
        // A text that can't be typed is refused, and the one kept stays.
        for bad in ["two\nlines", "-x", "  "] {
            assert!(run_resume_text(&env, &args(false, Some(bad)), dir.path()).is_err());
        }
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        assert_eq!(user.projects["proj"].resume_text[&main], "/workflow resume");
        run_resume_text(&env, &args(true, None), dir.path()).unwrap();
        let (v, text) = run_resume_text(&env, &args(false, None), dir.path()).unwrap();
        assert_eq!(v["text"], Value::Null);
        assert!(text.contains("(nothing)"), "{text}");
    }

    #[test]
    fn a_start_folder_that_is_missing_or_outside_is_refused_and_nothing_is_written() {
        let (env, dir) = setup();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("file.txt"), "").unwrap();
        for bad in ["nowhere", "file.txt", "../docs", "/docs", "docs/.."] {
            let a = folder_args(Some("proj"), false, Some(bad));
            assert!(run_folder(&env, &a, dir.path()).is_err(), "{bad}");
        }
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        assert!(user.projects["proj"].agent_folder.is_empty());
    }

    #[test]
    fn a_bad_command_or_place_is_refused_and_nothing_is_written() {
        let (env, dir) = setup();
        for (a, cwd) in [
            (args(Some("proj"), false, false, "claude a&b"), dir.path()),
            (
                args(Some("proj"), false, false, "claude --resume x"),
                dir.path(),
            ),
            (args(Some("proj"), false, false, "npm start"), dir.path()),
            (args(Some("other-proj"), false, false, "claude"), dir.path()),
            (args(None, false, false, "claude"), Path::new("/nowhere")),
        ] {
            assert!(run(&env, &a, cwd).is_err(), "{a:?}");
        }
        let mut a = args(Some("proj"), false, false, "claude");
        a.worktree = Some("bravo".into());
        assert!(run(&env, &a, dir.path()).is_err());
        let user = UserConfig::load_from(&env.registry_path()).unwrap();
        assert!(user.projects["proj"].agent_command.is_empty());
    }
}
