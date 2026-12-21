// Whether a PR plan's pull request can be merged from seki: its plan passed on the project's merge
// environment at the PR's current head, a reviewer approved it, CI passed, and GitHub can merge it.

use serde::Serialize;

use crate::github::{CheckItem, PullRequest};
use crate::setup::{check, Check, State};

/// The PR number of a PR plan's path, `prs/<number>`.
pub fn pr_number(path: &str) -> Option<u64> {
    path.strip_prefix("prs/")?.parse().ok()
}

/// What the latest run of the plan on the merge environment says.
pub struct Tested<'a> {
    pub env: &'a str,
    /// The latest run's status and the commit the checkout was at when it ended, if it ran.
    pub latest: Option<(&'a str, Option<&'a str>)>,
}

#[derive(Debug, Serialize)]
pub struct Readiness {
    pub checks: Vec<Check>,
    pub ready: bool,
}

pub fn readiness(pr: &PullRequest, tested: &Tested) -> Readiness {
    let checks = vec![tested_check(pr, tested), approved(pr), ci(&pr.status_check_rollup), mergeable(pr)];
    let ready = pr.state == "OPEN" && checks.iter().all(|c| c.state == State::Ok);
    Readiness { checks, ready }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn tested_check(pr: &PullRequest, tested: &Tested) -> Check {
    let (env, head) = (tested.env, short(&pr.head_ref_oid));
    match tested.latest {
        None => check("Tested", State::Fail, format!("no run on {env} yet: run the plan there")),
        Some((status, _)) if status != "pass" => {
            check("Tested", State::Fail, format!("the latest run on {env} did not pass: fix it and run again"))
        }
        Some((_, Some(commit))) if commit == pr.head_ref_oid => check("Tested", State::Ok, format!("passed on {env} at {head}")),
        Some((_, Some(commit))) => {
            check("Tested", State::Fail, format!("passed on {env} at {}, but the PR is now at {head}: run it again", short(commit)))
        }
        Some((_, None)) => check("Tested", State::Fail, format!("the run on {env} did not record which commit it tested: run it again")),
    }
}

fn approved(pr: &PullRequest) -> Check {
    match pr.review_decision.as_deref().unwrap_or_default() {
        "APPROVED" => check("Approved", State::Ok, "a reviewer approved it"),
        "CHANGES_REQUESTED" => check("Approved", State::Fail, "a reviewer asked for changes"),
        _ => check("Approved", State::Fail, "waiting for an approving review"),
    }
}

/// How one CI result stands: passed, still going, or failed.
fn outcome(item: &CheckItem) -> State {
    let done = |v: &str| matches!(v, "SUCCESS" | "SKIPPED" | "NEUTRAL");
    match (item.conclusion.as_deref(), item.status.as_deref(), item.state.as_deref()) {
        (Some(c), _, _) if !c.is_empty() => {
            if done(c) {
                State::Ok
            } else {
                State::Fail
            }
        }
        (_, Some(s), _) if s != "COMPLETED" => State::Unset,
        (_, _, Some("PENDING" | "EXPECTED")) => State::Unset,
        (_, _, Some(s)) if done(s) => State::Ok,
        _ => State::Fail,
    }
}

fn ci(items: &[CheckItem]) -> Check {
    let named = |want: State| -> Vec<&str> {
        items.iter().filter(|i| outcome(i) == want).map(|i| i.name.as_deref().unwrap_or("a check")).collect()
    };
    let (failed, going) = (named(State::Fail), named(State::Unset));
    if !failed.is_empty() {
        check("CI", State::Fail, format!("failed: {}", failed.join(", ")))
    } else if !going.is_empty() {
        check("CI", State::Fail, format!("still running: {}", going.join(", ")))
    } else if items.is_empty() {
        check("CI", State::Ok, "no checks on this PR")
    } else {
        check("CI", State::Ok, format!("{} passed", items.len()))
    }
}

fn mergeable(pr: &PullRequest) -> Check {
    let base = &pr.base_ref_name;
    let fail = |why: String| check("Mergeable", State::Fail, why);
    match (pr.state.as_str(), pr.is_draft, pr.mergeable.as_str(), pr.merge_state_status.as_str()) {
        ("MERGED", ..) => check("Mergeable", State::Ok, format!("merged into {base}")),
        ("CLOSED", ..) => fail("the PR is closed".into()),
        (_, true, ..) => fail("the PR is a draft".into()),
        (_, _, "CONFLICTING", _) | (.., "DIRTY") => fail(format!("it conflicts with {base}")),
        (.., "BEHIND") => fail(format!("it is behind {base}: update the branch")),
        (_, _, "MERGEABLE", "CLEAN" | "HAS_HOOKS" | "UNSTABLE") => check("Mergeable", State::Ok, format!("merges cleanly into {base}")),
        (_, _, "UNKNOWN", _) | (.., "UNKNOWN") => fail("GitHub is still working out whether it merges: check again".into()),
        (.., status) => fail(format!("GitHub says {}", status.to_lowercase())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr() -> PullRequest {
        PullRequest {
            number: 7,
            title: "t".into(),
            url: "u".into(),
            state: "OPEN".into(),
            is_draft: false,
            base_ref_name: "main".into(),
            head_ref_name: "b".into(),
            head_ref_oid: "abc123456789".into(),
            review_decision: Some("APPROVED".into()),
            mergeable: "MERGEABLE".into(),
            merge_state_status: "CLEAN".into(),
            status_check_rollup: vec![CheckItem {
                name: Some("tests".into()),
                status: Some("COMPLETED".into()),
                conclusion: Some("SUCCESS".into()),
                state: None,
            }],
        }
    }

    fn passed_at(commit: &str) -> Tested<'_> {
        Tested { env: "local", latest: Some(("pass", Some(commit))) }
    }

    #[test]
    fn ready_when_tested_at_head_approved_green_and_clean() {
        assert!(readiness(&pr(), &passed_at("abc123456789")).ready);
    }

    #[test]
    fn a_run_of_an_older_commit_does_not_count() {
        let r = readiness(&pr(), &passed_at("old000000000"));
        assert!(!r.ready);
        assert_eq!(r.checks[0].detail, "passed on local at old00000, but the PR is now at abc12345: run it again");
    }

    #[test]
    fn needs_approval_green_ci_and_a_clean_merge() {
        let mut p = pr();
        p.review_decision = Some("REVIEW_REQUIRED".into());
        p.status_check_rollup.push(CheckItem {
            name: Some("deploy".into()),
            status: None,
            conclusion: None,
            state: Some("PENDING".into()),
        });
        p.merge_state_status = "BEHIND".into();
        let r = readiness(&p, &passed_at("abc123456789"));
        let failed: Vec<_> = r.checks.iter().filter(|c| c.state != State::Ok).map(|c| c.detail.as_str()).collect();
        assert_eq!(failed, ["waiting for an approving review", "still running: deploy", "it is behind main: update the branch"]);
    }

    #[test]
    fn a_merged_pr_reads_as_merged_not_ready() {
        let mut p = pr();
        p.state = "MERGED".into();
        let r = readiness(&p, &passed_at("abc123456789"));
        assert!(!r.ready);
        assert!(r.checks.iter().all(|c| c.state == State::Ok));
        assert_eq!(r.checks[3].detail, "merged into main");
    }

    #[test]
    fn plan_paths_name_their_pr() {
        assert_eq!(pr_number("prs/2093"), Some(2093));
        assert_eq!(pr_number("releases/v1"), None);
    }
}
