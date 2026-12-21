// GitHub through the gh tool, signed in as the person running seki: one helper for every gh call,
// and the pull request fields the merge stage reads.

use std::path::Path;

use serde::Deserialize;

/// gh with args in dir: its output, or why it failed.
pub async fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("gh").args(args).current_dir(dir).output().await.map_err(|e| format!("gh: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let why = stderr.trim().lines().last().unwrap_or(stdout.trim());
    Err(format!("gh {}: {why}", args.join(" ")))
}

/// gh's JSON output, parsed.
pub async fn gh_json<T: serde::de::DeserializeOwned>(dir: &Path, args: &[&str]) -> Result<T, String> {
    serde_json::from_str(&gh(dir, args).await?).map_err(|e| format!("gh {}: {e}", args.join(" ")))
}

/// A pull request as `gh pr view --json` gives it, with what decides whether it can be merged.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// OPEN, CLOSED or MERGED.
    pub state: String,
    pub is_draft: bool,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub head_ref_oid: String,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, or empty when the repo asks for no review.
    #[serde(default)]
    pub review_decision: Option<String>,
    /// MERGEABLE, CONFLICTING or UNKNOWN.
    pub mergeable: String,
    /// CLEAN, BEHIND, BLOCKED, DIRTY, UNSTABLE, HAS_HOOKS or UNKNOWN.
    pub merge_state_status: String,
    #[serde(default)]
    pub status_check_rollup: Vec<CheckItem>,
}

/// One CI result on a pull request: a check run (name, status, conclusion) or a commit status
/// (context, state).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CheckItem {
    #[serde(default, alias = "context")]
    pub name: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

const PR_FIELDS: &str =
    "number,title,url,state,isDraft,baseRefName,headRefName,headRefOid,reviewDecision,mergeable,mergeStateStatus,statusCheckRollup";

pub async fn pull_request(dir: &Path, number: u64) -> Result<PullRequest, String> {
    gh_json(dir, &["pr", "view", &number.to_string(), "--json", PR_FIELDS]).await
}

/// How a merge request ended.
#[derive(Debug, PartialEq)]
pub enum Merge {
    Merged,
    /// The base branch has a merge queue: the PR waits in it and merges later.
    Enqueued,
}

/// An asynchronous merge as GitHub reports it: pending, merged, enqueued or failed.
#[derive(Debug, Deserialize)]
struct AsyncMerge {
    status: String,
    #[serde(default)]
    details: serde_json::Value,
}

const API_VERSION: &str = "X-GitHub-Api-Version: 2026-03-10";
/// How often, and how many times, to ask whether a pending merge is done: two minutes in all.
const MERGE_POLL: std::time::Duration = std::time::Duration::from_secs(2);
const MERGE_POLLS: usize = 60;

/// Squash-merge the pull request, only if head is still its head: a commit pushed after the checks
/// cancels the merge instead of merging something nobody tested. Uses GitHub's asynchronous merge,
/// the one that also merges PRs in a stack, and waits for it to end.
pub async fn squash_merge(dir: &Path, number: u64, head: &str) -> Result<Merge, String> {
    let path = format!("repos/{{owner}}/{{repo}}/pulls/{number}/merge-async");
    let sha = format!("sha={head}");
    let start = ["api", "-H", API_VERSION, "-X", "PUT", &path, "-f", "merge_method=squash", "-f", &sha];
    let mut answer: AsyncMerge = gh_json(dir, &start).await?;
    let follow = answer.details["uuid"].as_str().map(|uuid| format!("{path}/{uuid}"));
    for _ in 0..MERGE_POLLS {
        match answer.status.as_str() {
            "merged" => return Ok(Merge::Merged),
            "enqueued" => return Ok(Merge::Enqueued),
            "failed" => {
                return Err(format!("GitHub could not merge it: {}", answer.details["message"].as_str().unwrap_or("no reason given")))
            }
            _ => {}
        }
        let follow = follow.as_deref().ok_or("GitHub took the merge but gave no id to follow it by: check the PR on GitHub")?;
        tokio::time::sleep(MERGE_POLL).await;
        answer = gh_json(dir, &["api", "-H", API_VERSION, follow]).await?;
    }
    Err("GitHub is still merging it after two minutes: check the PR on GitHub".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gh_pr_view() {
        let pr: PullRequest = serde_json::from_str(
            r#"{"number":7,"title":"t","url":"u","state":"OPEN","isDraft":false,"baseRefName":"main","headRefName":"b",
            "headRefOid":"abc","reviewDecision":"","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN",
            "statusCheckRollup":[{"__typename":"CheckRun","name":"tests","status":"COMPLETED","conclusion":"SUCCESS"},
            {"__typename":"StatusContext","context":"deploy","state":"PENDING"}]}"#,
        )
        .unwrap();
        assert_eq!(pr.status_check_rollup[0].name.as_deref(), Some("tests"));
        assert_eq!(pr.status_check_rollup[1].name.as_deref(), Some("deploy"));
        assert_eq!(pr.status_check_rollup[1].state.as_deref(), Some("PENDING"));
    }
}
