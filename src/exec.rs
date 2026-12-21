// Doing one step against an environment: an HTTP request, a read-only SQL query or a shell command.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use crate::auth::{self, Credential, HttpSettings, Profile};
use crate::flow::{Http, Workflow};
use crate::project::Env;
use crate::secrets::Secrets;
use crate::template::{fill, fill_value, pick, Vars};

pub struct Executor {
    pub env: Env,
    pub secrets: Secrets,
    pub http: HttpSettings,
    /// The service repo: `run` steps and psql start here.
    pub repo: PathBuf,
    client: reqwest::Client,
    /// Each auth profile signed in so far, kept for the rest of the run.
    sessions: BTreeMap<String, Credential>,
}

impl Executor {
    pub fn new(env: Env, secrets: Secrets, http: HttpSettings, repo: PathBuf) -> Self {
        // Firewalls in front of an API (AWS WAF's common rules) refuse requests without a User-Agent.
        let agent = concat!("seki/", env!("CARGO_PKG_VERSION"));
        let client = reqwest::Client::builder().user_agent(agent).timeout(Duration::from_secs(60)).build().expect("http client");
        Executor { env, secrets, http, repo, client, sessions: BTreeMap::new() }
    }

    fn secret(&self, name: &str) -> Result<&String, String> {
        self.secrets.get(name).ok_or_else(|| match self.env.asked().iter().any(|a| a == name) {
            true => format!("no {name}: paste it when starting the run"),
            false => format!("no {name} on this machine for {}: set it on the settings page", self.env.name),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.env.base_url.trim_end_matches('/'))
    }

    /// The credential of auth profile name, signing in the first time a run needs it.
    async fn session(&mut self, name: &str) -> Result<Credential, String> {
        if let Some(credential) = self.sessions.get(name) {
            return Ok(credential.clone());
        }
        let profile = self.http.profiles.get(name).cloned().ok_or(format!("no auth profile `{name}`"))?;
        let credential = self.sign_in(name, &profile).await?;
        self.sessions.insert(name.to_string(), credential.clone());
        Ok(credential)
    }

    /// A pasted token when its secret is there, else a login.
    async fn sign_in(&self, name: &str, profile: &Profile) -> Result<Credential, String> {
        if let Some(paste) = &profile.paste {
            if let Some(pasted) = self.secrets.get(&paste.secret) {
                return paste.credential(pasted, auth::now());
            }
        }
        let Some(login) = &profile.login else {
            return Err(match &profile.paste {
                Some(paste) => self.secret(&paste.secret).err().unwrap_or_default(),
                None => format!("auth profile `{name}` has neither paste nor login"),
            });
        };
        let method: reqwest::Method = login.method.parse().map_err(|_| format!("{name} login: bad method {}", login.method))?;
        let mut req = self.client.request(method, self.url(&login.path));
        if let Some(body) = &login.body {
            req = req.json(&fill_value(body, &Vars::new(), &self.secrets)?);
        }
        let response = req.send().await.map_err(|e| format!("{name} login: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("{name} login: {}", response.status()));
        }
        if let Some(path) = &login.token {
            let body: Value = response.json().await.map_err(|e| format!("{name} login: {e}"))?;
            let token = pick(&body, path).map_err(|e| format!("{name} login: {e}"))?;
            return Ok(Credential::Bearer(token.as_str().ok_or(format!("{name} login: {path} is not text"))?.to_string()));
        }
        let cookie = auth::session_cookie(response.headers().get_all(reqwest::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()));
        if cookie.is_empty() {
            return Err(format!("{name} login set no cookie"));
        }
        Ok(Credential::Cookie(cookie))
    }

    /// The key secret a step sends: the one it names, none, or the default key when the
    /// environment has one. A step that names a profile sends that profile's credential instead.
    fn api_key(&self, auth: Option<&str>) -> Result<Option<&String>, String> {
        match auth {
            Some(auth::NONE) => Ok(None),
            Some(name) if self.http.profiles.contains_key(name) => Ok(None),
            Some(name) => self.secret(name).map(Some),
            None => Ok(self.secrets.get(auth::DEFAULT_KEY)),
        }
    }

    pub async fn http(&mut self, h: &Http, vars: &Vars, idempotency_key: &str) -> Result<Value, String> {
        let credential = match h.auth.as_deref() {
            Some(name) if self.http.profiles.contains_key(name) => Some(self.session(name).await?),
            _ => None,
        };
        let request = self.request(h, vars, idempotency_key, credential)?;
        let line = format!("{} {}", request.method(), request.url());
        let response = self.client.execute(request).await.map_err(|e| format!("{line}: {e}"))?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|e| format!("read body: {e}"))?;
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok(json!({ "request": line, "status": status, "body": body }))
    }

    /// The request for an http step. Writes carry idempotency_key unless the step sets that header
    /// itself.
    fn request(&self, h: &Http, vars: &Vars, idempotency_key: &str, credential: Option<Credential>) -> Result<reqwest::Request, String> {
        let url = self.url(&fill(&h.path, vars, &self.secrets)?);
        let method: reqwest::Method = h.method.parse().map_err(|_| format!("bad method {}", h.method))?;
        let mut req = self.client.request(method, &url);
        if let Some(credential) = credential {
            req = credential.apply(req);
        }
        if let Some(key) = self.api_key(h.auth.as_deref())? {
            req = req.header(&self.http.api_key_header, key);
        }
        for (k, v) in &h.headers {
            req = req.header(k, fill(v, vars, &self.secrets)?);
        }
        let own_key = h.headers.keys().any(|k| k.eq_ignore_ascii_case(&self.http.idempotency_header));
        if h.is_write() && !own_key {
            req = req.header(&self.http.idempotency_header, idempotency_key);
        }
        if let Some(body) = &h.body {
            req = req.json(&fill_value(body, vars, &self.secrets)?);
        }
        req.build().map_err(|e| format!("{} {url}: {e}", h.method))
    }

    /// The command's exit code and the end of its output. Secrets are not passed to it.
    pub async fn command(&self, command: &str, vars: &Vars) -> Result<Value, String> {
        let command = fill(command, vars, &Secrets::new())?;
        let out = tokio::process::Command::new("sh")
            .args(["-c", &command])
            .current_dir(&self.repo)
            .output()
            .await
            .map_err(|e| format!("{command}: {e}"))?;
        let raw = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        Ok(json!({ "command": command, "exit_code": out.status.code(), "output": tail(&plain_text(&raw), 60) }))
    }

    /// The query runs through this machine's database command for the environment, as typed in a
    /// terminal (e.g. a shell alias), inside a read-only transaction. Rows come back as one JSON array so any column type reads the same.
    pub async fn sql(&self, query: &str, vars: &Vars) -> Result<Value, String> {
        use std::process::Stdio;
        let psql = self
            .env
            .database
            .as_deref()
            .ok_or(format!("no database command for {} on this machine: set it on the settings page", self.env.name))?;
        let query = fill(query, vars, &Secrets::new())?;
        let script = format!(
            "{PSQL_SETTINGS}begin read only;\nselect coalesce(json_agg(t), '[]')::text from ({}) t;\nrollback;\n",
            query.trim().trim_end_matches(';')
        );
        let mut child = user_shell(psql)
            .current_dir(&self.repo)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{psql}: {e}"))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        tokio::io::AsyncWriteExt::write_all(&mut stdin, script.as_bytes()).await.map_err(|e| e.to_string())?;
        drop(stdin);
        let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let rows = parse_rows(&stdout).ok_or_else(|| format!("psql: {}", String::from_utf8_lossy(&out.stderr).trim()))??;
        Ok(json!({ "query": query, "rows": rows }))
    }

    /// Post text to the Slack incoming webhook in secret webhook. exit_code is 0 when Slack took it.
    pub async fn slack(&self, webhook: &str, text: &str) -> Result<Value, String> {
        let url = self.secret(webhook)?;
        let response = self.client.post(url).json(&json!({ "text": text })).send().await.map_err(|e| format!("slack: {e}"))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Ok(json!({ "output": text, "exit_code": if status.is_success() { 0 } else { 1 }, "slack": format!("{status} {body}") }))
    }

    /// Start workflow w of the service repo with gh, wait for it to finish, and keep its link and
    /// the end of its log. exit_code is 0 when it succeeded.
    pub async fn workflow(&self, w: &Workflow, vars: &Vars) -> Result<Value, String> {
        let list = ["run", "list", "--workflow", &w.file, "--event", "workflow_dispatch", "--limit", "10", "--json", "databaseId"];
        let before = self.gh(&list).await?;
        let mut start = vec!["workflow".to_string(), "run".into(), w.file.clone()];
        for (name, value) in &w.inputs {
            start.extend(["-f".into(), format!("{name}={}", fill(value, vars, &Secrets::new())?)]);
        }
        self.gh(&start.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        let id = self.new_run(&list, &before).await?;
        let watched = self.gh(&["run", "watch", &id, "--exit-status", "--interval", "10"]).await;
        let view: Value =
            serde_json::from_str(&self.gh(&["run", "view", &id, "--json", "url,conclusion"]).await?).map_err(|e| e.to_string())?;
        let log_flag = if watched.is_ok() { "--log" } else { "--log-failed" };
        let log = self.gh(&["run", "view", &id, log_flag]).await.unwrap_or_else(|e| e);
        Ok(json!({
            "workflow": w.file,
            "inputs": w.inputs,
            "run": view["url"],
            "conclusion": view["conclusion"],
            "exit_code": i32::from(watched.is_err()),
            "output": tail(&plain_text(&log), 40),
        }))
    }

    /// The id of the run of a workflow that `gh run list` shows now and did not show before.
    async fn new_run(&self, list: &[&str], before: &str) -> Result<String, String> {
        let ids = |text: &str| -> Vec<String> {
            serde_json::from_str::<Vec<Value>>(text).unwrap_or_default().iter().map(|r| r["databaseId"].to_string()).collect()
        };
        let old = ids(before);
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if let Some(id) = ids(&self.gh(list).await?).into_iter().find(|id| !old.contains(id)) {
                return Ok(id);
            }
        }
        Err("the workflow run did not show up within a minute".into())
    }

    /// gh with args in the service repo: its output, or why it failed.
    async fn gh(&self, args: &[&str]) -> Result<String, String> {
        let out = tokio::process::Command::new("gh").args(args).current_dir(&self.repo).output().await.map_err(|e| format!("gh: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        match out.status.success() {
            true => Ok(stdout),
            false => Err(format!("gh {}: {}{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim(), stdout.trim())),
        }
    }
}

/// Terminal output without colour codes (ESC [ ... letter) or carriage returns.
fn plain_text(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(|c| c.is_ascii_alphabetic());
        } else if c != '\r' {
            text.push(c);
        }
    }
    text
}

/// The last n lines of text.
fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The JSON array psql printed, which may span several lines: json_agg puts a line break between rows.
/// None when there is no array.
/// What seki needs from psql, set from the script so the database command can be however a person
/// starts psql in a terminal, with no flags: quiet, bare rows, and stop at the first error.
const PSQL_SETTINGS: &str = "\\set QUIET 1\n\\pset format unaligned\n\\pset tuples_only on\n\\set ON_ERROR_STOP 1\n";

/// command run as the person's own interactive shell would, so their aliases and functions work.
pub fn user_shell(command: &str) -> tokio::process::Command {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut cmd = tokio::process::Command::new(shell);
    cmd.args(["-i", "-c", command]);
    cmd
}

fn parse_rows(stdout: &str) -> Option<Result<Value, String>> {
    let start = stdout.lines().find(|l| l.starts_with('['))?;
    let offset = start.as_ptr() as usize - stdout.as_ptr() as usize;
    let mut values = serde_json::Deserializer::from_str(&stdout[offset..]).into_iter::<Value>();
    Some(values.next()?.map_err(|e| e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_profile_uses_its_pasted_token_without_logging_in() {
        let mut exec = executor();
        let token = crate::auth::tests::jwt(r#"{"exp":99999999999}"#);
        exec.secrets.insert("SESSION_TOKEN".into(), token.clone());
        assert_eq!(exec.session("user").await.unwrap(), Credential::Cookie(format!("sid={token}")));
        let req = exec.request(&http("{path: /me, auth: user}"), &Vars::new(), "k", exec.sessions.get("user").cloned()).unwrap();
        assert_eq!(req.headers().get("cookie").unwrap(), &format!("sid={token}"));
        assert!(req.headers().get("X-API-Key").is_none(), "a profile step sends no key");
        assert!(exec.session("other").await.unwrap_err().contains("no auth profile `other`"));
    }

    #[test]
    fn missing_secrets_say_where_to_put_them() {
        let mut exec = executor();
        exec.env.secrets = vec![crate::project::Secret { name: "OTHER_TOKEN".into(), about: None, ask: true }];
        assert!(exec.secret("OTHER_TOKEN").unwrap_err().contains("paste it"));
        assert!(exec.secret("NOPE").unwrap_err().contains("settings page"));
    }

    #[test]
    fn rows_span_lines() {
        let out = "BEGIN\n[{\"set\":\"NULL\",\"keys\":38}, \n {\"set\":\"all_except_approve\",\"keys\":1}]\n";
        let rows = parse_rows(out).unwrap().unwrap();
        assert_eq!(rows[1]["set"], "all_except_approve");
        assert!(parse_rows("ERROR: nope\n").is_none());
    }

    fn executor() -> Executor {
        let env: Env = serde_yaml::from_str("{name: dev, base_url: 'https://api.example.com/'}").unwrap();
        let secrets = Secrets::from([("API_KEY".into(), "k1".into()), ("OTHER".into(), "k2".into())]);
        let profile: Profile = serde_yaml::from_str("{paste: {secret: SESSION_TOKEN, cookie: sid}}").unwrap();
        let http = HttpSettings { profiles: BTreeMap::from([("user".into(), profile)]), ..HttpSettings::default() };
        Executor::new(env, secrets, http, PathBuf::new())
    }

    fn http(yaml: &str) -> Http {
        let h: Http = serde_yaml::from_str(yaml).unwrap();
        Http { method: h.method.to_uppercase(), ..h }
    }

    #[test]
    fn writes_carry_an_idempotency_key() {
        let exec = executor();
        let vars = Vars::from([("id".into(), "po_1".into())]);
        let header = |h: &Http| {
            exec.request(h, &vars, "seki-run-3", None).unwrap().headers().get("Idempotency-Key").map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(header(&http("{method: post, path: '/p/{{id}}/approve'}")).as_deref(), Some("seki-run-3"));
        assert_eq!(header(&http("{path: /p}")), None, "reads send none");
        assert_eq!(
            header(&http("{method: post, path: /p, headers: {idempotency-key: mine}}")).as_deref(),
            Some("mine"),
            "a step's own key wins"
        );
    }

    #[test]
    fn requests_send_the_key_the_step_asks_for() {
        let exec = executor();
        let key = |yaml: &str| {
            exec.request(&http(yaml), &Vars::new(), "k", None).unwrap().headers().get("X-API-Key").map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(key("{path: /}").as_deref(), Some("k1"));
        assert_eq!(key("{path: /, auth: OTHER}").as_deref(), Some("k2"));
        assert_eq!(key("{path: /, auth: none}"), None);
        assert!(exec.request(&http("{path: /, auth: MISSING}"), &Vars::new(), "k", None).is_err());
        let url = exec.request(&http("{path: /a}"), &Vars::new(), "k", None).unwrap().url().to_string();
        assert_eq!(url, "https://api.example.com/a");
    }

    #[test]
    fn command_output_reads_as_text() {
        assert_eq!(plain_text("\u{1b}[32mok\u{1b}[0m\r\n"), "ok\n");
        assert_eq!(tail("a\nb\nc", 2), "b\nc");
        assert_eq!(tail("a", 5), "a");
    }
}
