//! The project's file a file dispatch points at, read from git.
//!
//! A file dispatch names a file by where it is committed, so the lane that reads it sees
//! exactly what the sender wrote: the file must be tracked and have no change that is not
//! committed. Keitora reads the file's place and the commit; it never writes either.

use std::path::Path;

use crate::dispatch::{check_dispatch_id, dispatch_id_of};
use crate::git::git_in;
use crate::model::TaskSource;

fn git_line(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_in(dir)
        .args(args)
        .output()
        .map_err(|e| format!("couldn't run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The source of a dispatch of `file` (a path as the caller wrote it, absolute or relative
/// to the current folder), called `dispatch_id` or, with none given, by the file's name.
/// Refused unless the file is committed as it stands.
pub fn source_of(file: &Path, dispatch_id: Option<&str>) -> Result<TaskSource, String> {
    let shown = file.display();
    if !file.is_file() {
        return Err(format!("{shown} is not a file"));
    }
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{shown} has no readable name"))?;
    let dir = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let tracked = git_line(
        dir,
        &["ls-files", "--full-name", "--error-unmatch", "--", name],
    )
    .map_err(|_| format!("{shown} is not a committed file of a git repository; commit it first"))?;
    let changed = git_line(dir, &["status", "--porcelain", "--", name])
        .map_err(|e| format!("couldn't read the state of {shown}: {e}"))?;
    if !changed.is_empty() {
        return Err(format!(
            "{shown} has changes that are not committed; commit them first, so the lane reads what you wrote"
        ));
    }
    let commit = git_line(dir, &["rev-parse", "HEAD"])
        .map_err(|e| format!("couldn't read the commit {shown} is at: {e}"))?;
    let dispatch_id = match dispatch_id {
        Some(id) => check_dispatch_id(id)?,
        None => check_dispatch_id(&dispatch_id_of(&tracked))
            .map_err(|e| format!("{e}; name one with --id"))?,
    };
    Ok(TaskSource {
        file: tracked,
        commit,
        dispatch_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = git_in(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["config", "user.email", "user@example.com"]);
        git(dir.path(), &["config", "user.name", "Alice"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    #[test]
    fn a_committed_file_gives_its_place_its_commit_and_an_id() {
        let dir = repo();
        let folder = dir.path().join("work").join("dispatches");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("stage-2.alpha.md");
        std::fs::write(&file, "do the thing\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "add a dispatch"]);
        let head = git_line(dir.path(), &["rev-parse", "HEAD"]).unwrap();

        let source = source_of(&file, None).unwrap();
        assert_eq!(source.file, "work/dispatches/stage-2.alpha.md");
        assert_eq!(source.commit, head);
        assert_eq!(source.dispatch_id, "stage-2.alpha");
        // A named id wins; a bad one is refused.
        let named = source_of(&file, Some(" d-7 ")).unwrap();
        assert_eq!(named.dispatch_id, "d-7");
        assert!(source_of(&file, Some("two words")).is_err());
    }

    #[test]
    fn a_file_that_is_not_committed_as_it_stands_is_refused() {
        let dir = repo();
        let file = dir.path().join("plan.md");
        std::fs::write(&file, "one\n").unwrap();
        // Never added.
        let e = source_of(&file, None).unwrap_err();
        assert!(e.contains("commit it first"), "{e}");
        git(dir.path(), &["add", "."]);
        // Added, not committed.
        let e = source_of(&file, None).unwrap_err();
        assert!(e.contains("not committed"), "{e}");
        git(dir.path(), &["commit", "-q", "-m", "add"]);
        assert!(source_of(&file, None).is_ok());
        // Changed since.
        std::fs::write(&file, "two\n").unwrap();
        let e = source_of(&file, None).unwrap_err();
        assert!(e.contains("not committed"), "{e}");
        // Not a file at all, or outside any repository.
        assert!(source_of(&dir.path().join("missing.md"), None).is_err());
        let loose = tempfile::tempdir().unwrap();
        let alone = loose.path().join("a.md");
        std::fs::write(&alone, "x").unwrap();
        // A temp folder may itself sit inside a repository on some machines; only assert
        // when it does not.
        if git_line(loose.path(), &["rev-parse", "--show-toplevel"]).is_err() {
            assert!(source_of(&alone, None).is_err());
        }
    }
}
