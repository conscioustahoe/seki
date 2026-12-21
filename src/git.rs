// The service repo's checkout on this machine: which commit it is at, and putting it back on the
// base branch once a pull request is merged.

use std::path::Path;

async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git").args(args).current_dir(dir).output().await.map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
}

/// The commit the checkout is at, if dir is a git checkout.
pub async fn head(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "HEAD"]).await.ok()
}

/// After a merge: check out base and pull it, then delete the merged branch's local copy if it
/// is at the merged commit (any other tip is kept, so nothing unmerged is lost). Says what it did, step by
/// step; a step that fails says why and the rest are not tried.
pub async fn tidy_after_merge(dir: &Path, base: &str, branch: &str, merged: &str) -> Vec<String> {
    let mut done = Vec::new();
    if let Err(e) = git(dir, &["checkout", "-q", base]).await {
        done.push(format!("checkout left as it was: {e}"));
        return done;
    }
    match git(dir, &["pull", "-q", "--ff-only"]).await {
        Ok(_) => done.push(format!("checked out {base} and pulled it")),
        Err(e) => {
            done.push(format!("checked out {base}, but could not pull it: {e}"));
            return done;
        }
    }
    match git(dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]).await {
        Ok(tip) if tip == merged => match git(dir, &["branch", "-q", "-D", branch]).await {
            Ok(_) => done.push(format!("deleted the local branch {branch}")),
            Err(e) => done.push(format!("kept the local branch {branch}: {e}")),
        },
        Ok(_) => done.push(format!("kept the local branch {branch}: it is not at the merged commit")),
        Err(_) => {}
    }
    done
}
