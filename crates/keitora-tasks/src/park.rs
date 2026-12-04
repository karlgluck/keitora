//! Park a worktree once its task's pull request is merged: switch it to its parking
//! branch (`llm/<user>/<worktree>-parking`) at the latest base branch, as the `/park`
//! command does by hand — but only when nothing would be lost. A worktree that has
//! moved on (another branch, uncommitted changes, or commits the PR doesn't have) is
//! left alone and the reason reported.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::ProjectConfig;

/// A merged PR's head, as `gh pr view` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPr {
    pub head_branch: String,
    pub head_oid: String,
}

/// What parking a worktree did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ParkOutcome {
    /// The worktree now sits on `branch` at the base branch's tip.
    Parked { branch: String },
    /// The worktree was left as it was, for `reason`.
    Skipped { reason: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    state: String,
    head_ref_name: String,
    head_ref_oid: String,
}

/// Read `gh pr view --json state,headRefName,headRefOid`: the PR's head when it is
/// merged, `None` when it isn't.
pub fn merged_pr_from_json(json: &str) -> Result<Option<MergedPr>, String> {
    let v: PrView = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok((v.state == "MERGED").then_some(MergedPr {
        head_branch: v.head_ref_name,
        head_oid: v.head_ref_oid,
    }))
}

/// Look up the PR at `url` with `gh`: its head when merged, `None` when not.
pub async fn merged_pr(url: &str) -> Result<Option<MergedPr>, String> {
    let out = crate::github::transport::gh_command()
        .args(["pr", "view", url, "--json", "state,headRefName,headRefOid"])
        .output()
        .await
        .map_err(|e| format!("could not run gh: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    merged_pr_from_json(&String::from_utf8_lossy(&out.stdout))
}

/// [`merged_pr`] for a caller off any async runtime (the app's backend thread): it runs on
/// a runtime of its own.
pub fn merged_pr_blocking(url: &str) -> Result<Option<MergedPr>, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("could not start a runtime for gh: {e}"))?
        .block_on(merged_pr(url))
}

/// The parking branch `/park` uses for the worktree at `dir`:
/// `llm/<user>/<worktree folder, lowercased>-parking`.
pub fn parking_branch(user_slug: &str, dir: &Path) -> String {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    format!("llm/{user_slug}/{name}-parking")
}

/// The ref a parked worktree starts from: the project's base branch, as its
/// `origin/` remote-tracking ref when there is one, so parking lands on the latest
/// fetched tip rather than a stale local branch.
pub fn park_base(pc: &ProjectConfig) -> Result<String, String> {
    let base = crate::discovery::resolve_base_branch(pc).map_err(|e| e.to_string())?;
    if base.starts_with("origin/") {
        return Ok(base);
    }
    let remote = format!("origin/{base}");
    let exists = crate::git::git_in(&pc.root)
        .args(["rev-parse", "--verify", "--quiet", &remote])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    Ok(if exists { remote } else { base })
}

/// Park `worktree` of `pc` after `pr` merged: [`park_worktree`] on its parking branch
/// at [`park_base`]. A worktree the project doesn't configure is left alone.
pub fn park_project_worktree(
    pc: &ProjectConfig,
    worktree: &str,
    pr: &MergedPr,
) -> Result<ParkOutcome, String> {
    if !pc.worktrees().iter().any(|w| w == worktree) {
        return Ok(ParkOutcome::Skipped {
            reason: format!("{worktree} is not a worktree of this project"),
        });
    }
    let dir = pc.worktree_path(worktree);
    let parking = parking_branch(&crate::config::git_user_slug(), &dir);
    park_worktree(&dir, pr, &park_base(pc)?, &parking)
}

/// Run git in `dir`, returning trimmed stdout, or stderr as the error.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = crate::git::git_command()
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Park the worktree at `dir` on `parking` at `base`, if it is still on `pr`'s head
/// branch, clean, and holds nothing past the PR's head. Origin is fetched first, so
/// `base` is its latest tip (a fetch that fails leaves the worktree alone).
pub fn park_worktree(
    dir: &Path,
    pr: &MergedPr,
    base: &str,
    parking: &str,
) -> Result<ParkOutcome, String> {
    let skip = |reason: String| Ok(ParkOutcome::Skipped { reason });
    if !dir.is_dir() {
        return skip(format!("{} is not a folder", dir.display()));
    }
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).unwrap_or_default();
    if branch != pr.head_branch {
        let on = if branch.is_empty() {
            "a detached HEAD".to_string()
        } else {
            branch
        };
        return skip(format!("it is on {on}, not the PR's {}", pr.head_branch));
    }
    if !git(dir, &["status", "--porcelain"])?.is_empty() {
        return skip("it has uncommitted changes".to_string());
    }
    if let Err(e) = git(dir, &["fetch", "--quiet", "origin"]) {
        return skip(format!("git fetch failed: {e}"));
    }
    // Everything on the branch must be in the PR: HEAD is the PR's head or behind it.
    let head = git(dir, &["rev-parse", "HEAD"])?;
    if head != pr.head_oid
        && git(dir, &["merge-base", "--is-ancestor", "HEAD", &pr.head_oid]).is_err()
    {
        return skip("it has commits the merged PR doesn't".to_string());
    }
    git(dir, &["checkout", "--quiet", "-B", parking, base])?;
    Ok(ParkOutcome::Parked {
        branch: parking.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn run(dir: &Path, args: &[&str]) -> String {
        git(dir, args).unwrap_or_else(|e| panic!("git {args:?} failed: {e}"))
    }

    fn identity(dir: &Path) {
        run(dir, &["config", "user.name", "Test User"]);
        run(dir, &["config", "user.email", "test@example.com"]);
        run(dir, &["config", "commit.gpgsign", "false"]);
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", "."]);
        run(dir, &["commit", "-q", "-m", file]);
        run(dir, &["rev-parse", "HEAD"])
    }

    /// An `origin` repo on `main`, and a clone `alpha` on the pushed branch `feat`
    /// whose tip is the PR's head. Main has since moved on (the merge).
    fn setup() -> (TempDir, PathBuf, PathBuf, MergedPr) {
        let tmp = TempDir::new().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        identity(&origin);
        commit(&origin, "a");
        run(tmp.path(), &["clone", "-q", "origin", "alpha"]);
        let alpha = tmp.path().join("alpha");
        identity(&alpha);
        run(&alpha, &["checkout", "-q", "-b", "feat"]);
        let head = commit(&alpha, "b");
        run(&alpha, &["push", "-q", "origin", "feat"]);
        commit(&origin, "merged");
        let pr = MergedPr {
            head_branch: "feat".into(),
            head_oid: head,
        };
        (tmp, origin, alpha, pr)
    }

    const PARK: &str = "llm/me/alpha-parking";

    #[test]
    fn parks_a_clean_worktree_still_on_the_prs_branch() {
        let (_tmp, origin, alpha, pr) = setup();
        let got = park_worktree(&alpha, &pr, "origin/main", PARK).unwrap();
        assert_eq!(
            got,
            ParkOutcome::Parked {
                branch: PARK.into()
            }
        );
        assert_eq!(run(&alpha, &["symbolic-ref", "--short", "HEAD"]), PARK);
        // At the merged tip, fetched first.
        assert_eq!(
            run(&alpha, &["rev-parse", "HEAD"]),
            run(&origin, &["rev-parse", "main"])
        );
        // Parking again resets the existing parking branch.
        run(&alpha, &["checkout", "-q", "feat"]);
        assert!(matches!(
            park_worktree(&alpha, &pr, "origin/main", PARK).unwrap(),
            ParkOutcome::Parked { .. }
        ));
    }

    #[test]
    fn leaves_a_worktree_on_another_branch() {
        let (_tmp, _origin, alpha, pr) = setup();
        run(&alpha, &["checkout", "-q", "-b", "next"]);
        let got = park_worktree(&alpha, &pr, "origin/main", PARK).unwrap();
        assert!(matches!(got, ParkOutcome::Skipped { ref reason } if reason.contains("next")));
        assert_eq!(run(&alpha, &["symbolic-ref", "--short", "HEAD"]), "next");
    }

    #[test]
    fn leaves_a_worktree_with_uncommitted_changes() {
        let (_tmp, _origin, alpha, pr) = setup();
        std::fs::write(alpha.join("wip"), "x").unwrap();
        let got = park_worktree(&alpha, &pr, "origin/main", PARK).unwrap();
        assert!(
            matches!(got, ParkOutcome::Skipped { ref reason } if reason.contains("uncommitted"))
        );
        assert_eq!(run(&alpha, &["symbolic-ref", "--short", "HEAD"]), "feat");
    }

    #[test]
    fn leaves_a_worktree_with_commits_past_the_prs_head() {
        let (_tmp, _origin, alpha, pr) = setup();
        commit(&alpha, "c");
        let got = park_worktree(&alpha, &pr, "origin/main", PARK).unwrap();
        assert!(matches!(got, ParkOutcome::Skipped { ref reason } if reason.contains("commits")));
        assert_eq!(run(&alpha, &["symbolic-ref", "--short", "HEAD"]), "feat");
    }

    #[test]
    fn parks_a_worktree_behind_the_prs_head() {
        let (_tmp, _origin, alpha, mut pr) = setup();
        // The PR got one more commit (pushed from elsewhere) after this checkout.
        pr.head_oid = {
            let other = alpha.parent().unwrap().join("bravo");
            run(
                alpha.parent().unwrap(),
                &["clone", "-q", "-b", "feat", "origin", "bravo"],
            );
            identity(&other);
            let oid = commit(&other, "c");
            run(&other, &["push", "-q", "origin", "feat"]);
            oid
        };
        assert!(matches!(
            park_worktree(&alpha, &pr, "origin/main", PARK).unwrap(),
            ParkOutcome::Parked { .. }
        ));
    }

    #[test]
    fn parking_branch_follows_the_park_command() {
        assert_eq!(
            parking_branch("me", Path::new("/w/Alpha")),
            "llm/me/alpha-parking"
        );
    }

    #[test]
    fn reads_merged_and_open_prs() {
        let merged = r#"{"state":"MERGED","headRefName":"feat","headRefOid":"abc"}"#;
        assert_eq!(
            merged_pr_from_json(merged).unwrap(),
            Some(MergedPr {
                head_branch: "feat".into(),
                head_oid: "abc".into()
            })
        );
        let open = r#"{"state":"OPEN","headRefName":"feat","headRefOid":"abc"}"#;
        assert_eq!(merged_pr_from_json(open).unwrap(), None);
        assert!(merged_pr_from_json("nope").is_err());
    }
}
