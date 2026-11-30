//! The live state of a task's pull request, read through `gh`, for Ready cards waiting
//! on a merge or a CI playtest: where the PR stands in getting merged, and whether the
//! build from its latest `[ci]` push is available yet.

use serde::{Deserialize, Serialize};

/// One PR's state as the board shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrStatus {
    pub url: String,
    /// `merged`, `closed`, `queued`, `conflicted`, `tests_failing`, `tests_running` or
    /// `ready_to_merge`.
    pub merge: &'static str,
    /// The latest `[ci]` push's build: `building`, `build_available`, `build_failed`,
    /// or `no_ci_push` when no commit title carries `[ci]`.
    pub ci: &'static str,
}

/// `(owner, repo, number)` of a `https://github.com/<owner>/<repo>/pull/<n>` URL.
pub fn parse_pr_url(url: &str) -> Option<(String, String, u64)> {
    let rest = url.trim().strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    if parts.next()? != "pull" {
        return None;
    }
    let number = parts.next()?.split(['#', '?']).next()?.parse().ok()?;
    Some((owner.to_string(), repo.to_string(), number))
}

/// The GraphQL query [`fetch`] runs; [`from_json`] reads its result.
const QUERY: &str = "query($owner:String!,$repo:String!,$number:Int!){\
repository(owner:$owner,name:$repo){pullRequest(number:$number){\
state mergeable isInMergeQueue \
commits(last:50){nodes{commit{messageHeadline statusCheckRollup{state}}}}}}}";

#[derive(Deserialize)]
struct Response {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: Option<PullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    state: String,
    mergeable: String,
    #[serde(default)]
    is_in_merge_queue: bool,
    commits: Commits,
}

#[derive(Deserialize)]
struct Commits {
    nodes: Vec<CommitNode>,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: Commit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    message_headline: String,
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    state: String,
}

fn rollup(c: &Commit) -> Option<&str> {
    c.status_check_rollup.as_ref().map(|r| r.state.as_str())
}

fn merge_state(pr: &PullRequest) -> &'static str {
    let head = pr.commits.nodes.last().and_then(|n| rollup(&n.commit));
    match pr.state.as_str() {
        "MERGED" => return "merged",
        "CLOSED" => return "closed",
        _ => {}
    }
    if pr.is_in_merge_queue {
        "queued"
    } else if pr.mergeable == "CONFLICTING" {
        "conflicted"
    } else {
        match head {
            Some("FAILURE" | "ERROR") => "tests_failing",
            Some("PENDING" | "EXPECTED") => "tests_running",
            _ => "ready_to_merge",
        }
    }
}

fn ci_state(pr: &PullRequest) -> &'static str {
    let latest = pr
        .commits
        .nodes
        .iter()
        .rev()
        .find(|n| n.commit.message_headline.to_lowercase().contains("[ci]"));
    match latest.map(|n| rollup(&n.commit)) {
        None => "no_ci_push",
        Some(Some("SUCCESS")) => "build_available",
        Some(Some("FAILURE" | "ERROR")) => "build_failed",
        Some(_) => "building",
    }
}

/// Read [`QUERY`]'s JSON result for `url`.
pub fn from_json(url: &str, json: &str) -> Result<PrStatus, String> {
    let resp: Response = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let pr = resp
        .data
        .repository
        .and_then(|r| r.pull_request)
        .ok_or_else(|| format!("no pull request at {url}"))?;
    Ok(PrStatus {
        url: url.to_string(),
        merge: merge_state(&pr),
        ci: ci_state(&pr),
    })
}

/// Look up the PR at `url` with `gh api graphql` (which carries `gh`'s own auth).
pub async fn fetch(url: &str) -> Result<PrStatus, String> {
    let (owner, repo, number) =
        parse_pr_url(url).ok_or_else(|| format!("not a GitHub pull request URL: {url}"))?;
    let out = crate::github::transport::gh_command()
        .args(["api", "graphql", "-f"])
        .arg(format!("query={QUERY}"))
        .arg("-F")
        .arg(format!("owner={owner}"))
        .arg("-F")
        .arg(format!("repo={repo}"))
        .arg("-F")
        .arg(format!("number={number}"))
        .output()
        .await
        .map_err(|e| format!("could not run gh: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    from_json(url, &String::from_utf8_lossy(&out.stdout))
}

/// [`fetch`] each of `urls` at once on a runtime of its own, for a caller outside one (it
/// blocks until every lookup ends). A PR that can't be read is left out, so one bad link
/// doesn't hide the rest.
pub fn fetch_all_blocking(urls: &[String]) -> Vec<PrStatus> {
    if urls.is_empty() {
        return Vec::new();
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Vec::new();
    };
    rt.block_on(async {
        let lookups: Vec<_> = urls
            .iter()
            .map(|u| {
                let u = u.clone();
                tokio::spawn(async move { fetch(&u).await })
            })
            .collect();
        let mut out = Vec::new();
        for lookup in lookups {
            if let Ok(Ok(status)) = lookup.await {
                out.push(status);
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/me/proj/pull/7";

    /// A query result with the given PR fields and `(headline, rollup)` commits,
    /// oldest first.
    fn json(
        state: &str,
        mergeable: &str,
        queued: bool,
        commits: &[(&str, Option<&str>)],
    ) -> String {
        let nodes: Vec<String> = commits
            .iter()
            .map(|(h, r)| {
                let rollup = r.map_or("null".to_string(), |s| format!(r#"{{"state":"{s}"}}"#));
                format!(r#"{{"commit":{{"messageHeadline":"{h}","statusCheckRollup":{rollup}}}}}"#)
            })
            .collect();
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"state":"{state}","mergeable":"{mergeable}","isInMergeQueue":{queued},"commits":{{"nodes":[{}]}}}}}}}}}}"#,
            nodes.join(",")
        )
    }

    fn status(j: &str) -> PrStatus {
        from_json(URL, j).unwrap()
    }

    #[test]
    fn parses_pull_request_urls() {
        assert_eq!(
            parse_pr_url("https://github.com/me/proj/pull/7"),
            Some(("me".into(), "proj".into(), 7))
        );
        assert_eq!(
            parse_pr_url("https://github.com/me/proj/pull/7/files"),
            Some(("me".into(), "proj".into(), 7))
        );
        assert_eq!(
            parse_pr_url("https://github.com/me/proj/pull/7#issuecomment-1"),
            Some(("me".into(), "proj".into(), 7))
        );
        assert_eq!(parse_pr_url("https://github.com/me/proj/issues/7"), None);
        assert_eq!(parse_pr_url("https://example.com/me/proj/pull/7"), None);
    }

    #[test]
    fn merge_state_reads_the_pr_and_its_head_checks() {
        let ok = [("feat: x", Some("SUCCESS"))];
        assert_eq!(
            status(&json("MERGED", "UNKNOWN", false, &ok)).merge,
            "merged"
        );
        assert_eq!(
            status(&json("CLOSED", "UNKNOWN", false, &ok)).merge,
            "closed"
        );
        assert_eq!(
            status(&json("OPEN", "MERGEABLE", true, &ok)).merge,
            "queued"
        );
        assert_eq!(
            status(&json("OPEN", "CONFLICTING", false, &ok)).merge,
            "conflicted"
        );
        assert_eq!(
            status(&json(
                "OPEN",
                "MERGEABLE",
                false,
                &[("a", Some("SUCCESS")), ("b", Some("FAILURE"))]
            ))
            .merge,
            "tests_failing"
        );
        assert_eq!(
            status(&json("OPEN", "MERGEABLE", false, &[("a", Some("PENDING"))])).merge,
            "tests_running"
        );
        assert_eq!(
            status(&json("OPEN", "MERGEABLE", false, &ok)).merge,
            "ready_to_merge"
        );
    }

    #[test]
    fn ci_state_follows_the_latest_ci_push() {
        assert_eq!(
            status(&json(
                "OPEN",
                "MERGEABLE",
                false,
                &[("feat: x", Some("SUCCESS"))]
            ))
            .ci,
            "no_ci_push"
        );
        assert_eq!(
            status(&json(
                "OPEN",
                "MERGEABLE",
                false,
                &[
                    ("fix: y [ci]", Some("SUCCESS")),
                    ("docs: z", Some("PENDING"))
                ]
            ))
            .ci,
            "build_available"
        );
        assert_eq!(
            status(&json(
                "OPEN",
                "MERGEABLE",
                false,
                &[("[CI] build", Some("PENDING"))]
            ))
            .ci,
            "building"
        );
        assert_eq!(
            status(&json("OPEN", "MERGEABLE", false, &[("[ci] build", None)])).ci,
            "building"
        );
        assert_eq!(
            status(&json(
                "OPEN",
                "MERGEABLE",
                false,
                &[("[ci] build", Some("ERROR"))]
            ))
            .ci,
            "build_failed"
        );
    }

    #[test]
    fn a_missing_pull_request_is_an_error() {
        let err = from_json(URL, r#"{"data":{"repository":{"pullRequest":null}}}"#).unwrap_err();
        assert!(err.contains("no pull request"), "{err}");
    }
}
