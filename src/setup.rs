// Whether this machine is ready to run a project's plans: each environment's API, secrets and
// database, and gh for the project's repo. Each check says what is wrong and how to fix it.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::auth::HttpSettings;
use crate::exec::{user_shell, Executor};
use crate::project::Env;
use crate::secrets::Secrets;
use crate::template::Vars;

#[derive(Debug, Serialize, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub state: State,
    pub detail: String,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ok,
    Fail,
    /// Not set up, and not needed until a step uses it.
    Unset,
}

fn check(name: &'static str, state: State, detail: impl Into<String>) -> Check {
    Check { name, state, detail: detail.into() }
}

/// env's API, secrets and database, from this machine.
pub async fn check_env(env: &Env, secrets: &Secrets, checkout: &Path) -> Vec<Check> {
    vec![api(env).await, secrets_set(env, secrets), database(env, secrets, checkout, DATABASE_WAIT).await]
}

/// Any answer at all means the API is there; what it says depends on the route.
async fn api(env: &Env) -> Check {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().expect("http client");
    match client.get(&env.base_url).send().await {
        Ok(res) => check("API", State::Ok, format!("{} answered {}", env.base_url, res.status().as_u16())),
        Err(e) => check("API", State::Fail, format!("{} did not answer: {e}. Is it running, and is its base URL right?", env.base_url)),
    }
}

fn secrets_set(env: &Env, secrets: &Secrets) -> Check {
    let missing: Vec<&str> = env.secrets.iter().filter(|s| !s.ask && !secrets.contains_key(&s.name)).map(|s| s.name.as_str()).collect();
    match (env.secrets.is_empty(), missing.is_empty()) {
        (true, _) => check("Secrets", State::Ok, "none declared"),
        (false, true) => check("Secrets", State::Ok, "every declared secret is set on this machine"),
        (false, false) => check("Secrets", State::Fail, format!("not set on this machine: {}. Set them above.", missing.join(", "))),
    }
}

/// How long the database check waits for psql to connect and answer.
const DATABASE_WAIT: Duration = Duration::from_secs(10);

async fn database(env: &Env, secrets: &Secrets, checkout: &Path, wait: Duration) -> Check {
    if env.database.is_none() {
        return check("Database", State::Unset, "no database command on this machine, so sql steps are skipped here");
    }
    let exec = Executor::new(env.clone(), secrets.clone(), HttpSettings::default(), checkout.to_path_buf());
    match tokio::time::timeout(wait, exec.sql("select 1 as ok", &Vars::new())).await {
        Ok(Ok(_)) => check("Database", State::Ok, "the database command connects"),
        Ok(Err(e)) => check(
            "Database",
            State::Fail,
            format!("the database command failed: {}. Is the database up, and is the command right?", e.trim_start_matches("psql: ")),
        ),
        Err(_) => check(
            "Database",
            State::Fail,
            format!("no answer from the database in {}s. If it is on a private network, is the VPN connected?", DATABASE_WAIT.as_secs()),
        ),
    }
}

/// The names of the person's shell aliases that start psql, e.g. `psql-local`, to offer as
/// database commands. Only names: their values can hold passwords and are dropped here.
pub async fn psql_commands() -> Vec<String> {
    let Ok(out) = user_shell("alias").stdin(std::process::Stdio::null()).output().await else { return vec![] };
    alias_names(&String::from_utf8_lossy(&out.stdout)).into_iter().filter(|n| n.contains("psql")).collect()
}

/// Alias names from `alias` output, as zsh (`name=value`) or bash (`alias name='value'`) prints it.
fn alias_names(listing: &str) -> Vec<String> {
    listing.lines().filter_map(|l| l.trim_start_matches("alias ").split_once('=')).map(|(name, _)| name.trim().to_string()).collect()
}

/// gh is signed in and can see the project's repo, for + PR, + release and workflow steps.
pub async fn check_github(checkout: &Path, repo: Option<&str>) -> Vec<Check> {
    let signed_in = match gh(checkout, &["auth", "status"]).await {
        Ok(_) => check("GitHub sign-in", State::Ok, "gh is signed in"),
        Err(e) if e.contains("gh auth login") => return vec![check("GitHub sign-in", State::Fail, e)],
        Err(e) => return vec![check("GitHub sign-in", State::Fail, format!("{e}. Run `gh auth login` in a terminal."))],
    };
    let repo = match repo {
        None => check("GitHub repo", State::Unset, "the checkout has no GitHub origin remote; + PR and + release need one"),
        Some(repo) => match gh(checkout, &["repo", "view", repo, "--json", "viewerPermission", "-q", ".viewerPermission"]).await {
            Ok(permission) => check("GitHub repo", State::Ok, format!("{repo}: {} access", permission.trim().to_lowercase())),
            Err(e) => check("GitHub repo", State::Fail, format!("{repo}: {e}")),
        },
    };
    vec![signed_in, repo]
}

async fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("gh").args(args).current_dir(dir).output().await.map_err(|e| format!("gh: {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        Err(text(&out.stderr).lines().last().unwrap_or("gh failed").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_names_from_zsh_and_bash() {
        assert_eq!(alias_names("psql-a='PGPASSWORD=x psql'\nll='ls -l'\n"), ["psql-a", "ll"]);
        assert_eq!(alias_names("alias psql-b='psql -h h'\n"), ["psql-b"]);
    }

    #[test]
    fn secrets_asked_at_run_need_not_be_set() {
        let env: Env = serde_yaml::from_str("{name: dev, base_url: x, secrets: [{name: KEY}, {name: TOKEN, ask: true}]}").unwrap();
        assert_eq!(secrets_set(&env, &Secrets::new()).detail, "not set on this machine: KEY. Set them above.");
        let set = Secrets::from([("KEY".into(), "k".into())]);
        assert_eq!(secrets_set(&env, &set).state, State::Ok);
    }

    #[tokio::test]
    async fn database_that_never_answers_is_cut_off() {
        let mut env: Env = serde_yaml::from_str("{name: dev, base_url: x}").unwrap();
        env.database = Some("sleep 30".into());
        let started = std::time::Instant::now();
        let check = database(&env, &Secrets::new(), Path::new("."), Duration::from_millis(300)).await;
        assert_eq!(check.state, State::Fail);
        assert!(check.detail.contains("VPN"), "{}", check.detail);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
