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

/// Squash-merge the pull request, only if its head is still head: a commit pushed after the checks
/// makes GitHub refuse instead of merging something nobody tested.
pub async fn squash_merge(dir: &Path, number: u64, head: &str) -> Result<(), String> {
    gh(dir, &["pr", "merge", &number.to_string(), "--squash", "--match-head-commit", head]).await.map(drop)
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
